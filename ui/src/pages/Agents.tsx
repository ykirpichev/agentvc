// The agent control center: "Needs you" (home), the Start agent box on a
// branch, and one page per agent. Every card answers in place, so a person
// can keep 10 to 20 agents moving without opening each one.

import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode, type RefObject } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router'
import { api } from '../api/client'
import { useLive, useStreamingText } from '../api/live'
import type { AgentReview, Agent, AgentConflicts, AgentFixChecks, AgentSeed, AgentStep, AgentList, AgentModels, AgentPermissions, AgentRunner, AgentSettings, PrDescriptions, ToolModel } from '../api/types'
import { useResource } from '../api/useResource'
import { useToolCatalogs } from '../api/agentModels'
import { BrowseCode } from '../components/BrowseCode'
import { ErrorNote, Skeleton } from '../components/bits'
import { Markdown } from '../components/Markdown'
import { AgentSteps } from '../components/AgentSteps'
import { useThreads } from '../core/comments'
import { useToast } from '../components/Toaster'
import { agentLink, agentState, agentsOn, canFollowUp, CONFLICT_WORDS, DEFAULT_BUILD_COMMANDS, DEFAULT_SEED_PATHS, FIX_CHECKS_WORDS, SEED_WORDS, PR_DESCRIPTION_WORDS, DEFAULT_PERMISSIONS, effortLabel, findModel, guessMode, modelEfforts, modelLabel, needsYou, notInstalledHelp, runnerModels, SIGN_IN_HELP, toolDefaultName, toolStatus, toolTrouble, PERMISSION_CHIP, PERMISSION_HELP, PERMISSION_WORDS, PERMISSIONS_LINK, resultWords, RUNNER_EFFORTS, RUNNER_WORDS, settingsLine, TOOL_MODEL_HOME, working } from '../core/agents'
import { ChipMenu, type MenuEntry } from '../components/ChipMenu'
import { Icon } from '../components/Icon'
import { branchLink } from '../core/links'
import { duration, money, plural, timeAgo } from '../lib/format'
import { useReview } from './reviewContext'
import { timeline, type TimelineItem } from '../core/timeline'
import { planOf } from '../core/plan'
import { AgentTabs, ChangesPanel, ChecksPanel, PlanCard, type AgentTab } from '../components/AgentPanels'
import './agents.css'

/** Whether this UI may start, answer and land agents: not the hosted UI of a machine that does not allow it. */
const useCanSteer = () => useReview().agents?.can_steer !== false

function WatchOnly({ machine }: { machine?: string }) {
  return (
    <p className="muted ag-hint">
      You can watch these agents from here. To start, answer or land them, use the UI on {machine ?? 'that machine'}, or start its daemon with{' '}
      <code>--allow-remote-agents</code>.
    </p>
  )
}

/** Run an agent action, toast the outcome and refetch. */
function useAgentAction() {
  const toast = useToast()
  const { refresh } = useLive()
  const [busy, setBusy] = useState(false)
  const act = async (fn: () => Promise<unknown>, done: string) => {
    setBusy(true)
    try {
      await fn()
      toast.ok(done, { undo: false })
      return true
    } catch (e) {
      toast.error(e)
      return false
    } finally {
      setBusy(false)
      refresh()
    }
  }
  return { busy, act }
}

function Dot({ a }: { a: Agent }) {
  return <span className={`ag-dot ag-${agentState(a).tone}`} aria-hidden />
}

function Where({ a }: { a: Agent }) {
  const st = agentState(a)
  return (
    <div className="ag-where">
      <span className={`ag-chip ag-chip-${st.tone}`}>{st.label}</span>
      <span>
        {a.workspace_name} ›{' '}
        <Link className="mono" to={branchLink(a.workspace, a.start.branch)}>
          {a.start.branch}
        </Link>{' '}
        → {a.mode === 'resolve' ? 'resolve clash' : a.mode === 'revise' ? 'new version' : 'new branch'}
      </span>
      {a.waiting_since !== null && <span className="muted">· waiting {timeAgo(a.waiting_since)}</span>}
    </div>
  )
}

function Meta({ a }: { a: Agent }) {
  const parts = [
    a.seconds > 0 ? duration(a.seconds) : null,
    a.cost_usd > 0 ? money(a.cost_usd) : null,
    a.result && a.result.files > 0 ? `${plural(a.result.files, 'file')}, +${a.result.insertions} −${a.result.deletions}` : null,
    a.tests ? (a.tests.passed ? 'tests pass' : 'tests fail') : null,
  ].filter(Boolean)
  return parts.length ? <span className="ag-meta">{parts.join(' · ')}</span> : null
}

/** A text box with a Send button that answers or replies to an agent. */
function ReplyBox({ a, placeholder, onSent, stop = true }: { a: Agent; placeholder: string; onSent?: () => void; stop?: boolean }) {
  const [text, setText] = useState('')
  const { busy, act } = useAgentAction()
  // While it works, a message steers it: now (its turn is interrupted and
  // it goes on with the message) or after its turn, like Claude Code and
  // Cursor. Stop is right here too.
  const working = a.state === 'running' || a.state === 'queued'
  const send = async (now: boolean) => {
    if (!text.trim() || busy) return
    const done = !working ? `Sent to ${a.title}.` : now ? 'Sent; it goes on with your message now.' : 'Queued; it gets your message when this turn ends.'
    if (await act(() => api.agentReply(a.id, text.trim(), working && now), done)) {
      setText('')
      onSent?.()
    }
  }
  return (
    <form
      className="ag-reply"
      onSubmit={(e) => {
        e.preventDefault()
        void send(true)
      }}
    >
      <textarea
        id={`reply-${a.id}`}
        rows={Math.min(8, Math.max(1, text.split('\n').length))}
        value={text}
        onChange={(e) => setText(e.target.value)}
        // Like the start composer: Enter sends, Shift+Enter is a new line;
        // while it works, Alt+Enter queues for after its turn.
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault()
            void send(!(working && e.altKey))
          }
        }}
        placeholder={working ? 'Steer it: Enter sends now, Alt+Enter after this turn…' : placeholder}
        aria-label={working ? 'Message to the working agent' : placeholder}
      />
      <button type="submit" className="btn btn-primary" disabled={busy || !text.trim()} title={working ? 'Interrupt its turn; it goes on with your message, keeping what it did' : undefined}>
        {working ? 'Send now' : 'Send'}
      </button>
      {working && (
        <>
          <button type="button" className="btn btn-ghost" disabled={busy || !text.trim()} onClick={() => void send(false)} title="It gets your message when this turn ends">
            After this turn
          </button>
          {stop && (
            <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void act(() => api.agentStop(a.id), 'Stopping; what it did so far is kept.')} title="Stop it; what it did so far is kept">
              <Icon name="stop" size={12} /> Stop
            </button>
          )}
        </>
      )}
    </form>
  )
}

/**
 * The conversation with an agent, like a chat in Claude Code or Cursor:
 * every reply it wrote, rendered as markdown, and the one it is writing now
 * as it streams in. Kept with the agent, so it is still here (and on the
 * branch its work landed on) after its work goes onto the stack.
 */
