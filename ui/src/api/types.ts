// Types mirroring the JSON served by `agentvcd` (crates/agentvcd/src/api.rs
// and agentvc-core). Keep in sync by hand: the API is small and stable.

export type Status = 'exploring' | 'passed' | 'failed' | 'abandoned' | 'promoted'

export const STATUSES: readonly Status[] = [
  'exploring',
  'passed',
  'failed',
  'promoted',
  'abandoned',
]

/** Unix seconds. */
export type Timestamp = number

export interface SpaceInfo {
  workdir: string
  name: string
  format_version: number
  daemon_version: string
  /** The space (project) this checkout belongs to; absent from older daemons. */
  project?: SpaceRef | null
  machine?: string
  folder?: string
}

/** A space: one project that humans and agents work on together. It holds workspaces. */
export interface SpaceRef {
  /** Stable id, the same on every machine. */
  id: string
  name: string
  /** What identifies it: `agentvc.space`, else the remote's URL. */
  key: string
  source: 'config' | 'remote' | 'none'
}

export interface Task {
  id: number
  goal: string
  criteria: string | null
  created_at: Timestamp
}

export interface StatusCounts {
  total: number
  exploring: number
  passed: number
  failed: number
  abandoned: number
  promoted: number
}

export interface TaskSummary extends Task {
  attempts: StatusCounts
  updated_at: Timestamp
}

export interface Attempt {
  id: number
  task_id: number | null
  parent_attempt: number | null
  parent_snapshot: number | null
  actor: string
  model: string | null
  prompt: string | null
  status: Status
  reason: string | null
  view_path: string
  backend: string
  created_at: Timestamp
  /** Names (`agentvc tag`) on this attempt's snapshots. */
  tags?: string[]
}

export interface Snapshot {
  id: number
  attempt_id: number
  tree: string
  trigger: string
  /** Names (`agentvc tag`) on this snapshot. */
  tags?: string[]
  meta: Record<string, unknown> | null
  created_at: Timestamp
}

export interface TaskDetail {
  task: Task
  attempts: Attempt[]
}

export interface AttemptDetail {
  attempt: Attempt
  head: Snapshot | null
  snapshot_count: number
  children: number[]
  /** The attempt's own latest rebase; its diffs compare against this commit. */
  git_base: GitBase | null
  /** The git commit the head is based on (what `agentvc pr` parents on). */
  base_commit: string | null
  /** Its pull request, if `agentvc pr` opened one. */
  pr_url?: string | null
  /** The local branch `agentvc land` put it on. */
  landed?: Landing | null
  /** GitHub's checks, reviews and comment threads on its PR, as of the last refresh. */
  pr?: PrFeedback | null
}

/** What GitHub said about a PR at the last `agentvc pr --refresh`. */
export interface PrFeedback {
  url: string
  number: number
  state: 'open' | 'closed' | 'merged'
  draft: boolean
  merge_commit: string | null
  checks: {
    state: 'pass' | 'fail' | 'pending' | 'none'
    passed: number
    failed: number
    pending: number
    failing: string[]
    running: string[]
  }
  reviews: { author: string; state: string; body: string }[]
  decision: 'approved' | 'changes_requested' | 'none'
  threads: {
    path: string
    line: number | null
    resolved: boolean | null
    outdated: boolean
    comments: { author: string; body: string; url: string | null }[]
  }[]
  unresolved: number
  refreshed_at: Timestamp
}

/** Where `agentvc land` put an attempt. */
export interface Landing {
  branch: string
  commit: string
  mode: string
  created_at: Timestamp
}

/** A commit an attempt was rebased onto. */
export interface GitBase {
  attempt_id: number
  snapshot_id: number
  commit: string
  tree: string
  created_at: Timestamp
}

export type ChangeKind = 'added' | 'modified' | 'removed'

export interface FileChange {
  path: string
  kind: ChangeKind
}

export interface DiffResponse {
  /** Null when the base is a git commit (`a_ref` is then `git:<commit>`). */
  a: Snapshot | null
  b: Snapshot
  a_ref: Ref
  b_ref: Ref
  changes: FileChange[]
}

export interface FileResponse {
  ref: string
  snapshot: number | null
  path: string
  mode: 'file' | 'executable' | 'symlink'
  oid: string
  size: number
  binary: boolean
  too_large: boolean
  content: string | null
  /**
   * Set for a Git LFS file: the pointer git stores. `content` is what it
   * points to, or the pointer text when the local LFS store lacks it.
   */
  lfs?: { oid: string; size: number }
}

/**
 * `aN` (latest state of an attempt), `sN` (one snapshot), or `git:<commit>`
 * (a commit an attempt was rebased onto).
 */
export type Ref = `a${number}` | `s${number}` | `git:${string}` | BrowseRef

/**
 * Refs for browsing (#171): the trunk, a branch tip, an agent's live
 * worktree, a workspace's working tree.
 */
export type BrowseRef = 'main' | `branch:${string}` | `agent:${string}` | `workspace:${string}`

