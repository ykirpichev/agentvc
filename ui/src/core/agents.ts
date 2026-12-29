// Agents in plain words: one state each, shown as one dot and a few words,
// and the order of the "Needs you" list. Shared by every surface.

import type { Agent, AgentModels, ToolCatalogStatus, AgentConflicts, AgentFixChecks, AgentSeed, PrDescriptions, AgentPermissions, AgentRunner, AgentSettings, AgentState, Resolving } from '../api/types'

export type AgentTone = 'ask' | 'bad' | 'ok' | 'run' | 'mute'

const STATES: Record<AgentState, { label: string; tone: AgentTone }> = {
  queued: { label: 'Waiting for a slot', tone: 'mute' },
  running: { label: 'Working', tone: 'run' },
  asking: { label: 'Has a question', tone: 'ask' },
  needs_approval: { label: 'Needs your OK', tone: 'ask' },
  ready: { label: 'Ready to review', tone: 'ok' },
  tests_failing: { label: 'Tests failing', tone: 'bad' },
  failed: { label: 'Failed', tone: 'bad' },
  stopped: { label: 'Stopped', tone: 'mute' },
  landing: { label: 'Waiting to land', tone: 'run' },
  landed: { label: 'Landed', tone: 'mute' },
  discarded: { label: 'Discarded', tone: 'mute' },
}

/** The words and tone for an agent's state; a ready agent whose start moved says so, and so does a running one that went quiet. */
export function agentState(a: Pick<Agent, 'state' | 'stale'> & { stalled?: boolean }): { label: string; tone: AgentTone } {
  const s = STATES[a.state]
  if (a.stalled && a.state === 'running') return { label: 'Working · no output lately', tone: 'bad' }
  if (a.stale && (a.state === 'ready' || a.state === 'stopped')) return { label: `${s.label} · branch moved`, tone: s.tone }
  return s
}

/** Agents that wait on a person, most urgent first, then longest waiting. */
export function needsYou(agents: Agent[]): Agent[] {
  return agents
    .filter((a) => a.urgency !== null)
    .sort((x, y) => (x.urgency ?? 9) - (y.urgency ?? 9) || (x.waiting_since ?? 0) - (y.waiting_since ?? 0))
}

/** Agents doing something right now (or waiting for a slot). */
export const working = (agents: Agent[]) => agents.filter((a) => a.state === 'running' || a.state === 'queued')

/** Agents started from `branch` of workspace `ws` that are still open. */
export const agentsOn = (agents: Agent[], ws: string, branch: string) =>
  agents.filter((a) => a.workspace === ws && a.start.branch === branch && a.state !== 'landed' && a.state !== 'discarded')

/** A landed agent still takes replies and reviews: it revises the branch its work landed on. */
export const canFollowUp = (a: Agent) => a.state === 'landed' && a.landed?.outcome === 'applied'

/** The agent a review of `branch` goes to, like the daemon picks it: the newest open agent working on that branch itself, or whose work landed on it. */
export const agentWorkingOn = (agents: Agent[], ws: string, branch: string) =>
  [...agents]
    .sort((a, b) => b.created_at - a.created_at)
    .find(
      (a) =>
        a.workspace === ws &&
        (a.state === 'landed'
          ? canFollowUp(a) && a.landed?.branch === branch
          : a.state !== 'discarded' && (a.branch === branch || (a.mode !== 'new' && a.start.branch === branch))),
    )

export const agentLink = (id: string) => `/review/a/${encodeURIComponent(id)}`

/** Where its work goes, in words. */
export const resultWords = (a: Agent) =>
  a.fix
    ? `fixes the checks of PR #${a.fix.pr}, new version of ${a.start.branch}`
    : a.mode === 'resolve'
    ? `resolves ${a.start.branch} on ${(a.conflict?.parent ?? 'its parent').replace(/^origin\//, '')}`
    : a.mode === 'revise'
      ? `new version of ${a.start.branch}`
      : `new branch on ${a.start.branch}`

/** The agent fixing the failing checks of `branch`'s PR head `head` (newest first), if any. */
export const fixerOf = (agents: Agent[], ws: string, branch: string, head: string | null | undefined) =>
  [...agents]
    .sort((a, b) => b.created_at - a.created_at)
    .find((a) => a.workspace === ws && a.fix?.branch === branch && (!head || a.fix.head === head || a.fix.pushed === head) && a.state !== 'discarded')

/** The open agent resolving `branch`'s restack in workspace `ws`, if any. */
export const resolverOf = (agents: Agent[], ws: string, branch: string) =>
  agents.find((a) => a.mode === 'resolve' && a.workspace === ws && a.start.branch === branch && a.state !== 'landed' && a.state !== 'discarded')