export function Conversation({ a, from, steps }: { a: Agent; from?: number; steps?: AgentStep[] }) {
  const streamed = useStreamingText(a.id)
  const working = WORKING_STATES.includes(a.state)
  const live = working ? (streamed ?? a.live_text ?? '') : ''
  const msgs = from ? a.messages.slice(from) : a.messages
  const last = msgs[msgs.length - 1]
  // Already in the conversation: the stream ended with it.
  const showLive = live.trim() !== '' && !(last?.from === 'agent' && last.text === live.trim())
  // Your messages still waiting for its next turn sit at the end.
  let waitingFrom = msgs.length
  if (a.state === 'running' && a.pending_reply) while (waitingFrom > 0 && msgs[waitingFrom - 1]!.from === 'you') waitingFrom--
  // With its steps, what it did between messages folds in between, like
  // "Worked for 21s" in Codex.
  // Built over the whole conversation, then cut to the messages shown (from
  // `from` on, with the work that led to the first of them); indexes are of
  // a.messages throughout.
  const start = from ?? 0
  let items: TimelineItem[] = steps ? timeline(a.messages, steps, working) : msgs.map((m, index) => ({ kind: 'message', m, index: index + start }))
  if (steps && start > 0) {
    const at = items.findIndex((it) => it.kind === 'message' && it.index >= start)
    items = at < 0 ? [] : items.slice(at > 0 && items[at - 1]!.kind === 'work' ? at - 1 : at)
  }
  const lastWork = items.length - 1 - [...items].reverse().findIndex((x) => x.kind === 'work')
  // Working, with its steps showing at the end: "Working for 12s" says so; a
  // line under it repeating the last step would say it twice.
  const liveWork = working && items.length > 0 && items[items.length - 1]!.kind === 'work'
  return (
    <ul className="ag-msgs" aria-live="polite">
      {items.map((it, k) =>
        it.kind === 'work' ? (
          <WorkItem key={`w${k}`} a={a} item={it} live={working && k === lastWork && k === items.length - 1} />
        ) : (
          <li key={it.index} className={`ag-msg ag-msg-${it.m.from}`}>
            <span className="ag-msg-who">
              {it.m.from === 'you' ? 'You' : it.m.from === 'reviewer' ? 'Reviewer' : 'Agent'}
              <span className="ag-msg-at">{new Date(it.m.at * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</span>
              {it.index >= waitingFrom + start && <span className="ag-msg-at">{a.steer ? '· interrupting…' : '· after this turn'}</span>}
              {it.m.from === 'agent' && <CopyButton text={it.m.text} />}
            </span>
            {it.m.from === 'you' ? <span className="ag-msg-text">{it.m.text}</span> : <Markdown className="ag-msg-text" text={it.m.text} />}
          </li>
        ),
      )}
      {showLive && (
        <li className="ag-msg ag-msg-agent ag-msg-live">
          <span className="ag-msg-who">Agent</span>
          <Markdown className="ag-msg-text" text={live} />
        </li>
      )}
      {working && !showLive && !liveWork && a.state !== 'asking' && a.state !== 'needs_approval' && (
        <li className="ag-msg-working muted">
          <span className="ag-dots" aria-hidden>
            <i />
            <i />
            <i />
          </span>
          {a.state === 'queued' ? 'Starting…' : a.last_step && !(last?.from === 'agent' && last.text.startsWith(a.last_step.replace(/…$/, ''))) ? a.last_step : 'Thinking…'}
        </li>
      )}
    </ul>
  )
}

/** Copy a reply's markdown. */
function CopyButton({ text }: { text: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      type="button"
      className="ag-copy"
      title="Copy this reply (markdown)"
      onClick={() =>
        void navigator.clipboard?.writeText(text).then(() => {
          setDone(true)
          window.setTimeout(() => setDone(false), 1200)
        })
      }
    >
      {done ? 'Copied' : 'Copy'}
    </button>
  )
}

/** "Worked for 21s": what it did between two messages, folded. */
function WorkItem({ a, item, live }: { a: Agent; item: Extract<TimelineItem, { kind: 'work' }>; live: boolean }) {
  const [open, setOpen] = useState<boolean | null>(null)
  const isOpen = open ?? item.open
  const secs = Math.max(0, item.end - item.start)
  const tools = item.steps.filter((s) => s.kind === 'tool')
  const failed = item.steps.filter((s) => s.kind === 'output' && s.error).length
  const thoughts = item.steps.filter((s) => s.kind === 'thinking').length
  const what = [tools.length ? plural(tools.length, 'step') : null, thoughts && !tools.length ? 'thought' : null, failed ? `${failed} failed` : null].filter(Boolean).join(' · ')
  return (
    <li className={`ag-work ${isOpen ? 'ag-work-open' : ''}`}>
      <button type="button" className="ag-work-head" aria-expanded={isOpen} onClick={() => setOpen(!isOpen)}>
        {live && (
          <span className="ag-dots" aria-hidden>
            <i />
            <i />
            <i />
          </span>
        )}
        {live ? 'Working' : 'Worked'}
        {secs > 0 ? ` for ${duration(secs)}` : ''}
        {what && <span className="muted"> · {what}</span>}
        <Icon name="chevron" size={11} className="ag-work-caret" />
      </button>
      {isOpen && (
        <div className="ag-work-body">
          <AgentSteps a={a} steps={item.steps} />
        </div>
      )}
    </li>
  )
}

/**
 * On a branch page: the conversation with the agent whose work this branch
 * is, so it is not lost once the work lands. A reply sends it back to work
 * on the branch (its next result is a new version of it).
 */
export function BranchConversation({ a, readOnly, heading = true }: { a: Agent; readOnly: boolean; heading?: boolean }) {
  const [all, setAll] = useState(false)
  const SHOWN = 6
  const hidden = all ? 0 : Math.max(0, a.messages.length - SHOWN)
  const busy = WORKING_STATES.includes(a.state)
  // Its steps too, folded between replies ("Worked for 21s · 5 steps"), so
  // what it did is one click away here as on its own page.
  const detail = useResource(`agent:${a.id}`, () => api.agent(a.id))
  return (
    <section aria-label="Conversation">
      {heading ? (
        <h2 className="rv-h2">
          Conversation{' '}
          <span className="muted">
            · <Link to={agentLink(a.id)}>{a.title}</Link>
          </span>
        </h2>
      ) : (
        <p className="br-conv-with">
          <Dot a={a} />
          <Link to={agentLink(a.id)}>{a.title}</Link>
          <span className={`ag-meta ag-text-${agentState(a).tone}`}>{agentState(a).label}</span>
        </p>
      )}
      {hidden > 0 && (
        <button type="button" className="btn btn-ghost ag-more" onClick={() => setAll(true)}>
          Show {plural(hidden, 'earlier message')}
        </button>
      )}
      <Conversation a={a} from={hidden} steps={detail.data?.steps} />
      {!readOnly && a.question?.kind !== 'approve' && (busy || canFollowUp(a) || a.state === 'ready' || a.state === 'stopped' || a.state === 'tests_failing' || a.state === 'failed' || a.question?.kind === 'ask') && (
        <ReplyBox a={a} placeholder={a.question?.kind === 'ask' ? 'Answer the agent…' : `Continue: what should it change on this branch?`} />
      )}
    </section>
  )
}

/** What a person can do about an agent right now, as buttons. */
function Actions({ a, compact = false }: { a: Agent; compact?: boolean }) {
  const { busy, act } = useAgentAction()
  const q = a.question
  if (q?.kind === 'approve')
    return (
      <div className="ag-acts">
        <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void act(() => api.agentApprove(a.id), 'Approved.')}>
          Approve
        </button>
        <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void act(() => api.agentDeny(a.id), 'Denied; the agent was told.')}>
          Deny
        </button>
      </div>
    )
  const done = a.state === 'ready' || a.state === 'tests_failing' || a.state === 'stopped' || a.state === 'failed'
  const changed = !!a.result?.commit
  if (a.mode === 'resolve') return <ResolveActions a={a} compact={compact} done={done} />
  return (
    <div className="ag-acts">
      {compact && done && (
        <Link className="btn btn-primary" to={agentLink(a.id)}>
          Review
        </Link>
      )}
      {done && changed && (
        <button
          type="button"
          className={`btn ${compact ? 'btn-ghost' : ''}`}
          disabled={busy}
          title={a.mode === 'revise' ? `Make this the new version of ${a.start.branch}; the branches above it are updated` : `Add ${a.branch} to the stack on top of ${a.start.branch}`}
          onClick={() => void act(() => api.agentLand(a.id), a.mode === 'revise' ? `Landed as the new version of ${a.start.branch}.` : `Landed ${a.branch} on ${a.start.branch}.`)}
        >
          Land on stack
        </button>
      )}
      {a.state === 'tests_failing' && (
        <button
          type="button"
          className="btn btn-ghost"
          disabled={busy}
          onClick={() =>
            void act(
              () => api.agentReply(a.id, `The checks failed (${a.tests?.command ?? 'check'}). Fix them. Last lines:\n${(a.tests?.tail ?? []).slice(-12).join('\n')}`),
              'Sent the failures back to the agent.',
            )
          }
        >
          Send failures back
        </button>
      )}
      {(a.state === 'running' || a.state === 'queued' || a.state === 'asking') && (
        <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void act(() => api.agentStop(a.id), 'Stopping; what it did so far is kept.')}>
          Stop
        </button>
      )}
      {a.state !== 'landed' && a.state !== 'landing' && a.state !== 'discarded' && (
        <button type="button" className="btn btn-ghost" disabled={busy} title="Throw away its worktree and branch" onClick={() => void act(() => api.agentDiscard(a.id), `Discarded ${a.title}.`)}>
          Discard
        </button>
      )}
    </div>
  )
}

/** A resolve agent: accept its resolution, take the clash over yourself, or throw it away. Redo is a reply. */
function ResolveActions({ a, compact, done }: { a: Agent; compact: boolean; done: boolean }) {
  const { busy, act } = useAgentAction()
  const navigate = useNavigate()
  const parent = (a.conflict?.parent ?? 'its parent').replace(/^origin\//, '')
  const left = a.markers_left ?? []
  const working = a.state === 'running' || a.state === 'queued' || a.state === 'asking'
  const myself = async () => {
    const ok = await act(async () => {
      if (a.state !== 'landed' && a.state !== 'discarded') await api.agentDiscard(a.id)
      await api.stackEdit(a.workspace, { op: 'restack', branch: a.start.branch }, 'keep')
    }, `Stopped at ${a.start.branch}: pick what each place should say.`)
    if (ok) navigate(`/review/b/${encodeURIComponent(a.workspace)}/${a.start.branch.split('/').map(encodeURIComponent).join('/')}`)
  }
  return (
    <div className="ag-acts">
      {compact && done && (
        <Link className="btn btn-primary" to={agentLink(a.id)}>
          Review
        </Link>
      )}
      {done && a.result?.commit && (
        <button
          type="button"
          className={`btn ${compact ? 'btn-ghost' : 'btn-primary'}`}
          disabled={busy || left.length > 0 || a.stale}
          title={
            left.length
              ? `Conflict markers are left in ${left.join(', ')}: reply to have the agent fix them, or resolve it yourself`
              : a.stale
                ? `${a.start.branch} changed since; resolve it yourself or discard and restack again`
                : `Put ${a.start.branch} on ${parent} with this resolution; the branches above it are updated`
          }
          onClick={() => void act(() => api.agentLand(a.id), `Accepted: ${a.start.branch} is on ${parent} now.`)}
        >
          Accept resolution
        </button>
      )}
      {working && (
        <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void act(() => api.agentStop(a.id), 'Stopping; what it did so far is kept.')}>
          Stop
        </button>
      )}
      {!compact && a.state !== 'landed' && (
        <button type="button" className="btn btn-ghost" disabled={busy} title={`Discard the agent and stop the restack at ${a.start.branch} in ${a.workspace_name}, to pick what each place should say`} onClick={() => void myself()}>
          Resolve myself
        </button>
      )}
      {a.state !== 'landed' && a.state !== 'landing' && a.state !== 'discarded' && (
        <button type="button" className="btn btn-ghost" disabled={busy} title={`Throw the resolution away; ${a.start.branch} stays where it was`} onClick={() => void act(() => api.agentDiscard(a.id), `Discarded; ${a.start.branch} stays where it was.`)}>
          Discard
        </button>
      )}
    </div>
  )
}