export type DaemonEvent =
  | { type: 'hello'; workdir: string }
  | { type: 'task_created'; task: Task }
  | { type: 'attempt_created'; attempt: Attempt }
  | { type: 'attempt_updated'; attempt: Attempt; previous_status: Status }
  | { type: 'snapshot_created'; snapshot: Snapshot }
  | { type: 'agent_changed'; agent: string; state: AgentState }
  | { type: 'agent_text'; agent: string; text: string }
  | { type: 'comments_changed'; targets: string[] }
  /** A background ask of the tools for their models finished: GET /api/agent-models again. */
  | { type: 'agent_models_changed' }
  | { type: 'swarms_changed' }
  | { type: 'resync' }

export interface ApiErrorBody {
  /** Some codes carry more fields, e.g. `conflict` has `paths` and `onto`. */
  error: { code: string; message: string; [key: string]: unknown }
}

// ---- review endpoints (crates/agentvcd/src/review.rs) ----------------------

export interface CheckResult {
  passed: boolean
  exit_code: number | null
  snapshot: number
  /** The check's name (`tests` unless named otherwise); absent for old run checks. */
  name?: string
  /** Recorded on an older state than the version's latest (e.g. before an update from main). */
  stale?: boolean
  /** `pass · 120 passed · 2m 03s`. */
  summary?: string
}

/** What `agentvc annotate` (and the Claude Code hooks) recorded about the agent. */
export interface AgentSummary {
  models: string[]
  cost_usd: number | null
  tokens_in: number | null
  tokens_out: number | null
  notes: { text: string; actor: string; created_at: Timestamp }[]
  /** Paths or URLs. */
  transcripts: string[]
  annotations: number
}

export interface AttemptStats {
  attempt: number
  snapshots: number
  check: CheckResult | null
  last_exit_code: number | null
  cost_usd: number | null
  tokens: number | null
  /** Seconds from creation to the latest snapshot. */
  duration_s: number
  run_ms: number | null
  summary: string | null
  last_activity: Timestamp
  agent?: AgentSummary
}

export type InboxReason = 'ready_to_pick' | 'failed' | 'checks_failed' | 'changes_requested'

export interface InboxItem {
  task: Task
  attempts: StatusCounts
  reasons: InboxReason[]
  best_check: 'passed' | 'failed' | null
  candidates: number[]
  cost_usd: number | null
  updated_at: Timestamp
  /** The promoted attempt's PR feedback, for `checks_failed` and `changes_requested`. */
  pr?: PrFeedback | null
}

export type CellKind = 'unchanged' | 'added' | 'modified' | 'removed'

export interface CompareCell {
  kind: CellKind
  oid: string | null
  added: number
  removed: number
  binary: boolean
}

export interface CompareFile {
  path: string
  /** Every attempt has the same content here. */
  same: boolean
  cells: CompareCell[]
}

export interface CompareColumn {
  attempt: Attempt
  head: Snapshot
  stats: AttemptStats
  files_changed: number
  lines_added: number
  lines_removed: number
}

export interface CompareResponse {
  base: Snapshot
  columns: CompareColumn[]
  files: CompareFile[]
}

export interface ActionResponse {
  attempt: Attempt
  closed_siblings: number[]
}

// ---- live board (crates/agentvcd/src/live.rs) -----------------------------

export interface LiveRun {
  id: number
  command: string[]
  check_command: string | null
  started_at: Timestamp
  alive: boolean
  log_tail: string[]
}

export interface LiveAttempt {
  attempt: Attempt
  task_goal: string | null
  head: Snapshot | null
  stats: AttemptStats
  files_changed: number
  files: FileChange[]
  /** Path → other running attempts that changed it too. */
  overlaps: Record<string, number[]>
  run: LiveRun | null
}

export interface StopResponse {
  run: number
  pid: number
  signal: string
}

// ---- rebase (crates/agentvcd/src/rebase.rs) -------------------------------

export interface RebaseResult {
  attempt: number
  onto: string
  /** What `onto` was resolved from, e.g. `origin/main`. */
  onto_ref: string
  from: string | null
  /** False when the attempt was already based on `onto`. */
  rebased: boolean
  snapshot: Snapshot | null
  changes: FileChange[]
  /** Files left with conflict markers (only with keep_conflicts). */
  conflicts: string[]
  view_updated: boolean
  status: Status
}

export interface RebaseResponse {
  rebase: RebaseResult
  attempt: Attempt
}

export interface TakeOptions {
  /** The attempt to take from, as aN. */
  source: string
  /** Changed files, directories or globs to take whole. */
  paths?: string[]
  /** Single hunks as FILE:N, numbered from 1. */
  hunks?: string[]
  keep_conflicts?: boolean
}

export interface TakeResult {
  into: number
  source: number
  source_snapshot: number
  mode: 'take' | 'merge'
  taken: { path: string; kind: 'added' | 'modified' | 'removed' }[]
  snapshot: Snapshot | null
  changes: { path: string; kind: 'added' | 'modified' | 'removed' }[]
  conflicts: string[]
  status: Status
}

export interface TakeResponse {
  take: TakeResult
  attempt: Attempt
}

export interface RebaseOptions {
  onto?: string
  keep_conflicts?: boolean
  no_fetch?: boolean
}

// ---- history queries (crates/agentvc-core/src/query.rs, blame.rs) ---------