/** Say what a `resolve` edit handed to agents; returns the agent to open when there is one. */
export function resolvingWords(r: Resolving[] | undefined): { text: string; agent?: string } | null {
  if (!r?.length) return null
  const ok = r.filter((x) => x.agent)
  const bad = r.filter((x) => !x.agent)
  const parts: string[] = []
  if (ok.length) parts.push(`${ok.map((x) => x.branch).join(', ')} clash${ok.length === 1 ? 'es' : ''} with ${ok.length === 1 ? 'its parent' : 'their parents'}; an agent is resolving ${ok.length === 1 ? 'it' : 'them'} for you to review.`)
  if (bad.length) parts.push(`${bad.map((x) => x.branch).join(', ')}: could not start an agent (${bad[0]!.error ?? 'unknown error'}).`)
  return { text: parts.join(' '), agent: ok.length === 1 ? ok[0]!.agent : undefined }
}

export const PR_DESCRIPTION_WORDS: Record<PrDescriptions, string> = {
  agent: 'An agent writes them',
  plain: 'Plain summary',
  off: 'Leave them alone',
}

export const CONFLICT_WORDS: Record<AgentConflicts, string> = {
  agent: 'An agent resolves them, you review',
  manual: 'Stop and let me resolve them',
}

export const SEED_WORDS: Record<AgentSeed, string> = {
  auto: 'Copy-on-write clones where the disk can',
  copy: 'Clones, else full copies',
  hardlink: 'Clones, else hard links',
  off: 'None (cold builds)',
}

/** Build folders seeded when neither the workspace nor git config names any. */
export const DEFAULT_SEED_PATHS = 'target, node_modules, */node_modules, .venv, build, dist, .next, .turbo, .gradle, …'

/** Build tools that take the build lock when the workspace names none. */
export const DEFAULT_BUILD_COMMANDS = 'cargo, make, bazel, bazelisk, buck2, gradle, mvn, ninja, xcodebuild'

export const FIX_CHECKS_WORDS: Record<AgentFixChecks, string> = {
  agent: 'An agent fixes them and pushes',
  manual: 'Wait for me',
}

export const RUNNER_WORDS: Record<AgentRunner, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  cursor: 'Cursor',
  command: 'Custom command',
}
export const PERMISSION_WORDS: Record<AgentPermissions, string> = {
  auto: 'Auto: asks only when risky',
  edits: 'Edit files, ask before commands',
  ask: 'Ask before every change',
  bypass: 'Never ask (no checks)',
}

/** What each permission level means, for the permissions page. */
export const PERMISSION_HELP: Record<AgentPermissions, string> = {
  auto: "Claude Code's auto mode: a safety check approves routine steps; anything risky comes to you.",
  edits: 'Edits files on its own; asks you before every command it has no allow rule for.',
  ask: 'Asks you before every edit and every command your settings do not allow.',
  bypass: 'Never asks and skips the safety check. Only the guard rails below still apply.',
}

const PERMISSION_SHORT: Record<AgentPermissions, string> = {
  auto: 'auto mode',
  edits: 'asks before commands',
  ask: 'asks before every change',
  bypass: 'never asks',
}

/**
 * Claude Code's model aliases (`claude --model`, `/model`). Aliases, not
 * versions, so they keep meaning the latest model of each kind. Only a
 * fallback: the installed `claude` is asked for its own list.
 */
export const CLAUDE_MODELS: { id: string; label: string }[] = [
  { id: 'opus', label: 'Opus · complex work' },
  { id: 'sonnet', label: 'Sonnet · routine tasks' },
  { id: 'haiku', label: 'Haiku · fast, simple tasks' },
  { id: 'fable', label: 'Fable · hardest, longest tasks' },
]

/** A model the start composer offers for a runner, like the model menus of Claude Code, Codex and Cursor. */
export interface ModelChoice {
  id: string
  label: string
  detail?: string
  /** Effort levels it takes, when its tool says. */
  efforts?: string[]
  /** What its tool runs when given no model. */
  default?: boolean
  /** The full model id an alias runs now: opus -> claude-opus-5-5. */
  resolved?: string
}

/**
 * What each runner's menu lists when its tool can't be asked (not installed
 * here, or too old to say). The daemon asks the installed tools themselves
 * (`agentvc agent models`), and their lists win: see `runnerModels`.
 * Claude Code takes aliases, which keep meaning the latest of each kind;
 * Codex and Cursor model names change too often to list, so "Other model…"
 * takes any name there.
 */
export const RUNNER_MODELS: Partial<Record<AgentRunner, ModelChoice[]>> = {
  claude: [
    { id: 'opus', label: 'Opus', detail: 'Complex work' },
    { id: 'sonnet', label: 'Sonnet', detail: 'Routine tasks' },
    { id: 'haiku', label: 'Haiku', detail: 'Fast, simple tasks' },
    { id: 'fable', label: 'Fable', detail: 'Hardest, longest tasks' },
  ],
  codex: [],
  cursor: [{ id: 'auto', label: 'Auto', detail: 'Cursor picks' }],
}