/** One card in "Needs you". */
function NeedCard({ a }: { a: Agent }) {
  const steer = useCanSteer()
  const st = agentState(a)
  const q = a.question
  return (
    <article className={`ag-card ag-card-${st.tone}`}>
      <Where a={a} />
      <Link className="ag-title" to={agentLink(a.id)}>
        {a.title}
      </Link>
      {q?.kind === 'ask' && <Markdown className="ag-q" text={q.text} />}
      {q?.kind === 'approve' && (
        <>
          <p className="muted">It wants to run:</p>
          <pre className="ag-cmd">{q.text}</pre>
        </>
      )}
      {a.state === 'failed' && a.error && <p className="ag-err">{a.error}</p>}
      {a.state === 'tests_failing' && a.tests && (
        <p className="ag-err">
          <span className="mono">{a.tests.command}</span> failed{a.tests.tail.length ? `: ${a.tests.tail[a.tests.tail.length - 1]}` : ''}
        </p>
      )}
      {(a.state === 'ready' || a.state === 'stopped') && a.last_step && <p className="muted ag-last">{a.last_step}</p>}
      {!steer ? null : q?.kind === 'ask' ? <ReplyBox a={a} placeholder="Answer the agent…" /> : <Actions a={a} compact />}
      <Meta a={a} />
    </article>
  )
}

/** Home: agents waiting on you, then the ones working. */
export function NeedsYou({ list }: { list: AgentList | undefined }) {
  if (!list) return null
  const needs = needsYou(list.agents)
  const busy = working(list.agents)
  if (list.agents.length === 0)
    return (
      <section className="ag-home">
        <h1 className="rv-title">Needs you</h1>
        <p className="muted">
          No agents yet. Open a branch (or <b>main</b>) in the sidebar and use <b>Start agent</b>: the agent works on top of it in its own copy, and shows up here when it needs you.
        </p>
      </section>
    )
  return (
    <section className="ag-home">
      <h1 className="rv-title">
        Needs you <span className="ag-count">{needs.length}</span>
      </h1>
      {!list.can_steer && <WatchOnly machine={list.machine} />}
      {needs.length === 0 ? <p className="muted">Nothing waits on you. The agents below keep working.</p> : <div className="ag-cards">{needs.map((a) => <NeedCard key={a.id} a={a} />)}</div>}
      {busy.length > 0 && (
        <>
          <h2 className="rv-h2">
            Working <span className="muted">· {list.working} of {list.limit} slots on {list.machine}</span>
          </h2>
          <div className="ag-lines">
            {busy.map((a) => (
              <Link key={a.id} to={agentLink(a.id)} className="ag-line">
                <Dot a={a} />
                <span className="ag-line-title">
                  <span className="muted">{a.workspace_name} › </span>
                  {a.title}
                </span>
                <span className="ag-meta">{a.state === 'queued' ? 'waiting for a slot' : `${a.started_at ? timeAgo(a.started_at) : ''}${a.cost_usd > 0 ? ` · ${money(a.cost_usd)}` : ''}`}</span>
                <span className="ag-line-step muted">{a.last_step ?? 'Starting…'}</span>
              </Link>
            ))}
          </div>
        </>
      )}
    </section>
  )
}

/** The runner and model as the model chip names them: "Opus", "Opus 5.5" for the tool's own default, plus why in the title. */
function modelChip(
  runner: AgentRunner,
  model: string,
  inherited: string | undefined,
  repo: string | undefined,
  tool: ToolModel | undefined,
  catalogs?: AgentModels['tools'],
): { label: string; title: string; id?: string } {
  const name = (id: string) => modelLabel(runner, id, catalogs)
  const who = RUNNER_WORDS[runner]
  // What keeps the tool from running as is (not installed, not signed in) goes on every title.
  const trouble = toolTrouble(runner, catalogs)
  const t = (words: string) => (trouble ? `${words}. ${trouble}` : words)
  if (model) return { label: name(model), title: t(`${who} with ${model}`), id: model }
  const def = inherited || repo
  if (def) return { label: name(def), title: t(`${who} with ${def}, the workspace's model`), id: def }
  if (tool) return { label: name(tool.model), title: t(`${who} with ${tool.model}, as picked in ${TOOL_MODEL_HOME[runner] ?? runner} (${tool.source})`), id: tool.model }
  const own = toolDefaultName(runner, catalogs)
  const cat = catalogs?.[runner]
  if (own) return { label: own, title: t(`${who} with its own default, ${own}`), id: cat?.models.find((m) => m.default)?.id ?? cat?.default_model }
  return { label: 'Default', title: t(`${who} with its own default model`) }
}

/** The composer's own model pick, remembered per workspace like the model menus of Cursor and Claude Code remember theirs. */
interface ComposerPick {
  runner: AgentRunner | ''
  model: string
  /** Named under "Other model…", not picked from the list. */
  custom: boolean
  effort: string
}

const NO_PICK: ComposerPick = { runner: '', model: '', custom: false, effort: '' }
const pickKey = (workspace: string) => `agentvc.composer.${workspace}`

/** The pick remembered for a workspace; none when there is none or storage is off limits (e.g. in a webview). */
function loadPick(workspace: string): ComposerPick {
  try {
    const raw = localStorage.getItem(pickKey(workspace))
    if (!raw) return NO_PICK
    const p = JSON.parse(raw) as Partial<Record<keyof ComposerPick, unknown>>
    const str = (v: unknown) => (typeof v === 'string' ? v : '')
    const runner = str(p.runner)
    return {
      runner: runner in RUNNER_WORDS ? (runner as AgentRunner) : '',
      model: str(p.model),
      custom: p.custom === true && str(p.model) !== '',
      effort: str(p.effort),
    }
  } catch {
    return NO_PICK
  }
}

/** Remember a pick; all defaults forgets it. */
function savePick(workspace: string, p: ComposerPick) {
  try {
    const keep = { ...p, custom: p.custom && p.model !== '' }
    if (!keep.runner && !keep.model && !keep.effort) localStorage.removeItem(pickKey(workspace))
    else localStorage.setItem(pickKey(workspace), JSON.stringify(keep))
  } catch {
    // No storage here: the pick lasts until the page closes.
  }
}

/**
 * Whether a remembered pick still holds once the tools answered: `drop` when
 * its runner is not installed or its model left the runner's list (names
 * typed under "Other model…" always hold); `wait` until it can tell.
 */
function checkPick(p: ComposerPick, runner: AgentRunner | undefined, catalogs: AgentModels['tools'] | undefined, answered: boolean): 'keep' | 'drop' | 'wait' {
  if (!p.runner && !p.model) return 'keep'
  if (!answered || !runner) return 'wait'
  const status = toolStatus(runner, catalogs)
  if (status === 'not_installed') return 'drop'
  if (status === 'asking') return 'wait'
  if (status !== 'ok' || !p.model || p.custom) return 'keep'
  return findModel(runner, p.model, catalogs) ? 'keep' : 'drop'
}

/** Effort levels as the composer's effort row names them, where the menu's words are long. */
const EFFORT_SHORT: Record<string, string> = { minimal: 'Min', medium: 'Med', xhigh: 'XHigh' }

/** "5 min ago" for a time in seconds since the epoch. */
function agoSecs(t: number): string {
  const s = Math.max(0, Date.now() / 1000 - t)
  if (s < 90) return 'just now'
  if (s < 90 * 60) return `${Math.round(s / 60)} min ago`
  return `${Math.round(s / 3600)} h ago`
}