/** Filters for `GET /api/query`; every field narrows the result (AND). */
export interface QueryParams {
  task?: number
  status?: Status[]
  /** Substring of the actor, e.g. `claude`. */
  actor?: string
  model?: string
  /** Paths, directories or globs the attempt changed (any of them). */
  touched?: string[]
  /** `2h`, `3d`, `1w`, `YYYY-MM-DD` or Unix seconds. */
  since?: string
  /** KEY=VALUE pairs on the attempt's snapshot meta (all of them). */
  meta?: string[]
  /** Substring of the prompt or reason. */
  grep?: string
}

/** One attempt matching a query (`agentvc log --flat --json`). */
export interface QueryRow {
  id: number
  task_id: number | null
  task: string | null
  parent_attempt: number | null
  actor: string
  model: string | null
  status: Status
  reason: string | null
  created_at: Timestamp
  snapshots: number
  last_snapshot_at: Timestamp | null
  meta: Record<string, string>
  /** Files it changed that match `touched`; absent without that filter. */
  touched?: string[] | null
}

export type BlameOrigin =
  | {
      kind: 'snapshot'
      snapshot: number
      attempt: number
      actor: string
      model: string | null
      trigger: string
      created_at: Timestamp
      /** For a `take`/`merge` snapshot: the attempt it came from, as aN. */
      source?: string
    }
  | { kind: 'git'; commit: string; author: string; time: Timestamp; summary: string }
  | { kind: 'working'; attempt: number }

export interface BlameLine {
  line: number
  text: string
  origin: BlameOrigin
}

export interface Blame {
  attempt: number
  path: string
  snapshot: number | null
  working: boolean
  lines: BlameLine[]
}

// ---- branch graph (crates/agentvcd/src/graph.rs) ---------------------------

export interface TrunkCommit {
  commit: string
  summary: string
  time: Timestamp
  /** False for a base commit that is not on the upstream branch. */
  on_upstream: boolean
}

export interface GraphAttempt {
  attempt: Attempt
  base_commit: string | null
  /** Commits on the upstream its base lacks; null when unknown. */
  behind: number | null
  /** Conflicted files still open. */
  conflicts: number
  head_snapshot: number | null
  pr: { number: number; url: string; state: 'open' | 'closed' | 'merged' | null } | null
  /** Stacked onto another version: that version and the snapshot of it this one is on. */
  stacked_on?: { attempt: number; snapshot: number }
  /** The latest recorded test result (`agentvc check`, or `run --check`). */
  tests?: { name: string; passed: boolean; stale: boolean; snapshot: number; summary: string }
  /** Model, cost, tokens, notes and transcripts (`agentvc annotate`). */
  agent?: AgentSummary
}

export interface Graph {
  /** Like `origin/main`, or `HEAD` without a remote. */
  upstream: string
  /** Newest first. */
  trunk: TrunkCommit[]
  attempts: GraphAttempt[]
}

export interface UndoResponse {
  op: number
  undid: { id: number; kind: string; summary: string }
  warnings: string[]
}

export interface PrResponse {
  pr: { number: number; url: string; updated: boolean; base: string; repo: string }
  attempt: Attempt
}

// ---- conflicts (crates/agentvcd/src/conflicts.rs) --------------------------

export interface ConflictHunk {
  index: number
  line: number
  ours: string
  base: string | null
  theirs: string
  ours_label: string
  theirs_label: string
}

export interface ConflictFile {
  path: string
  hunks: ConflictHunk[]
  text: string
}

export interface ConflictsResponse {
  attempt: Attempt
  conflicts: { id: number; path: string; operation: string; theirs_label: string | null }[]
  files: ConflictFile[]
}

export type HunkTake = 'ours' | 'theirs' | 'both' | 'both-theirs-first' | 'base' | 'custom'

export interface ResolveResponse {
  resolve: { path: string; resolved_hunks: number; remaining_hunks: number; open: string[] }
  attempt: Attempt
}

/** What a rebase would do (`preview: true`); nothing is changed. */
export interface RebasePreview extends RebaseResult {
  resolved: { path: string; strategy: string; hunks: number; remaining: number }[]
  conflict_files: { path: string; strategy: string; hunks: number; remaining: number }[]
  preview: boolean
}

// ---- workspaces (every worktree's stack; docs/stacks.md "Workspaces") ------

export interface WsBranch {
  name: string
  workspace: string
  parent: string
  parent_kind: 'trunk' | 'stack' | 'other_window' | 'branch'
  parent_workspace: string | null
  parent_rev: string
  tip: string | null
  commits: number
  needs_restack: boolean
  behind: number
  conflicts: number
  current: boolean
  depth: number
  children: string[]
  pr: { number: number; state: string | null; status?: PrBrief; url?: string } | null
  attempt: number | null
  task: number | null
  status: string | null
  /** Open review comments on it. */
  comments?: number
  /** What this workspace last pushed for it; not `tip` means commits not on its PR yet. */
  pushed?: string
}