/** The program each tool is looked for as, and the variable that names another. */
export const TOOL_PROGRAM: Partial<Record<AgentRunner, { program: string; env: string }>> = {
  claude: { program: 'claude', env: 'AGENTVC_CLAUDE' },
  codex: { program: 'codex', env: 'AGENTVC_CODEX' },
  cursor: { program: 'cursor-agent', env: 'AGENTVC_CURSOR' },
}

/** How asking a runner's tool went; `unknown` when the daemon said nothing of it (older daemons). */
export type ToolStatus = ToolCatalogStatus | 'unknown'

export function toolStatus(runner: AgentRunner, catalogs?: AgentModels['tools']): ToolStatus {
  if (runner === 'command') return 'ok'
  const c = catalogs?.[runner]
  return c ? (c.status ?? 'ok') : 'unknown'
}

/**
 * The models a runner's menu lists: what its installed tool said, else the
 * fallback. Nothing for a tool that is not installed, or still being asked
 * for the first time (no fallback that the answer then replaces).
 */
export function runnerModels(runner: AgentRunner, catalogs?: AgentModels['tools']): ModelChoice[] {
  const c = catalogs?.[runner]
  if (c?.models?.length) return c.models
  if (c?.status === 'not_installed' || c?.status === 'asking') return []
  return RUNNER_MODELS[runner] ?? []
}

/** A runner's menu entry for a model id: by id, or by the full id one of its aliases runs now. */
export function findModel(runner: AgentRunner, id: string, catalogs?: AgentModels['tools']): ModelChoice | undefined {
  if (!id) return undefined
  return runnerModels(runner, catalogs).find((m) => m.id === id) ?? catalogs?.[runner]?.models.find((m) => m.resolved === id)
}

/**
 * Effort levels each runner takes: Claude Code's `--effort`, Codex's
 * `model_reasoning_effort`. Cursor's agent CLI has none (its models carry it).
 */
export const RUNNER_EFFORTS: Partial<Record<AgentRunner, ModelChoice[]>> = {
  claude: [
    { id: 'low', label: 'Low', detail: 'Fastest' },
    { id: 'medium', label: 'Medium' },
    { id: 'high', label: 'High' },
    { id: 'xhigh', label: 'Extra high' },
    { id: 'max', label: 'Max', detail: 'Deepest, slowest' },
  ],
  codex: [
    { id: 'minimal', label: 'Minimal', detail: 'Fastest' },
    { id: 'low', label: 'Low' },
    { id: 'medium', label: 'Medium' },
    { id: 'high', label: 'High' },
    { id: 'xhigh', label: 'Extra high', detail: 'Deepest, slowest' },
  ],
}

/** An effort level as its menu names it: `xhigh` -> Extra high. */
export function effortLabel(runner: AgentRunner, id: string): string {
  return RUNNER_EFFORTS[runner]?.find((e) => e.id === id)?.label ?? id.charAt(0).toUpperCase() + id.slice(1)
}

/**
 * The effort levels to offer for a runner's model: the ones its tool says
 * that model takes, else the runner's usual levels.
 */
export function modelEfforts(runner: AgentRunner, model: ModelChoice | undefined): ModelChoice[] {
  const usual = RUNNER_EFFORTS[runner] ?? []
  if (!model?.efforts?.length) return usual
  return model.efforts.map((id) => usual.find((e) => e.id === id) ?? { id, label: effortLabel(runner, id) })
}

/**
 * A model id as its menu names it: `opus` -> Opus. A full id that an alias
 * runs now is named by the model ("claude-opus-5-5" -> Opus 5.5); unknown
 * names stay as they are.
 */
export function modelLabel(runner: AgentRunner, id: string, catalogs?: AgentModels['tools']): string {
  const listed = runnerModels(runner, catalogs).find((m) => m.id === id)
  if (listed) return listed.label
  const c = catalogs?.[runner]
  const alias = c?.models.find((m) => m.resolved === id)
  if (alias) return alias.detail?.split(' · ')[0] || alias.label
  if (c?.default_model === id && c.default_detail) return c.default_detail
  return RUNNER_MODELS[runner]?.find((m) => m.id === id)?.label ?? id
}

/** What a runner's tool runs when given no model, as its menu names it ("Opus 5.5"); undefined when nobody knows. */
export function toolDefaultName(runner: AgentRunner, catalogs?: AgentModels['tools']): string | undefined {
  const c = catalogs?.[runner]
  if (!c) return undefined
  if (c.default_detail) return c.default_detail
  const own = c.models.find((m) => m.default)
  if (own) return own.label
  return c.default_model ? modelLabel(runner, c.default_model, catalogs) : undefined
}