/** The prompt box on a branch page: start an agent on top of it, composer style. */
export function StartAgent({
  workspace,
  branch,
  label,
  canRevise,
  settings,
  settingsLink,
}: {
  workspace: string
  branch: string
  label: string
  canRevise: boolean
  settings?: AgentSettings
  settingsLink?: string
}) {
  const steer = useCanSteer()
  const [prompt, setPrompt] = useState('')
  // '' follows the prompt: asking to squash or reword the branch revises it.
  const [modePick, setMode] = useState<'' | 'new' | 'revise'>('')
  const mode: 'new' | 'revise' = modePick || (canRevise ? guessMode(prompt) : 'new')
  // Runner, model and effort as picked here, remembered per workspace.
  const [pick, setPickNow] = useState(() => loadPick(workspace))
  const [pickFor, setPickFor] = useState(workspace)
  // A remembered pick is checked once against the tools' lists.
  const [restored, setRestored] = useState(true)
  if (pickFor !== workspace) {
    setPickFor(workspace)
    setPickNow(loadPick(workspace))
    setRestored(true)
  }
  const setPick = (patch: Partial<ComposerPick>) => {
    const next = { ...pick, ...patch }
    setPickNow(next)
    setRestored(false)
    savePick(workspace, next)
  }
  const { runner: runnerPick, model, custom: otherModel, effort } = pick
  const [permissions, setPermissions] = useState<AgentPermissions | ''>('')
  const [check, setCheck] = useState('')
  const [checkOpen, setCheckOpen] = useState(false)
  // Unset follows the workspace (auto-land is on unless it turns it off).
  const [autoLandPick, setAutoLand] = useState<boolean | undefined>(undefined)
  const autoLand = autoLandPick ?? settings?.auto_land ?? true
  const data = useResource(`agent-settings:${workspace}`, () => api.agentSettings(workspace))
  const toast = useToast()
  const { refresh } = useLive()
  const [busy, setBusy] = useState(false)
  const wsRunner: AgentRunner = settings?.runner ?? data.data?.defaults.runner ?? 'claude'
  const runner: AgentRunner = runnerPick || wsRunner
  const tools = data.data?.tool_models
  const { catalogs, loaded, failed, refresh: refreshModels, refreshing, fetchedAt } = useToolCatalogs()
  if (restored) {
    const wsKnown = settings?.runner ?? (data.data ? wsRunner : undefined)
    const verdict = checkPick(pick, pick.runner || wsKnown, catalogs, loaded || failed)
    if (verdict !== 'wait') {
      setRestored(false)
      if (verdict === 'drop') {
        setPickNow(NO_PICK)
        savePick(workspace, NO_PICK)
      }
    }
  }
  const wsPermissions = settings?.permissions ?? data.data?.defaults.permissions ?? DEFAULT_PERMISSIONS
  const start = async (e: FormEvent | KeyboardEvent) => {
    e.preventDefault()
    if (!prompt.trim() || busy) return
    setBusy(true)
    try {
      const r = await api.startAgent({
        workspace,
        from: branch,
        prompt: prompt.trim(),
        mode: canRevise ? modePick || undefined : 'new',
        runner: runnerPick || undefined,
        model: model.trim() || undefined,
        effort: effort && efforts.some((e) => e.id === effort) ? effort : undefined,
        permissions: runner === 'claude' && permissions ? permissions : undefined,
        check: check.trim() || undefined,
        auto_land: autoLandPick,
      })
      toast.ok(<>Started <Link to={agentLink(r.agent.id)}>{r.agent.title}</Link>.</>, { undo: false })
      setPrompt('')
    } catch (err) {
      toast.error(err)
    } finally {
      setBusy(false)
      refresh()
    }
  }
  if (!steer)
    return (
      <section className="ag-start">
        <h2 className="rv-h2">Start agent from {label}</h2>
        <WatchOnly />
      </section>
    )

  // One model menu for every runner, grouped like Cursor's: picking a model
  // of another runner switches the runner too.
  const runners: AgentRunner[] = ['claude', 'codex', 'cursor', ...(wsRunner === 'command' ? (['command'] as const) : [])]
  const pickModel = (r: AgentRunner, m: string, other = false) => {
    // Levels differ between runners and models: keep a pick only where it exists.
    const keepEffort = modelEfforts(r, findModel(r, m, catalogs)).some((e) => e.id === effort)
    setPick({ runner: r === wsRunner ? '' : r, model: m, custom: other, effort: keepEffort ? effort : '' })
  }
  const setEffort = (e: string) => setPick({ effort: e })
  const chip = modelChip(runner, model, runner === wsRunner ? settings?.model : undefined, runner === wsRunner ? data.data?.defaults.model : undefined, tools?.[runner], catalogs)
  // Effort first, like Cursor's model menu: for the model in use only, as one row.
  const efforts = modelEfforts(runner, findModel(runner, chip.id ?? '', catalogs))
  const wsEffort = runner === wsRunner ? (settings?.effort ?? data.data?.defaults.effort) : undefined
  const toolEffort = data.data?.tool_efforts?.[runner]
  const defaultEffort = wsEffort ?? toolEffort?.effort
  const effortFlag = (id: string) => (runner === 'claude' ? `claude --effort ${id}` : `model_reasoning_effort = ${id}`)
  const effortEntries: MenuEntry[] = efforts.length
    ? [
        {
          kind: 'segments',
          key: 'effort',
          label: 'Effort',
          options: [
            {
              key: 'effort:',
              label: 'Default',
              title:
                (defaultEffort ? `${effortLabel(runner, defaultEffort)}: ` : '') +
                (wsEffort ? "the workspace's effort" : toolEffort ? `from ${toolEffort.source}` : `${RUNNER_WORDS[runner]} decides`),
              checked: effort === '',
              onSelect: () => setEffort(''),
            },
            ...efforts.map((e) => ({
              key: `effort:${e.id}`,
              label: EFFORT_SHORT[e.id] ?? e.label,
              title: `${e.label}${e.detail ? ` · ${e.detail}` : ''} (${effortFlag(e.id)})`,
              checked: effort === e.id,
              onSelect: () => setEffort(e.id),
            })),
          ],
        },
        { kind: 'sep' },
      ]
    : []
  // Before the daemon first answers, every tool reads as being asked.
  const answered = loaded || failed
  const modelEntries: MenuEntry[] = [...effortEntries, ...runners.flatMap((r, i): MenuEntry[] => {
    const here = runner === r
    const head: MenuEntry[] = [...(i ? [{ kind: 'sep' } as const] : []), { kind: 'header', text: RUNNER_WORDS[r] }]
    const status = answered ? toolStatus(r, catalogs) : 'asking'
    const cat = catalogs?.[r]
    if (status === 'not_installed')
      return [...head, { key: `${r}:missing`, label: 'Not installed', disabled: true, title: notInstalledHelp(r, catalogs) }]
    const inherited = r === wsRunner ? settings?.model : undefined
    const def = modelChip(r, '', inherited, r === wsRunner ? data.data?.defaults.model : undefined, tools?.[r], catalogs)
    const known = answered ? runnerModels(r, catalogs) : []
    const custom = here && otherModel && model !== ''
    const checkedDefault = here && model === '' && !otherModel
    return [
      ...head,
      ...(r === 'claude' && cat?.signed_in === false
        ? [{ key: 'claude:signin', label: 'Not signed in', detail: 'run claude, then /login', tone: 'warn', disabled: true, title: SIGN_IN_HELP } as const]
        : []),
      {
        key: `${r}:`,
        label: 'Default',
        detail: def.label === 'Default' ? (r === 'cursor' ? "Cursor CLI's choice" : r === 'command' ? 'your command' : undefined) : def.label,
        title: def.title,
        checked: checkedDefault,
        anchor: checkedDefault,
        onSelect: () => pickModel(r, ''),
      },
      ...known.map((k) => ({
        key: `${r}:${k.id}`,
        label: k.label,
        // The tool's first words only ("Opus 5.5"); the rest on hover.
        detail: k.detail?.split(' · ')[0],
        title: [k.id + (k.resolved && k.resolved !== k.id ? ` (now ${k.resolved})` : '') + (k.default ? ` (${RUNNER_WORDS[r]}'s default)` : ''), k.detail].filter(Boolean).join(': '),
        checked: here && !otherModel && model === k.id,
        anchor: here && !otherModel && model === k.id,
        onSelect: () => pickModel(r, k.id),
      })),
      ...(status === 'asking' && !known.length ? [{ key: `${r}:asking`, label: `Asking ${RUNNER_WORDS[r]}…`, disabled: true, title: `Waiting for ${RUNNER_WORDS[r]} to say which models it offers` }] : []),
      ...(status === 'failed'
        ? [
            {
              key: `${r}:retry`,
              label: "Didn't answer",
              detail: refreshing ? 'asking…' : 'Retry',
              tone: 'warn' as const,
              keepOpen: true,
              title: `${RUNNER_WORDS[r]} didn't say which models it offers${cat?.error ? `: ${cat.error}` : ''}. Click to ask again.`,
              onSelect: refreshing ? undefined : refreshModels,
            },
          ]
        : []),
      ...(r === 'command'
        ? []
        : [
            {
              key: `${r}:other`,
              label: custom ? model : 'Other model…',
              detail: custom ? 'by name' : undefined,
              checked: here && otherModel,
              anchor: here && otherModel,
              onSelect: () => pickModel(r, custom ? model : '', true),
            },
          ]),
    ]
  }), { kind: 'sep' }, {
    key: 'refresh-models',
    label: refreshing ? 'Asking the tools…' : 'Refresh model list',
    detail: refreshing ? undefined : fetchedAt ? agoSecs(fetchedAt) : undefined,
    title: 'Ask the installed claude, codex and cursor-agent which models they offer (agentvc agent models --refresh)',
    keepOpen: true,
    onSelect: refreshing ? undefined : refreshModels,
  }]
  const shownEffort = effort || (efforts.length ? defaultEffort : undefined)
  const modelLabelText =
    (runner === 'claude' ? chip.label : chip.label === 'Default' ? RUNNER_WORDS[runner] : `${chip.label} · ${RUNNER_WORDS[runner]}`) +
    (shownEffort ? ` · ${effortLabel(runner, shownEffort)}` : '')

  const permEntries: MenuEntry[] = [
    {
      key: 'perm:',
      label: `Workspace's: ${PERMISSION_CHIP[wsPermissions]}`,
      checked: permissions === '',
      onSelect: () => setPermissions(''),
    },
    { kind: 'sep' },
    ...(Object.keys(PERMISSION_WORDS) as AgentPermissions[]).map((p) => ({
      key: `perm:${p}`,
      label: PERMISSION_CHIP[p],
      detail: p === 'auto' ? 'asks only when risky' : p === 'bypass' ? 'no checks' : undefined,
      title: PERMISSION_HELP[p],
      checked: permissions === p,
      onSelect: () => setPermissions(p),
    })),
  ]
  const permNow = permissions || wsPermissions

  const resultEntries: MenuEntry[] = [
    ...(canRevise
      ? ([
          { kind: 'header', text: 'Result' },
          {
            key: 'auto',
            label: 'Follow the prompt',
            detail: modePick ? undefined : mode === 'revise' ? `revise ${label}` : 'new branch',
            title: 'Asking to squash, reword or fix this branch revises it; anything else lands as a new branch on top',
            checked: modePick === '',
            onSelect: () => setMode(''),
          },
          { key: 'new', label: 'New branch on top', checked: modePick === 'new', onSelect: () => setMode('new') },
          { key: 'revise', label: `Revise ${label}`, detail: 'new version', checked: modePick === 'revise', onSelect: () => setMode('revise') },
          { kind: 'sep' },
        ] as MenuEntry[])
      : []),
    {
      key: 'land',
      toggle: true,
      label: 'Land when checks pass',
      title: 'When it finishes with its checks passing, its work goes onto the stack by itself: no Land click',
      checked: autoLand,
      onSelect: () => setAutoLand(!autoLand),
    },
    {
      key: 'check',
      toggle: true,
      label: 'Check command…',
      detail: check || settings?.check || 'none',
      checked: checkOpen || !!check,
      onSelect: () => setCheckOpen(true),
    },
  ]
  const resultLabel = (mode === 'new' ? 'New branch' : `Revise ${label}`) + (autoLand ? '' : ' · wait for Land')
  const agentRule = canRevise ? ' Asked to squash, fold or reword, it does that to the stack itself.' : ''

  const where =
    mode === 'new'
      ? autoLand
        ? `Works in its own copy, then lands as a new branch on top of ${label} when its checks pass.`
        : `Works in its own copy. After you review it, it lands as a new branch on top of ${label}.`
      : autoLand
        ? `Works in its own copy, then becomes the new version of ${label} when its checks pass.`
        : `Works in its own copy. After you review it, it becomes the new version of ${label}.`
  const whereText = where + agentRule

  return (
    <form className="ag-start ag-composer-wrap" onSubmit={(e) => void start(e)} aria-label={`Start agent from ${label}`}>
      <h2 className="rv-h2">Start agent from {label}</h2>
      <div className="ag-composer">
        <textarea
          id={`prompt-${workspace}-${branch}`}
          aria-label="What should the agent do?"
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
          placeholder={`Ask an agent to work on ${label}…`}
          rows={2}
          onKeyDown={(e) => {
            // Like Cursor, Claude Code and Codex: Enter starts, Shift+Enter is
            // a new line; Cmd/Ctrl+Enter starts too. Not while an IME composes.
            if (e.key !== 'Enter' || e.nativeEvent.isComposing || e.altKey) return
            if (e.shiftKey && !(e.metaKey || e.ctrlKey)) return
            void start(e as unknown as KeyboardEvent)
          }}
        />
        {otherModel && runner !== 'command' && (
          <div className="ag-composer-extra">
            <label>
              Model name
              <input
                value={model}
                autoFocus={otherModel && model === ''}
                onChange={(e) => setPick({ model: e.target.value })}
                placeholder={runner === 'claude' ? 'as claude --model takes it' : runner === 'codex' ? 'as codex --model takes it' : 'as cursor-agent --model takes it'}
              />
            </label>
          </div>
        )}
        {(checkOpen || check) && (
          <div className="ag-composer-extra">
            <label>
              Check command
              <input id="agent-check" value={check} autoFocus={checkOpen && !check} onChange={(e) => setCheck(e.target.value)} placeholder={settings?.check ? `${settings.check} (workspace's)` : 'none, e.g. cargo test'} />
            </label>
          </div>
        )}
        <div className="ag-composer-bar">
          <ChipMenu icon="sparkle" ariaLabel="Model" label={modelLabelText} title={chip.title} entries={modelEntries} />
          {runner === 'claude' && (
            <ChipMenu icon="shield" ariaLabel="Permissions" label={PERMISSION_CHIP[permNow]} title={PERMISSION_HELP[permNow]} entries={permEntries} />
          )}
          <ChipMenu icon="branch" ariaLabel="Result" label={resultLabel} title={whereText} entries={resultEntries} />
          <span className="ag-spacer" />
          <button type="submit" className="ag-send" disabled={busy || !prompt.trim()} aria-label="Start agent" title="Start agent (Enter)">
            <Icon name="send" size={15} />
          </button>
        </div>
      </div>
      <div className="ag-composer-foot muted">
        <span>{whereText}</span>
        <span className="ag-spacer" />
        <span className="ag-keys">
          <kbd>↵</kbd> start · <kbd>⇧↵</kbd> new line
        </span>
        <Link className="ag-settings-link" to={settingsLink ?? `#agent-settings`} title={`Defaults for agents in this workspace: ${settingsLine(settings)}`}>
          <Icon name="sliders" size={13} /> Agent settings
        </Link>
      </div>
    </form>
  )
}