/** A stack PR's checks and review as last fetched (`stack log --prs`, the daemon's poller). */
export interface PrBrief {
  checks: 'pass' | 'fail' | 'pending' | 'none'
  failing?: string[]
  review: 'approved' | 'changes_requested' | 'none'
  unresolved: number
  mergeable: boolean | null
  mergeable_state?: string
  head: string | null
  at: number
  /** Checks still running. */
  pending?: number
  /** What agentvc did by itself about `head`'s failing checks: the agent fixing them, or why none. */
  auto_fix?: AutoFix
}

/** Failing checks of one PR head, handed to an agent or not. */
export interface AutoFix {
  head: string
  agent?: string
  skipped?: string
  /** Sent to the agent open in the editor on the branch (its session) instead of a new agent. */
  editor?: string
  note?: string
  at: number
}

/** A fix agent's PR head and failing checks. */
export interface CheckFix {
  branch: string
  pr: number
  head: string
  failing: string[]
  /** A person asked for it (Fix with an agent). */
  asked?: boolean
  /** The commit pushed to the PR once the fix landed. */
  pushed?: string
  push_error?: string
  /** It changed no files: nothing landed or pushed, the checks are the person's again. */
  unchanged?: boolean
}

export type WsOp =
  | { op: 'move'; branch: string; onto: string }
  | { op: 'restack'; branch?: string }
  | { op: 'rename'; branch: string; new_name: string }
  | { op: 'delete'; branch: string }
  | { op: 'checkout'; branch: string }
  /** Start `branch` on `parent` (the trunk or a stacked branch) and check it out; worktree edits come along. */
  | { op: 'create'; branch: string; parent?: string }
  | { op: 'undo' }
  | { op: 'merge'; branch: string }
  /** Merge once checks and reviews pass; the daemon does it. */
  | { op: 'merge_when_ready'; branch: string }
  | { op: 'cancel_merge'; branch: string }
  | { op: 'sync' }
  /** Every branch, or `branch` and the branches below it. */
  | { op: 'submit'; branch?: string }
  /** Commit every uncommitted change: onto the checked-out branch, or as `new_branch` on top of it. */
  | { op: 'commit'; message: string; new_branch?: string }

export interface WsRequest {
  id: string
  workspace: string
  op: string
  branch?: string
  onto?: string
  new_name?: string
  from?: string
  created_at: number
  status: 'queued' | 'applied' | 'failed' | 'cancelled'
  reason?: string
  code?: string
  finished_at?: number
}

/** Why a merge waits or gave up. */
export interface MergeStop {
  branch: string
  number: number | null
  code: string
  message: string
}

/** A merge that happens by itself once everything up to `branch` is ready. */
export interface AutoMerge {
  branch: string
  /** When it was asked for. */
  at: number
  /** The branches it merges, each with the change it had then. */
  pins: Record<string, string>
  waiting?: MergeStop
  /** It gave up; it stays until asked again or dismissed. */
  stopped?: MergeStop
}

export interface WorkspaceInfo {
  id: string
  name: string
  kind: 'main' | 'worktree' | 'remote'
  /** The machine it lives on. */
  machine: string
  /** Its folder there. */
  path: string
  /** `path` for people: `~/...` under the home directory. */
  folder?: string
  /** On the machine that listed it. */
  this_machine?: boolean
  /** The OS account that created it, when known. */
  user?: string
  here: boolean
  state: 'idle' | 'agent_running'
  busy?: { since: number; seen: number; by: string | null }
  last_seen: number | null
  current: string | null
  trunk: string
  base_ref: string
  base: string | null
  pending: { branch: string; onto: string } | null
  branches: WsBranch[]
  requests: WsRequest[]
  /** Main worktree of the checkout (clone) it belongs to. */
  checkout: string
  /** In another checkout (folder) of this space on this machine. */
  other_checkout: boolean
  /** How agents started here run; empty fields fall back to the repo's defaults. */
  agent_settings?: AgentSettings
  /** Merges asked for ahead of time (`merge_when_ready`), and those that gave up. */
  auto_merge?: AutoMerge[]
  /** The coding tool that made this worktree for one of its agents, e.g. `Claude Code`. */
  tool?: string
  /** For a tool's worktree: the workspace it belongs under. */
  nested_in?: string
  /** Files changed in its folder and not committed (the first 50). */
  uncommitted?: string[]
  uncommitted_count?: number
}

export interface WorkspaceList {
  here: string | null
  /** The space this checkout belongs to: every checkout of it on this machine is listed. */
  space: string | null
  /** That space with its id and name. */
  space_info?: SpaceRef | null
  /** The machine that listed them. */
  machine?: string
  workspaces: WorkspaceInfo[]
}

export interface WsEditOutcome {
  outcome: 'applied' | 'queued'
  request_id: string
  workspace: string
  reason?: string
  /** With `keep_conflicts`, a restack that stopped says where; with `resolve`, `resolving` lists the agents. */
  result?: { resolving?: Resolving[]; conflict?: { branch: string; paths: string[] } | null; restack?: { conflict?: { branch: string; paths: string[] } | null }; merged?: { branch: string; number: number }[]; queued?: { branch: string; number: number }[]; native_stack?: number | null; pushed?: string[]; prs?: { branch: string; number: number; url: string }[]; above?: string[]; held?: { branch: string; code: string; reason: string }[]; stopped?: { branch: string; code: string; message: string } | null }
}