/** Where a tool was looked for, and how to point at another: for "Not installed". */
export function notInstalledHelp(runner: AgentRunner, catalogs?: AgentModels['tools']): string {
  const p = TOOL_PROGRAM[runner]
  if (!p) return `${RUNNER_WORDS[runner]} is not installed here.`
  const looked = catalogs?.[runner]?.program || p.program
  return `No ${looked} found on this machine's PATH. Install ${RUNNER_WORDS[runner]}, or set ${p.env} to the program to run.`
}

/** Says how to sign Claude Code in. */
export const SIGN_IN_HELP = 'Claude Code is not signed in here: run claude in a terminal, then /login.'

/** One line on what keeps a runner's tool from running as is, for tooltips and hints; undefined when nothing does. */
export function toolTrouble(runner: AgentRunner, catalogs?: AgentModels['tools']): string | undefined {
  const c = catalogs?.[runner]
  if (!c) return undefined
  if (c.status === 'not_installed') return `${RUNNER_WORDS[runner]} is not installed. ${notInstalledHelp(runner, catalogs)}`
  if (runner === 'claude' && c.signed_in === false) return SIGN_IN_HELP
  if (c.status === 'failed') return `${RUNNER_WORDS[runner]} didn't say which models it offers${c.error ? ` (${c.error})` : ''}.`
  return undefined
}

/** Short names for the permission chip. */
export const PERMISSION_CHIP: Record<AgentPermissions, string> = {
  auto: 'Auto',
  edits: 'Ask before commands',
  ask: 'Ask before changes',
  bypass: 'Never ask',
}

/** Where a runner's own model choice is made, for "Default (…)". */
export const TOOL_MODEL_HOME: Partial<Record<AgentRunner, string>> = {
  claude: 'Claude Code',
  codex: 'Codex',
}

/** The default when neither the workspace nor the repo sets one. */
export const DEFAULT_PERMISSIONS: AgentPermissions = 'auto'

/** Where the permissions page lives. */
export const PERMISSIONS_LINK = '/settings/agents'

/** One line saying how agents run in a workspace. */
export function settingsLine(s: AgentSettings | undefined): string {
  const runner = s?.runner ?? 'claude'
  const parts = [RUNNER_WORDS[runner]]
  if (s?.model) parts.push(s.model)
  if (s?.effort) parts.push(`${s.effort} effort`)
  if (s?.check) parts.push(`checks: ${s.check}`)
  if (runner === 'claude') parts.push(PERMISSION_SHORT[s?.permissions ?? DEFAULT_PERMISSIONS])
  if (runner === 'claude' && s?.sandbox) parts.push('sandboxed')
  if (s?.max) parts.push(`up to ${s.max} at once`)
  if (s?.auto_land === false) parts.push('lands when you click Land')
  if (s?.conflicts === 'manual') parts.push('you resolve conflicts')
  if (s?.fix_checks === 'manual') parts.push('you fix failing checks')
  if (s?.seed === 'off') parts.push('cold builds')
  if (s?.review === 'agent') parts.push(`reviewed by ${s.reviewer && s.reviewer !== runner ? RUNNER_WORDS[s.reviewer] : 'a second agent'}`)
  if (s?.setup) parts.push(`sets up: ${s.setup}`)
  if (s?.build_lock) parts.push('one build at a time')
  return parts.join(' · ')
}

// Mirrors `guess_mode` in crates/agentvc-core/src/agent.rs: keep the two in step.
const EDITS_BRANCH = new RegExp(
  [
    String.raw`\b(squash\w*|fold\w*|reword\w*|amend\w*|fixup|rebase\w*|restack\w*)\b`,
    String.raw`\b(commit|pr|pull request)\s+(message|description|title|body)s?\b`,
    String.raw`\b(description|title|body)\s+of\s+(the\s+|this\s+|my\s+)?(pr|pull request|commit|branch)\b`,
    String.raw`\b(this|the\s+current|current|same)\s+(branch|pr|pull request|commit)\b`,
    String.raw`\b(in|into)\s+(place|one\s+(commit|pr|branch))\b`,
    String.raw`\b(combine|merge|collapse|join)\s+(the\s+|these\s+|all\s+)?(\w+\s+)?(commits|branches|prs|changes)\b`,
    String.raw`\b(address|fix|resolve|apply)\s+(the\s+|all\s+)?(review|comments|feedback)\b`,
    String.raw`\brewrite\s+(the\s+)?history\b`,
  ].join('|'),
  'i',
)

/** Where an agent's work goes when the person leaves it to the prompt: asking to change the branch itself (squash, reword, fix its review, update its PR) revises it; anything else is a new branch on top. */
export function guessMode(prompt: string): 'new' | 'revise' {
  return EDITS_BRANCH.test(prompt) ? 'revise' : 'new'
}