/** "Default (…)" for the model, naming what runs: the repo's default, else the tool's own choice. */
function defaultModel(runner: AgentRunner, repo: string | undefined, tool: ToolModel | undefined, catalogs?: AgentModels['tools'], prefix = 'Default'): { label: string; title?: string } {
  const name = (id: string) => modelLabel(runner, id, catalogs)
  if (repo) return { label: `${prefix} (${name(repo)}, repo setting)`, title: repo }
  const home = TOOL_MODEL_HOME[runner]
  if (tool && home)
    return {
      label: `${prefix} (${name(tool.model)}, as in ${home})`,
      title: `${tool.model}, from ${tool.source}`,
    }
  const own = toolDefaultName(runner, catalogs)
  if (own) return { label: `${prefix} (${own}, ${RUNNER_WORDS[runner]}'s default)` }
  if (home) return { label: `${prefix} (${home}'s own choice)` }
  return { label: `${prefix} (the tool's own choice)` }
}

const OTHER = '\u0000other'
const ASKING = '\u0000asking'

/** A few words under the model field when the runner's tool can't run as is; the whole story on hover. */
function ToolHint({ runner, catalogs }: { runner: AgentRunner; catalogs?: AgentModels['tools'] }) {
  const trouble = toolTrouble(runner, catalogs)
  if (!trouble) return null
  const c = catalogs?.[runner]
  const words = c?.status === 'not_installed' ? `${RUNNER_WORDS[runner]} is not installed here` : runner === 'claude' && c?.signed_in === false ? 'Claude Code is not signed in' : `${RUNNER_WORDS[runner]} didn't list its models`
  return (
    <span className="model-hint" title={trouble}>
      <Icon name="warn" size={13} /> {words}
    </span>
  )
}

/**
 * The model: a dropdown of what the runner's tool offers with the tool's own
 * choice as the default, plus "Other model name…"; for a custom command, or a
 * tool that lists nothing, a name.
 */
function ModelPicker({
  id,
  runner,
  value,
  onChange,
  fallback,
  disabled,
  catalogs,
}: {
  id: string
  runner: AgentRunner
  value: string
  onChange: (v: string) => void
  fallback: { label: string; title?: string }
  disabled?: boolean
  catalogs?: AgentModels['tools']
}) {
  const choices = runnerModels(runner, catalogs)
  const known = choices.some((m) => m.id === value)
  const asking = toolStatus(runner, catalogs) === 'asking' && !choices.length
  const [other, setOther] = useState(value !== '' && !known && !asking)
  if (runner === 'command' || (!choices.length && !asking))
    return (
      <span className="model-pick">
        <input id={id} value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)} placeholder={fallback.label} title={fallback.title} />
        <ToolHint runner={runner} catalogs={catalogs} />
      </span>
    )
  return (
    <span className="model-pick">
      <span className="native-select">
        <select
          id={id}
          value={other ? OTHER : value !== '' && !known ? OTHER : value}
          disabled={disabled}
          title={value ? undefined : fallback.title}
          onChange={(e) => {
            const v = e.target.value
            setOther(v === OTHER)
            onChange(v === OTHER ? (known ? '' : value) : v)
          }}
        >
          <option value="">{fallback.label}</option>
          {choices.map((m) => (
            <option key={m.id} value={m.id}>
              {m.detail ? `${m.label} · ${m.detail}` : m.label}
            </option>
          ))}
          {asking && (
            <option value={ASKING} disabled>
              Asking {RUNNER_WORDS[runner]} for its models…
            </option>
          )}
          <option value={OTHER}>Other model name…</option>
        </select>
      </span>
      {(other || (value !== '' && !known)) && (
        <input
          aria-label="Model name"
          value={value}
          disabled={disabled}
          autoFocus={other}
          onChange={(e) => onChange(e.target.value)}
          placeholder={`full model name, as ${runner === 'claude' ? 'claude' : runner === 'codex' ? 'codex' : 'cursor-agent'} --model takes it`}
        />
      )}
      <ToolHint runner={runner} catalogs={catalogs} />
    </span>
  )
}

/** One setting, laid out like the editor's Settings: name, one line, control. */
function Setting({ id, name, help, children }: { id: string; name: string; help: ReactNode; children: ReactNode }) {
  return (
    <div className="set-row">
      <label className="set-name" htmlFor={id}>
        {name}
      </label>
      <div className="set-help">{help}</div>
      <div className="set-control">{children}</div>
    </div>
  )
}

function Select({
  id,
  value,
  disabled,
  onChange,
  children,
}: {
  id: string
  value: string
  disabled?: boolean
  onChange: (v: string) => void
  children: ReactNode
}) {
  return (
    <span className="native-select">
      <select id={id} value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
        {children}
      </select>
    </span>
  )
}

/** What the model setting means for a runner. */
function modelHelp(runner: AgentRunner, tool: ToolModel | undefined): ReactNode {
  if (runner === 'claude')
    return (
      <>
        Default runs the model you picked in Claude Code (<code>/model</code>, or the model menu of the Claude Code extension in VS Code and Cursor)
        {tool ? `, now ${tool.model} from ${tool.source}` : ''}.
      </>
    )
  if (runner === 'codex')
    return (
      <>
        Default runs the model in your Codex <code>config.toml</code>
        {tool ? `, now ${tool.model}` : ''}.
      </>
    )
  if (runner === 'cursor')
    return "Default is the Cursor agent CLI's own choice. Cursor's chat model menu can't be read by other tools, so name a model here to pin one."
  return 'Passed to your command as $AGENTVC_AGENT_MODEL.'
}