/** A restack stopped on a conflict in a workspace. Hunks are from the branch's side: `ours` is the branch. */
export interface WsConflicts {
  workspace: string
  stopped: boolean
  branch: string | null
  parent: string | null
  onto: string | null
  subject: string | null
  files: { path: string; hunks: ConflictHunk[]; text: string }[]
}

export interface WsResolve {
  path: string
  remaining_hunks: number
  open: string[]
}

export interface WsFinish {
  outcome: 'continued' | 'stopped' | 'aborted'
  conflicts: WsConflicts | null
}

export interface BranchDetail {
  workspace: string
  name: string
  parent: string
  base: string
  tip: string
  current: boolean
  commits: { commit: string; subject: string; author: string; time: number }[]
  /** `change` names the file's exact change (blob ids); no counts for binaries. */
  files: { path: string; kind: ChangeKind; insertions?: number; deletions?: number; change?: string }[]
}

// ---- agents (crates/agentvcd/src/agents.rs) ---------------------------------

export type AgentState =
  | 'queued'
  | 'running'
  | 'asking'
  | 'needs_approval'
  | 'ready'
  | 'tests_failing'
  | 'failed'
  | 'stopped'
  | 'landing'
  | 'landed'
  | 'discarded'

export interface AgentQuestion {
  id: string
  kind: 'ask' | 'approve'
  text: string
  tool?: string
  input?: unknown
  asked_at: number
}

export interface Agent {
  id: string
  title: string
  prompt: string
  workspace: string
  workspace_name: string
  start: { branch: string; commit: string; trunk: boolean }
  /** `resolve`: it resolves a restack of `start.branch` that conflicted (`conflict`). */
  mode: 'new' | 'revise' | 'resolve'
  branch: string
  /** The branches holding its work, bottom first, when it made one per review (empty: all on `branch`). */
  stack?: string[]
  worktree: string
  runner: string
  permissions?: AgentPermissions
  sandbox?: boolean
  /** The permission mode Claude Code reported when it started. */
  claude_mode?: string
  model?: string
  check?: string
  machine: string
  state: AgentState
  created_at: number
  updated_at: number
  started_at: number | null
  finished_at: number | null
  /** When the turn under way began. */
  turn_started_at?: number | null
  /** Seconds spent working, the turn under way included. */
  seconds: number
  cost_usd: number
  turns: number
  last_step: string | null
  question: AgentQuestion | null
  tests: { command: string; exit_code: number | null; passed: boolean; tail: string[]; duration_ms: number } | null
  result: { commit: string | null; files: number; insertions: number; deletions: number; paths: string[]; changes?: { path: string; kind: ChangeKind; insertions?: number; deletions?: number; change?: string }[] } | null
  error: string | null
  /** `automatic`: auto-land put it there when the agent finished. */
  landed: { outcome: 'applied' | 'queued'; request_id: string; branch: string; at: number; automatic?: boolean; from?: AgentState; head?: string } | null
  /** Lands by itself when a turn ends with its checks passing. */
  auto_land?: boolean
  /** Why the last automatic landing did not happen (it waits for Land). */
  land_error?: string
  messages: { from: 'you' | 'agent' | 'reviewer'; text: string; at: number }[]
  /** Resolve agents: the restack it resolves. */
  conflict?: HandOff
  /** Resolve agents: files still holding conflict markers when it stopped. */
  markers_left?: string[]
  /** Fix agents: the PR whose failing checks it fixes; its work lands and is pushed by itself. */
  fix?: CheckFix
  stale: boolean
  /** Running, but its runner has written nothing for `agentvc.agents-stall-after` (default 15m). */
  stalled?: boolean
  /** Rank in Needs you, 1 most urgent; null when it does not need you. */
  urgency: number | null
  waiting_since: number | null
  /** Your message(s) waiting for its next turn. */
  pending_reply?: string | null
  /** A "send now" message is interrupting its turn. */
  steer?: boolean
  /** While it works: the reply it is writing now, as far as it streamed in. */
  live_text?: string
}

/** A branch whose restack conflicted, handed to an agent: `commit` of it clashed with `parent` at `onto`. */
export interface HandOff {
  branch: string
  parent: string
  old: string
  onto: string
  partial: string
  commit: string
  subject: string
  paths: string[]
  tree: string
  rest: number
}

/** What a conflicting branch went to on a `resolve` edit. */
export interface Resolving {
  branch: string
  paths: string[]
  agent?: string
  error?: string
  code?: string
}

export type AgentConflicts = 'agent' | 'manual'
export type AgentFixChecks = 'agent' | 'manual'
/** Who writes PR descriptions on `stack submit`. */
export type PrDescriptions = 'agent' | 'plain' | 'off'

export interface AgentList {
  agents: Agent[]
  needs_you: number
  working: number
  limit: number
  machine: string
  /** False in the hosted UI when that machine's daemon runs without --allow-remote-agents: agents can be watched, not started or answered. */
  can_steer: boolean
}