/** A workspace's agent settings: what agents started there inherit. */
export function AgentSettingsForm({ workspace }: { workspace: string }) {
  const steer = useCanSteer()
  const toast = useToast()
  const { refresh } = useLive()
  const data = useResource(`agent-settings:${workspace}`, () => api.agentSettings(workspace))
  const [draft, setDraft] = useState<AgentSettings | null>(null)
  // Folded by default: the composer's chips cover a single agent; this is
  // for the workspace's defaults. "Agent settings" links open it.
  const { hash, key } = useLocation()
  const asked = hash === '#agent-settings'
  const [open, setOpen] = useState(asked)
  const { catalogs } = useToolCatalogs()
  const [seen, setSeen] = useState(key)
  if (seen !== key) {
    setSeen(key)
    if (asked) setOpen(true)
  }
  const box = useRef<HTMLDetailsElement>(null)
  useEffect(() => {
    if (asked) box.current?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [asked, key])
  const [busy, setBusy] = useState(false)
  if (data.error) return <ErrorNote error={data.error} />
  if (!data.data) return <Skeleton rows={2} />
  const { settings, defaults, machine_limit, tool_models, tool_efforts } = data.data
  const s = draft ?? settings
  const set = (patch: Partial<AgentSettings>) => setDraft({ ...s, ...patch })
  const runner = s.runner ?? defaults.runner ?? 'claude'
  const tool = tool_models?.[runner]
  const dirty = draft !== null && JSON.stringify(draft) !== JSON.stringify(settings)
  const save = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    try {
      await api.setAgentSettings(workspace, s)
      toast.ok('Saved. New agents in this workspace use these settings.', {
        undo: false,
      })
      setDraft(null)
    } catch (err) {
      toast.error(err)
    } finally {
      setBusy(false)
      refresh()
    }
  }
  const txt = (k: 'check' | 'command' | 'setup') => ({
    value: s[k] ?? '',
    onChange: (e: { target: { value: string } }) => set({ [k]: e.target.value || undefined }),
    disabled: !steer,
  })
  const id = (k: string) => `agent-${k}-${workspace}`
  return (
    <details
      className="ag-settings-box"
      id="agent-settings"
      ref={box}
      open={open}
      onToggle={(e) => setOpen((e.currentTarget as HTMLDetailsElement).open)}
    >
      <summary>
        <Icon name="chevron" size={13} className="ag-settings-caret" />
        <span className="ag-settings-title">Agent settings</span>
        <span className="muted ag-settings-line">{settingsLine({ ...settings, runner })}</span>
      </summary>
    <form className="ag-settings" onSubmit={(e) => void save(e)}>
      <p className="muted ag-hint">
        Every agent started in this workspace uses these, unless you change them when you start it. Agents reuse your own Claude Code settings and MCP servers.
      </p>
      <div className="set-list">
        <Setting id={id('runner')} name="Runner" help="The coding agent that does the work.">
          <Select id={id('runner')} value={s.runner ?? ''} disabled={!steer} onChange={(v) => set({ runner: (v || undefined) as AgentRunner | undefined })}>
            <option value="">Default ({RUNNER_WORDS[defaults.runner ?? 'claude']})</option>
            {(Object.keys(RUNNER_WORDS) as AgentRunner[]).map((r) => (
              <option key={r} value={r}>
                {RUNNER_WORDS[r]}
              </option>
            ))}
          </Select>
        </Setting>
        {runner === 'command' && (
          <Setting
            id={id('command')}
            name="Command"
            help={
              <>
                Runs in the agent's copy with the prompt in <code>$AGENTVC_AGENT_PROMPT</code>.
              </>
            }
          >
            <input id={id('command')} {...txt('command')} placeholder={defaults.command ?? 'e.g. my-agent --yes'} />
          </Setting>
        )}
        <Setting id={id('model')} name="Model" help={modelHelp(runner, tool)}>
          <ModelPicker
            key={`${runner}:${settings.model ?? ''}`}
            id={id('model')}
            runner={runner}
            value={s.model ?? ''}
            disabled={!steer}
            onChange={(v) => set({ model: v || undefined })}
            fallback={defaultModel(runner, defaults.model, tool, catalogs)}
            catalogs={catalogs}
          />
        </Setting>
        {RUNNER_EFFORTS[runner] && (
          <Setting
            id={id('effort')}
            name="Effort"
            help={
              runner === 'claude' ? (
                <>
                  How hard the model thinks (<code>claude --effort</code>). Default is your Claude Code setting
                  {tool_efforts?.claude ? `, now ${tool_efforts.claude.effort} from ${tool_efforts.claude.source}` : ''}.
                </>
              ) : (
                <>
                  Codex's <code>model_reasoning_effort</code>. Default is your <code>config.toml</code>
                  {tool_efforts?.codex ? `, now ${tool_efforts.codex.effort}` : ''}.
                </>
              )
            }
          >
            <Select id={id('effort')} value={s.effort ?? ''} disabled={!steer} onChange={(v) => set({ effort: v || undefined })}>
              <option value="">Default ({defaults.effort ?? tool_efforts?.[runner]?.effort ?? `${RUNNER_WORDS[runner]}'s own`})</option>
              {RUNNER_EFFORTS[runner]!.map((e) => (
                <option key={e.id} value={e.id}>
                  {e.label}
                </option>
              ))}
            </Select>
          </Setting>
        )}
        <Setting id={id('check')} name="Check command" help="Runs when an agent stops; a failure shows on the agent's page.">
          <input id={id('check')} {...txt('check')} placeholder={defaults.check ?? 'none, e.g. cargo test'} />
        </Setting>
        {runner === 'claude' && (
          <Setting
            id={id('permissions')}
            name="Permissions"
            help={
              <>
                What agents may do without asking you. <Link to={PERMISSIONS_LINK}>See what each level allows</Link>
              </>
            }
          >
            <Select
              id={id('permissions')}
              value={s.permissions ?? ''}
              disabled={!steer}
              onChange={(v) =>
                set({
                  permissions: (v || undefined) as AgentPermissions | undefined,
                })
              }
            >
              <option value="">Default ({PERMISSION_WORDS[defaults.permissions ?? DEFAULT_PERMISSIONS]})</option>
              {(Object.keys(PERMISSION_WORDS) as AgentPermissions[]).map((p) => (
                <option key={p} value={p}>
                  {PERMISSION_WORDS[p]}
                </option>
              ))}
            </Select>
          </Setting>
        )}
        {runner === 'claude' && (
          <Setting id={id('sandbox')} name="Sandbox commands" help="Commands the agent runs can write only inside its own copy.">
            <Select
              id={id('sandbox')}
              value={s.sandbox === undefined ? '' : s.sandbox ? 'on' : 'off'}
              disabled={!steer}
              onChange={(v) => set({ sandbox: v === '' ? undefined : v === 'on' })}
            >
              <option value="">Default ({defaults.sandbox ? 'on' : 'off'})</option>
              <option value="on">On</option>
              <option value="off">Off</option>
            </Select>
          </Setting>
        )}
        <Setting
          id={id('review')}
          name="Second opinion"
          help="Another agent reviews finished work before it lands. What it finds goes back to the first agent, at most twice; then you decide. It can only read files. It costs a review each time an agent finishes."
        >
          <Select id={id('review')} value={s.review ?? ''} disabled={!steer} onChange={(v) => set({ review: (v || undefined) as AgentReview | undefined })}>
            <option value="">Default ({defaults.review === 'agent' ? 'on' : 'off'})</option>
            <option value="agent">On</option>
            <option value="off">Off</option>
          </Select>
        </Setting>
        <Setting id={id('reviewer')} name="Reviewer" help="The program that reviews: here, and when you press “Ask for a review” on a branch. A different one than the runner catches different mistakes.">
          <Select id={id('reviewer')} value={s.reviewer ?? ''} disabled={!steer} onChange={(v) => set({ reviewer: (v || undefined) as AgentRunner | undefined, review_model: undefined })}>
            <option value="">Default ({RUNNER_WORDS[defaults.reviewer ?? runner]})</option>
            {(Object.keys(RUNNER_WORDS) as AgentRunner[]).map((r) => (
              <option key={r} value={r}>
                {RUNNER_WORDS[r]}
              </option>
            ))}
          </Select>
        </Setting>
        <Setting id={id('auto_land')} name="Land automatically" help="When an agent finishes with its checks passing, its work goes onto the stack by itself (as chosen at start: new branch on top or new version), ready to review. Off: wait for Land.">
          <Select
            id={id('auto_land')}
            value={s.auto_land === undefined ? '' : s.auto_land ? 'on' : 'off'}
            disabled={!steer}
            onChange={(v) => set({ auto_land: v === '' ? undefined : v === 'on' })}
          >
            <option value="">Default ({defaults.auto_land === false ? 'off' : 'on'})</option>
            <option value="on">On</option>
            <option value="off">Off</option>
          </Select>
        </Setting>
        <Setting id={id('max')} name="At once" help={`Agents working at the same time in this workspace. This machine runs at most ${machine_limit}.`}>
          <input
            id={id('max')}
            className="set-num"
            type="number"
            min={1}
            value={s.max ?? ''}
            disabled={!steer}
            onChange={(e) =>
              set({
                max: e.target.value ? Math.max(1, Number(e.target.value)) : undefined,
              })
            }
            placeholder="no limit"
          />
        </Setting>
        <Setting
          id={id('conflicts')}
          name="Conflicts"
          help="When a sync, move or landing makes a branch clash with its parent. An agent resolves it in its own copy and you accept the result, or the restack stops here for you."
        >
          <Select id={id('conflicts')} value={s.conflicts ?? ''} disabled={!steer} onChange={(v) => set({ conflicts: (v || undefined) as AgentConflicts | undefined })}>
            <option value="">Default ({CONFLICT_WORDS[defaults.conflicts ?? 'agent']})</option>
            {(Object.keys(CONFLICT_WORDS) as AgentConflicts[]).map((c) => (
              <option key={c} value={c}>
                {CONFLICT_WORDS[c]}
              </option>
            ))}
          </Select>
        </Setting>
        <Setting
          id={id('fix_checks')}
          name="Failing checks"
          help="When a submitted branch's PR checks fail. An agent fixes them in its own copy, and its fix goes on the branch and is pushed to the PR by itself once its checks pass: one agent per push, at most three per PR, none when the checks fail on main too. Or they wait for you."
        >
          <Select id={id('fix_checks')} value={s.fix_checks ?? ''} disabled={!steer} onChange={(v) => set({ fix_checks: (v || undefined) as AgentFixChecks | undefined })}>
            <option value="">Default ({FIX_CHECKS_WORDS[defaults.fix_checks ?? 'agent']})</option>
            {(Object.keys(FIX_CHECKS_WORDS) as AgentFixChecks[]).map((c) => (
              <option key={c} value={c}>
                {FIX_CHECKS_WORDS[c]}
              </option>
            ))}
          </Select>
        </Setting>
        <Setting
          id={id('setup')}
          name="Setup command"
          help={
            <>
              Runs once in each new agent copy, before the agent starts. If it fails, the agent stops and shows why. Each agent has ten ports of its own, from <code>$AGENTVC_PORT</code>.
            </>
          }
        >
          <input id={id('setup')} {...txt('setup')} placeholder={defaults.setup ?? 'none, e.g. npm ci'} />
        </Setting>
        <Setting id={id('env_files')} name="Local files" help="Files git ignores that a new agent's copy gets from this workspace, separated by commas. Write none to copy nothing.">
          <ListInput id={id('env_files')} value={s.env_files} disabled={!steer} onChange={(v) => set({ env_files: v })} placeholder={defaults.env_files?.join(', ') ?? '.env, .env.*, .envrc, .dev.vars, local.properties'} />
        </Setting>
        <Setting
          id={id('seed')}
          name="Warm builds"
          help="A new agent's copy starts with this workspace's build and dependency folders (target, node_modules, ...), so its first build and install are incremental. Copy-on-write clones cost no disk and take moments on APFS (Mac), btrfs and XFS. Hard links are free everywhere, but a tool that rewrites a file in place changes this workspace's copy too."
        >
          <Select id={id('seed')} value={s.seed ?? ''} disabled={!steer} onChange={(v) => set({ seed: (v || undefined) as AgentSeed | undefined })}>
            <option value="">Default ({SEED_WORDS[defaults.seed ?? 'auto']})</option>
            {(Object.keys(SEED_WORDS) as AgentSeed[]).map((c) => (
              <option key={c} value={c}>
                {SEED_WORDS[c]}
              </option>
            ))}
          </Select>
        </Setting>
        {(s.seed ?? defaults.seed) !== 'off' && (
          <Setting id={id('seed_paths')} name="Build folders" help="Folders to seed, relative to the workspace, separated by commas. * matches one folder level (packages/*/node_modules). Only folders git ignores or doesn't track are seeded.">
            <ListInput id={id('seed_paths')} value={s.seed_paths} disabled={!steer} onChange={(v) => set({ seed_paths: v })} placeholder={defaults.seed_paths?.join(', ') ?? DEFAULT_SEED_PATHS} />
          </Setting>
        )}
        <Setting
          id={id('build_lock')}
          name="One build at a time"
          help={
            <>
              Agents of this space on this machine take turns: their check commands and build tools wait while another one builds. For build systems that can't run twice at once or need the whole machine. People and scripts can join in with <code>agentvc build-lock -- make</code>.
            </>
          }
        >
          <Select
            id={id('build_lock')}
            value={s.build_lock === undefined ? '' : s.build_lock ? 'on' : 'off'}
            disabled={!steer}
            onChange={(v) => set({ build_lock: v === '' ? undefined : v === 'on' })}
          >
            <option value="">Default ({defaults.build_lock ? 'on' : 'off'})</option>
            <option value="on">On</option>
            <option value="off">Off</option>
          </Select>
        </Setting>
        {(s.build_lock ?? defaults.build_lock) && (
          <Setting id={id('build_commands')} name="Build tools" help="Programs that take the lock in an agent's copy, separated by commas. The check command always does.">
            <ListInput id={id('build_commands')} value={s.build_commands} disabled={!steer} onChange={(v) => set({ build_commands: v })} placeholder={defaults.build_commands?.join(', ') ?? DEFAULT_BUILD_COMMANDS} />
          </Setting>
        )}
        <Setting
          id={id('pr_descriptions')}
          name="PR descriptions"
          help="What Submit writes on GitHub. An agent (the runner above) reads the diff, commits and conversation and writes the title and a full description, again only when the code changes; your edits are kept. Plain: agentvc's own summary. Without a working runner it falls back to plain."
        >
          <Select id={id('pr_descriptions')} value={s.pr_descriptions ?? ''} disabled={!steer} onChange={(v) => set({ pr_descriptions: (v || undefined) as PrDescriptions | undefined })}>
            <option value="">Default ({PR_DESCRIPTION_WORDS[defaults.pr_descriptions ?? 'agent']})</option>
            {(Object.keys(PR_DESCRIPTION_WORDS) as PrDescriptions[]).map((c) => (
              <option key={c} value={c}>
                {PR_DESCRIPTION_WORDS[c]}
              </option>
            ))}
          </Select>
        </Setting>
      </div>
      {steer && (
        <div className="ag-start-row">
          <button type="submit" className="btn btn-primary" disabled={busy || !dirty}>
            Save
          </button>
          {dirty && (
            <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => setDraft(null)}>
              Cancel
            </button>
          )}
        </div>
      )}
    </form>
    </details>
  )
}

/** A comma-separated list setting. The text is kept as typed; the list follows it. */
function ListInput({ id, value, onChange, disabled, placeholder }: { id: string; value: string[] | undefined; onChange: (v: string[] | undefined) => void; disabled: boolean; placeholder: string }) {
  const parse = (t: string) => {
    const items = t
      .split(',')
      .map((x) => x.trim())
      .filter(Boolean)
    return items.length ? items : undefined
  }
  const shown = (value ?? []).join(', ')
  const [text, setText] = useState(shown)
  // Follow outside changes (Cancel, a refresh), not our own typing.
  if ((parse(text) ?? []).join(', ') !== shown) setText(shown)
  return (
    <input
      id={id}
      value={text}
      disabled={disabled}
      placeholder={placeholder}
      onChange={(e) => {
        setText(e.target.value)
        onChange(parse(e.target.value))
      }}
    />
  )
}

/** "Agents from here" on a branch page. */
export function AgentsFrom({ agents, workspace, branch }: { agents: Agent[]; workspace: string; branch: string }) {
  const here = agentsOn(agents, workspace, branch)
  if (!here.length) return null
  return (
    <section>
      <h2 className="rv-h2">Agents from here</h2>
      <div className="ag-lines">
        {here.map((a) => (
          <Link key={a.id} to={agentLink(a.id)} className="ag-line">
            <Dot a={a} />
            <span className="ag-line-title">{a.title}</span>
            <span className={`ag-meta ag-text-${agentState(a).tone}`}>{agentState(a).label}</span>
            <span className="ag-line-step muted">{a.question?.text ?? a.last_step ?? ''}</span>
          </Link>
        ))}
      </div>
    </section>
  )
}

const WORKING_STATES: Agent['state'][] = ['queued', 'running', 'asking', 'needs_approval']

/** Seconds since `since` changed, ticking every second while `on`. */
function useTicker(on: boolean, since: unknown): number {
  const [t, setT] = useState<{ since: unknown; n: number }>({ since, n: 0 })
  useEffect(() => {
    if (!on) return
    const id = window.setInterval(() => setT((x) => (x.since === since ? { since, n: x.n + 1 } : { since, n: 1 })), 1000)
    return () => window.clearInterval(id)
  }, [on, since])
  return on && t.since === since ? t.n : 0
}

/**
 * Keep `el` scrolled to its end while the reader is there, as chats do, and
 * only while `on` (the conversation, not a list of diffs); returns its onScroll.
 * Switching `on` jumps to the end, or to the top.
 */
function useStickToEnd(el: RefObject<HTMLDivElement | null>, dep: unknown, on: boolean) {
  const atEnd = useRef(true)
  useLayoutEffect(() => {
    atEnd.current = on
    const e = el.current
    if (e) e.scrollTo({ top: on ? e.scrollHeight : 0 })
  }, [el, on])
  useLayoutEffect(() => {
    const e = el.current
    if (on && e && atEnd.current && e.scrollHeight > e.clientHeight) e.scrollTo({ top: e.scrollHeight })
  }, [el, dep, on])
  return () => {
    const e = el.current
    if (e) atEnd.current = e.scrollHeight - e.scrollTop - e.clientHeight < 40
  }
}

/** Starts another agent with the same prompt from the same branch, to compare or to retry. */
function RunAgain({ a }: { a: Agent }) {
  const { busy, act } = useAgentAction()
  const navigate = useNavigate()
  if (a.mode === 'resolve' || WORKING_STATES.includes(a.state)) return null
  const again = async () => {
    let id = ''
    const ok = await act(async () => {
      const r = await api.startAgent({
        workspace: a.workspace,
        from: a.start.branch,
        prompt: a.prompt,
        mode: a.mode === 'revise' ? 'revise' : 'new',
        runner: (a.runner as AgentRunner) || undefined,
        model: a.model || undefined,
        permissions: a.runner === 'claude' ? a.permissions : undefined,
        check: a.check || undefined,
        auto_land: a.auto_land,
      })
      id = r.agent.id
    }, 'Started another agent with the same prompt.')
    if (ok && id) navigate(agentLink(id))
  }
  return (
    <button type="button" className="btn btn-ghost" disabled={busy} title={`Start another agent with the same prompt from ${a.start.branch}; this one stays as it is`} onClick={() => void again()}>
      Run again
    </button>
  )
}

/**
 * `/review/a/:id`: one agent, one column as wide as the panel, like a chat in
 * Claude Code or Cursor: the conversation with what it did folded in between
 * replies, its changes and checks as tabs, the reply box at the bottom.
 */