export interface AgentStep {
  at: number
  /** `output` is a tool call's result, paired with its `tool` step by `id`. */
  kind: 'text' | 'tool' | 'output' | 'thinking' | 'you' | 'reviewer' | 'question' | 'result' | 'check' | 'line'
  text: string
  id?: string
  /** `tool`: Bash, Read, Edit, Write… */
  tool?: string
  /** `tool`: its whole input (shortened when `cut`). */
  input?: Record<string, unknown>
  /** `output`: the tool reported an error. */
  error?: boolean
  /** Shortened for the list; `api.agentTool` has it in full. */
  cut?: boolean
}

export interface AgentToolCall {
  call: AgentStep | null
  output: AgentStep | null
}

export interface StartAgent {
  workspace: string
  from: string
  at?: string
  prompt: string
  /** Left out: the prompt decides (see guessMode). */
  mode?: 'new' | 'revise'
  model?: string
  effort?: string
  check?: string
  runner?: AgentRunner
  permissions?: AgentPermissions
  /** Land by itself when it finishes; unset: the workspace's setting. */
  auto_land?: boolean
}

export type AgentRunner = 'claude' | 'codex' | 'cursor' | 'command'
export type AgentPermissions = 'auto' | 'edits' | 'ask' | 'bypass'

/** `agentvc workspace agents`: how agents started in a workspace run. */
export interface AgentSettings {
  runner?: AgentRunner
  command?: string
  model?: string
  /** Claude Code's --effort, Codex's model_reasoning_effort; unset: the tool's own. */
  effort?: string
  check?: string
  permissions?: AgentPermissions
  /** Claude Code: run commands in its sandbox (writes only in the worktree). */
  sandbox?: boolean
  max?: number
  /** Land an agent's work by itself when it finishes with checks passing (default true). */
  auto_land?: boolean
  /** What a restack that conflicts does: an agent resolves it for review (default), or it stops for you. */
  conflicts?: AgentConflicts
  /** Who writes PR descriptions on submit: an agent from the diff and conversation (default), agentvc's plain summary, or nobody. */
  pr_descriptions?: PrDescriptions
  /** What failing PR checks do: an agent fixes them and pushes the fix (default), or they wait for you. */
  fix_checks?: AgentFixChecks
  /** How an agent's worktree gets the workspace's build and dependency folders: copy-on-write clones (auto, default), else copies, hard links, or none. */
  seed?: AgentSeed
  /** Folders to seed (relative, `*` = one level); unset: git config agentvc.seed, else the usual build folders. */
  seed_paths?: string[]
  /** One build at a time in this space on this machine: agents' checks and build tools wait for each other (default off). */
  build_lock?: boolean
  /** Build tools that take the build lock in agents' worktrees; unset: cargo, make, bazel, ... */
  build_commands?: string[]
  /** Ignored files an agent's worktree gets a copy of; unset: .env and friends; ["none"]: nothing. */
  env_files?: string[]
  /** Shell command run once in each fresh agent worktree before the agent starts. */
  setup?: string
  /** Who looks at finished work first: you (off, default), or a second agent whose comments go back to the first before the work lands. */
  review?: AgentReview
  /** The program that reviews; unset: the runner. */
  reviewer?: AgentRunner
  review_model?: string
}

export type AgentReview = 'off' | 'agent'

export type AgentSeed = 'auto' | 'copy' | 'hardlink' | 'off'

export interface WorkspaceAgentSettings {
  workspace: string
  workspace_name: string
  settings: AgentSettings
  /** Repo defaults (git config agentvc.agent-*) under the workspace's. */
  defaults: AgentSettings
  machine_limit: number
  /** The model each runner's own tool picks when none is set (Claude Code's /model), by runner. */
  tool_models?: Partial<Record<AgentRunner, ToolModel>>
  /** The effort each tool uses when none is set, and where it was found. */
  tool_efforts?: Partial<Record<AgentRunner, ToolEffort>>
}

/** One model an installed tool's own menu offers (`agentvc agent models`). */
export interface ToolModelChoice {
  /** What --model takes: opus, gpt-6-astra. */
  id: string
  label: string
  detail?: string
  /** Effort levels it takes, when the tool says. */
  efforts?: string[]
  /** The one the tool runs when given no --model. */
  default?: boolean
  /** The full model id an alias runs now (Claude: opus -> claude-opus-5-5). */
  resolved?: string
}

/**
 * How asking a tool for its models went: `asking` is no answer yet (being
 * asked now). Older daemons leave it out, which means `ok`.
 */
export type ToolCatalogStatus = 'ok' | 'not_installed' | 'failed' | 'asking'

/** What one installed tool offers, asked from the tool and cached for a few hours. */
export interface ToolCatalog {
  /** A failed tool may still carry its last good list. */
  models: ToolModelChoice[]
  /** The tool's own default when no entry is it, e.g. "Opus 5.5". */
  default_detail?: string
  source: string
  /** Seconds since the epoch; 0 when never asked. */
  fetched_at: number
  /** The program asked, e.g. /usr/local/bin/codex. */
  program?: string
  program_mtime?: number
  /** Absent from older daemons: read it as `ok`. */
  status?: ToolCatalogStatus
  /** One short line when the last ask failed. */
  error?: string
  /** An ask of this tool is in flight (the list may be an older one). */
  refreshing?: boolean
  /** Seconds since the epoch of the last failed ask. */
  failed_at?: number
  /** Claude only: false when Claude Code is not signed in. */
  signed_in?: boolean
  /** Claude only: the full model id its default runs now, e.g. claude-opus-5-5. */
  default_model?: string
}