export function AgentPage() {
  const { id = '' } = useParams()
  const steer = useCanSteer()
  const data = useResource(`agent:${id}`, () => api.agent(id))
  const { catalogs } = useToolCatalogs()
  const [open, setOpen] = useState<Set<string> | null>(null)
  const [tab, setTab] = useState<AgentTab | null>(null)
  const target = `agent:${id}`
  const { threads, aiReview } = useThreads(id ? target : null)
  const active = !!data.data && WORKING_STATES.includes(data.data.agent.state)
  const ticked = useTicker(active && !!data.data?.agent.turn_started_at, data.data)
  const a0 = data.data?.agent
  const chatEl = useRef<HTMLDivElement | null>(null)
  const resolving = a0?.mode === 'resolve' && !!a0 && !WORKING_STATES.includes(a0.state)
  const onChatScroll = useStickToEnd(
    chatEl,
    `${a0?.messages.length}:${data.data?.steps.length}:${a0?.state}:${a0?.live_text?.length ?? 0}`,
    (tab ?? (resolving ? 'changes' : 'conversation')) === 'conversation',
  )
  if (data.error) return <div className="page rv"><ErrorNote error={data.error} /></div>
  if (!data.data) return <div className="page rv"><Skeleton rows={5} /></div>
  const { agent: a, steps } = data.data
  const q = a.question
  const files = a.result?.changes ?? a.result?.paths.map((path) => ({ path, kind: 'modified' as const })) ?? []
  const canReply = q?.kind === 'ask' || a.state === 'running' || a.state === 'queued' || a.state === 'ready' || a.state === 'tests_failing' || a.state === 'failed' || a.state === 'stopped' || canFollowUp(a)
  const clashed = new Set(a.conflict?.paths ?? [])
  // A few files open at once, like a review; the clashed ones for a resolve.
  const openFiles = open ?? new Set(a.mode === 'resolve' ? files.filter((f) => clashed.has(f.path)).map((f) => f.path) : !active && files.length <= 3 ? files.map((f) => f.path) : [])
  const plan = planOf(steps)
  // A resolve is reviewed in its changes; everything else starts at the conversation.
  const shownTab: AgentTab = tab ?? (resolving ? 'changes' : 'conversation')
  const stats: { k: string; v: string; title?: string; tone?: string }[] = [
    { k: 'Time', v: a.seconds + ticked > 0 ? duration(a.seconds + ticked) : '—' },
    { k: 'Cost', v: a.cost_usd > 0 ? money(a.cost_usd) : active ? 'after this turn' : '—', title: active ? 'Claude Code reports the cost when this turn ends' : undefined },
    { k: 'Turns', v: a.turns > 0 ? String(a.turns) : '—', title: 'Model turns, as the runner counts them' },
    a.model ? { k: 'Model', v: modelLabel(a.runner as AgentRunner, a.model, catalogs), title: a.model } : null,
    { k: 'Checks', v: a.tests ? (a.tests.passed ? 'pass' : 'fail') : 'none', tone: a.tests ? (a.tests.passed ? 'ok' : 'bad') : undefined },
  ].filter((x) => x !== null)
  return (
    <div className="rv ag-page">
      <header className="ag-top">
        <div className="ag-top-main">
          <Where a={a} />
          <h1 className="rv-title" title={a.prompt}>
            {a.title}
          </h1>
          <p className="muted ag-sub">
            {resultWords(a)} · {a.machine}
            {a.mode === 'new' && a.state !== 'discarded' ? (
              <>
                {' · branch '}
                <span className="mono">{a.branch}</span>
              </>
            ) : null}
            {a.stack && a.stack.length > 0 && (
              <span title="One branch per review, each stacked on the one before. Landing puts them all on the stack.">
                {' · reviews '}
                <span className="mono">{a.stack.join(' → ')}</span>
              </span>
            )}
            {a.landed
              ? a.landed.outcome === 'queued'
                ? ` · waiting to land on ${a.landed.branch} (that workspace is busy)`
                : ` · landed ${a.landed.automatic ? 'automatically ' : ''}on ${a.landed.branch}`
              : ''}
            {a.runner === 'claude' && (
              <>
                {' · '}
                <Link to={PERMISSIONS_LINK} title={a.claude_mode ? `Claude Code mode: ${a.claude_mode}` : 'What it may do'}>
                  {PERMISSION_WORDS[a.permissions ?? 'edits'].split(':')[0]}
                  {a.sandbox ? ', sandboxed' : ''}
                </Link>
              </>
            )}
            {(a.state !== 'discarded' || a.result?.commit) && (
              <>
                {' · '}
                <BrowseCode
                  codeRef={`agent:${a.id}`}
                  folder={steer && !a.landed && a.state !== 'discarded' && a.state !== 'landed' ? a.worktree : undefined}
                  title="Browse every file of the agent's worktree, as it is now"
                />
              </>
            )}
          </p>
        </div>
        <div className="ag-top-side">
          <div className="ag-stats">
            {stats.map((x) => (
              <div key={x.k} title={x.title}>
                <span>{x.k}</span>
                <b className={x.tone ? `ag-tone-${x.tone}` : undefined}>{x.v}</b>
              </div>
            ))}
          </div>
          {steer && !(q?.kind === 'approve') && (
            <div className="ag-top-acts">
              <Actions a={a} />
              <RunAgain a={a} />
            </div>
          )}
        </div>
      </header>

      <AgentTabs tab={shownTab} setTab={setTab} files={files.length} a={a} />
      <div className="ag-scroll" ref={chatEl} onScroll={onChatScroll}>
        <div className="ag-body">
          {shownTab === 'conversation' && (
            <>
              {a.mode === 'resolve' && a.conflict && (
                <section className="conf-box conf-agent" aria-label="The clash">
                  <header>
                    <b>
                      {a.start.branch} clashed with {a.conflict.parent.replace(/^origin\//, '')} at “{a.conflict.subject}”
                    </b>
                    <span className="muted">
                      {(a.markers_left ?? []).length
                        ? `Markers are still in ${(a.markers_left ?? []).join(', ')}.`
                        : `Files that clashed: ${a.conflict.paths.join(', ')}. Its change as it will be on ${a.conflict.parent.replace(/^origin\//, '')} is under Changes.`}
                      {a.conflict.rest > 0 ? ` Its ${plural(a.conflict.rest, 'later commit')} replay on top when you accept.` : ''}
                    </span>
                  </header>
                </section>
              )}
              <Conversation a={a} steps={steps} />
              {a.error && <p className="ag-err">{a.error}</p>}
              {a.land_error && a.state !== 'landed' && <p className="ag-err">Did not land by itself: {a.land_error}</p>}
              {!active && files.length > 0 && (
                <button type="button" className="ag-changed" onClick={() => setTab('changes')}>
                  <span>Changed {plural(files.length, 'file')}</span>
                  {a.result && (a.result.insertions > 0 || a.result.deletions > 0) && (
                    <span className="mono">
                      <span className="ag-ins">+{a.result.insertions}</span> <span className="ag-del">−{a.result.deletions}</span>
                    </span>
                  )}
                  {a.tests && <span className={a.tests.passed ? 'ag-tone-ok' : 'ag-tone-bad'}>{a.tests.passed ? 'checks pass' : 'checks fail'}</span>}
                  <span className="ag-changed-go">Review changes</span>
                </button>
              )}
              {canFollowUp(a) && (
                <p className="muted ag-hint">
                  Its work is on <Link to={branchLink(a.workspace, a.landed!.branch)}>{a.landed!.branch}</Link>. Review it there; a reply or review comments send it
                  back to work, and its next result lands as a new version of {a.landed!.branch}
                  {a.auto_land ? ' by itself' : ''}.
                </p>
              )}
              {!steer && <WatchOnly machine={a.machine} />}
            </>
          )}
          {shownTab === 'changes' && (
            <>
              {a.mode === 'resolve' && a.conflict && (
                <section className="conf-box conf-agent" aria-label="The clash">
                  <header>
                    <b>
                      {a.start.branch} clashed with {a.conflict.parent.replace(/^origin\//, '')} at “{a.conflict.subject}”
                    </b>
                    <span className="muted">
                      {(a.markers_left ?? []).length
                        ? `Markers are still in ${(a.markers_left ?? []).join(', ')}.`
                        : `Files that clashed: ${a.conflict.paths.join(', ')}. Its change as it will be on ${a.conflict.parent.replace(/^origin\//, '')} is under Changes.`}
                      {a.conflict.rest > 0 ? ` Its ${plural(a.conflict.rest, 'later commit')} replay on top when you accept.` : ''}
                    </span>
                  </header>
                </section>
              )}
              <ChangesPanel a={a} files={files} active={active} threads={threads} review={aiReview} readOnly={!steer} clashed={clashed} open={openFiles} setOpen={setOpen} />
            </>
          )}
          {shownTab === 'checks' && <ChecksPanel a={a} />}
        </div>
        {(plan || q || (steer && canReply)) && (
          <div className="ag-dock">
            {plan && <PlanCard plan={plan} working={active} />}
            {q && (
              <div className="ag-card ag-card-ask">
                {q.kind === 'ask' ? <Markdown className="ag-q" text={q.text} /> : <pre className="ag-cmd">{q.text}</pre>}
                {steer && q.kind === 'approve' && <Actions a={a} />}
              </div>
            )}
            {steer && canReply && (
              <ReplyBox
                a={a}
                // Stop is in the header already.
                stop={false}
                placeholder={
                  q?.kind === 'ask'
                    ? 'Answer the agent…'
                    : a.mode === 'resolve'
                      ? 'Redo: say what to resolve differently…'
                      : canFollowUp(a)
                        ? `Reply: what should it change on ${a.landed!.branch}?`
                        : 'Reply: what should it do next?'
                }
              />
            )}
          </div>
        )}
      </div>
    </div>
  )
}