/**
 * GET /api/agent-models: each runner's catalog. Newer daemons answer at once
 * with all three runners and ask the tools in the background; older ones list
 * only the installed tools that answered.
 */
export interface AgentModels {
  tools: Partial<Record<AgentRunner, ToolCatalog>>
  /** Some tool is being asked; `agent_models_changed` follows when done. */
  refreshing?: boolean
}

/** A tool's own effort setting, e.g. effortLevel in ~/.claude/settings.json. */
export interface ToolEffort {
  effort: string
  source: string
}

/** A tool's own model choice and where it was found, e.g. ~/.claude/settings.json. */
export interface ToolModel {
  model: string
  source: string
}

/** A file of the person's Claude Code setup that agents inherit. */
export interface SetupSource {
  label: string
  path: string
  found: boolean
  /** `claude`: Claude Code reads it itself; `agentvc`: passed on to the agent. */
  via: 'claude' | 'agentvc'
}

export interface ClaudeSetup {
  sources: SetupSource[]
  allow: string[]
  ask: string[]
  deny: string[]
  mcp_servers: { name: string; scope: 'user' | 'local' | 'project' | 'agentvc' }[]
  /** Settings left out so the agent stays in its worktree. */
  dropped: string[]
}

export interface WorkspacePermissions {
  workspace: string
  workspace_name: string
  path: string
  runner: AgentRunner
  permissions: AgentPermissions
  permissions_from: 'workspace' | 'repo' | 'default'
  claude_mode: string
  sandbox: boolean
  setup?: ClaudeSetup
}

/** `GET /api/agent-permissions`: what agents may do. */
export interface PermissionsReport {
  guard_rails: string[]
  workspaces: WorkspacePermissions[]
  agents: {
    id: string
    title: string
    workspace: string
    workspace_name: string
    state: AgentState
    runner: AgentRunner
    permissions?: AgentPermissions
    claude_mode?: string
    sandbox: boolean
    worktree: string
  }[]
}

// ---- review comments (crates/agentvcd/src/comments.rs) ---------------------

/** `branch:WS/NAME`, `agent:agN` or `attempt:aN`. */
export type CommentTarget = string

export type CommentSide = 'old' | 'new'
export type CommentState = 'pending' | 'open' | 'addressed' | 'resolved'

export interface CommentAnchor {
  path: string
  side: CommentSide
  start: number
  end: number
  rev?: string
  lines: string[]
  before: string[]
  after: string[]
  hash: string
}

export interface ReviewComment {
  id: number
  /** `human:NAME`, `agent:agN`, `github:LOGIN`. */
  author: string
  body: string
  at: Timestamp
  github_id?: number
}

/** Where a thread is on GitHub (#170). */
export interface CommentGithub {
  repo?: string
  pr: number
  thread?: string
  comment?: number
  url?: string
  /** Resolved there when last seen; absent for a comment in a review's body. */
  resolved?: boolean
  /** Why the last push to GitHub failed; the next sync tries again. */
  error?: string
}

/** What `POST /api/comments/sync` did. */
export interface CommentSync {
  repo: string
  pr: number
  imported: string[]
  updated: string[]
  pushed: string[]
  errors: string[]
}

export interface CommentThread {
  id: string
  target: { kind: 'branch' | 'agent' | 'attempt'; workspace?: string; name: string }
  anchor?: CommentAnchor
  state: CommentState
  comments: ReviewComment[]
  source: 'local' | 'github'
  github?: CommentGithub
  review?: string
  state_by?: string
  created_at: Timestamp
  updated_at: Timestamp
  /** Where its lines are now; absent when outdated or on the whole change. */
  current?: { start: number; end: number }
  outdated: boolean
}

/** The last time a second agent reviewed a target. */
export interface AiReview {
  state: 'running' | 'done' | 'failed'
  /** The program: "Claude Code (opus)". */
  by: string
  commit: string
  started_at: Timestamp
  finished_at?: Timestamp
  summary?: string
  /** New comments it made. */
  comments: number
  error?: string
}

export interface NewComment {
  target: CommentTarget
  lines?: { path: string; side: CommentSide; start: number; end?: number }
  body: string
  pending?: boolean
}

export interface SubmittedReview {
  review: { id: string; threads: string[]; agent?: string; delivered_via?: string; github_review?: number }
  threads: CommentThread[]
  /** `prompt`: the agent's next turn started; `queued`: it gets them at its next step; `editor`: the agent open in the editor on the branch gets them. */
  delivery: 'prompt' | 'queued' | 'waiting' | 'editor' | 'none'
  agent?: Agent
  editor?: EditorAgent
}

/** An agent open in the person's editor (Claude Code in VS Code or Cursor) on a workspace. */
export interface EditorAgent {
  session: string
  client: 'claude-code' | 'cursor' | string
  workspace: string
  path: string
  branch?: string
  state: 'working' | 'idle'
  started_at: number
  seen_at: number
  watcher?: number
}

// ---- code browsing (crates/agentvcd/src/code.rs) ---------------------------

/** A ref resolved to a tree, as `/api/tree` reports it. */
export interface ResolvedRef {
  ref: string
  kind: 'snapshot' | 'commit' | 'worktree'
  label: string
  tree: string
  commit: string | null
  snapshot: number | null
  attempt: number | null
  /** The folder on the daemon's machine holding these files, for Open in editor. */
  folder: string | null
  /** The ref's own base, which `changed=auto` marks against. */
  base: string | null
}

export interface TreeEntry {
  name: string
  path: string
  kind: 'dir' | 'file' | 'executable' | 'symlink'
  change?: ChangeKind
  /** Changed files under a directory. */
  changed?: number
}

export interface TreeResponse extends ResolvedRef {
  changed_base: string | null
  changes: FileChange[] | null
  path: string
  entries?: TreeEntry[]
  paths?: string[]
  truncated?: boolean
}

export interface SearchMatch {
  path: string
  line: number
  text: string
  ranges: [number, number][]
}

export interface SearchResponse {
  ref: string
  tree: string
  matches: SearchMatch[]
  files: number
  searched: number
  truncated: boolean
}

// ---- swarms (crates/agentvcd/src/swarms.rs) --------------------------------

export type SwarmTaskState = 'proposed' | 'open' | 'working' | 'review' | 'merged' | 'dropped'
export type SwarmRole = 'coordinator' | 'worker' | 'verifier'

/** One person's machine: `name` is `human:<name>`. */
export interface SwarmMember {
  id: string
  name: string
}

export interface SwarmTask {
  id: string
  title: string
  text: string
  files: string[]
  after: string[]
  state: SwarmTaskState
  added_by: string
  added_member: string
  added_at: number
  owner: SwarmMember | null
  claimed_at: number | null
  branch: string | null
  pr: number | null
  reason: string | null
  waits_for: string[]
}

export interface SwarmPost {
  /** Its number in the log, the same on every machine. */
  n: number
  at: number
  by: string
  member: string
  agent: string | null
  /** `posted`, or what happened: `claimed`, `submitted`, ... */
  kind: string
  task: string | null
  to: string[]
  text: string
  /** The messenger message it was carried over from. */
  via?: string
}

export interface SwarmAgent {
  name: string
  role: SwarmRole
  owner: SwarmMember
  task: string | null
  runner: string | null
  model: string | null
  added_at: number
  retired: boolean
  last_post: number | null
}

export interface Swarm {
  id: string
  goal: string
  started_by: string
  started_at: number
  updated_at: number
  closed: boolean
  tasks: SwarmTask[]
  members: (SwarmMember & { joined_at: number; active: boolean })[]
  agents: SwarmAgent[]
  feed: SwarmPost[]
}

/** An agent as its machine last told the others. */
export interface SwarmLiveAgent {
  state: AgentState
  needs_you: boolean
  seconds: number
  cost_usd: number
}

/** This machine's part in a swarm. */
export interface SwarmHere {
  taking: boolean
  max: number
  /** Whether a verifier checks finished work before it lands. */
  verifies: boolean
  /** Posts that name the person here, not seen yet. */
  for_me: number[]
  /** How each machine's agents are doing, by member id. */
  live: Record<string, { at: number; agents: Record<string, SwarmLiveAgent> }>
  /** Tasks others work on whose machine went quiet, and since when. */
  quiet: Record<string, number>
  /** The messenger channel that shows the swarm. */
  chat: { app: string; team: string; team_name: string; channel: string; token_here: boolean } | null
  /** Why this machine could not serve it. */
  chat_error?: string
  trusted: string[]
  allowed: string[]
  error?: string
  needs_ok: string[]
  held_posts: number[]
}

export interface SwarmLocalAgent {
  id: string
  state: AgentState
  needs_you: boolean
  last_step: string | null
  seconds: number
  cost_usd: number
}

export interface SwarmDetail {
  swarm: Swarm
  here: SwarmHere
  /** This machine's agents, by their name on the board. */
  agents: Record<string, SwarmLocalAgent>
  me: SwarmMember
  /** What to send somebody so that they can join. */
  invite: string
  /** The repo's page on github.com. */
  web: string | null
  /** Why the remote could not be asked for news. */
  error?: string
}

export interface SwarmSummary {
  id: string
  goal: string
  closed: boolean
  started_by: string
  updated_at: number
  tasks: number
  merged: number
  working: number
  people: number
  joined: boolean
  needs_you: number
}

export interface SwarmList {
  swarms: SwarmSummary[]
  /** Absent when the repo has no remote to share a swarm on. */
  me?: SwarmMember
  error?: string
}

export interface SwarmAction {
  run: { max?: number; verify?: boolean }
  plan: Record<string, never>
  join: Record<string, never>
  seen: { posts: number[] }
  pause: Record<string, never>
  leave: Record<string, never>
  allow: { tasks: string[] }
  trust: { member: string; on?: boolean }
  pass: { posts: number[]; on?: boolean }
  approve: { tasks: string[] }
  post: { text: string; task?: string }
  add: { title: string; text?: string; files?: string[]; after?: string[] }
  release: { task: string; reason?: string; force?: boolean }
  drop: { task: string; reason?: string }
  close: Record<string, never>
}
