// "Commit · Submit for review · Merge": the branch page's one box that says
// where a branch is on its way to main and offers the next step as the
// primary button. On the trunk page it only commits (as a new branch).

import { useState, type FormEvent, type ReactNode } from 'react'
import { api } from '../api/client'
import { useLive } from '../api/live'
import { Link } from 'react-router'
import type { Agent, WorkspaceInfo, WsBranch, WsOp } from '../api/types'
import { agentLink, agentState, fixerOf } from '../core/agents'
import { branchLink, useGo } from '../core/links'
import { aboveText, autoMergeOf, autoMergeText, branchFromMessage, mergeText, shipStep, stageOf, uncommittedOn, type ShipStage, type ShipStep } from '../core/ship'
import { plural } from '../lib/format'
import { undoIn } from './stackEdit'
import { useToast } from './Toaster'
import './ship.css'

const STAGES: { key: ShipStage; label: string }[] = [
  { key: 'commit', label: 'Commit' },
  { key: 'review', label: 'Submit for review' },
  { key: 'merge', label: 'Merge' },
]

/** Steps from which a merge can be asked for ahead of time: every PR is there and pushed. */
const whenReadySteps = new Set<ShipStep['kind']>(['wait', 'merge', 'fix', 'draft'])

export function ShipBox({ w, b, agents = [] }: { w: WorkspaceInfo; b: WsBranch | null; agents?: Agent[] }) {
  const toast = useToast()
  const go = useGo()
  const { refresh } = useLive()
  const [busy, setBusy] = useState<false | string>(false)
  const trunk = w.trunk.replace(/^origin\//, '')
  const step: ShipStep | null = b ? shipStep(w, b) : uncommittedOn(w, null) ? { kind: 'commit', count: w.uncommitted_count ?? 0, files: w.uncommitted ?? [] } : null
  if (!step) return null
  const stage = stageOf(step)

  const run = async (op: WsOp, done: (r: Awaited<ReturnType<typeof api.stackEdit>>) => string, after?: (r: Awaited<ReturnType<typeof api.stackEdit>>) => void) => {
    setBusy(op.op)
    try {
      // A restack of the branches above that conflicts goes to the resolve agent (the workspace's conflicts setting).
      const r = await api.stackEdit(w.id, op, op.op === 'submit' ? 'resolve' : false)
      if (r.outcome === 'queued') toast.ok(`Queued: ${r.reason ?? 'an agent is working there'}. It applies when the agent stops.`, { undo: false })
      else {
        const text = done(r)
        toast.ok(text, { undo: op.op === 'commit' ? undoIn(w.id, text) : false })
        after?.(r)
      }
    } catch (e) {
      toast.error(e)
    } finally {
      setBusy(false)
      refresh()
    }
  }

  const name = b?.name ?? trunk
  const auto = b ? autoMergeOf(w, b) : undefined
  // GitHub holds one back for a review or check it requires: Merge would be refused now.
  const held = step.kind === 'merge' && w.branches.some((x) => step.chain.includes(x.name) && x.pr?.status?.mergeable_state === 'blocked')
  const whenReady = (label: string, style = 'btn-primary') => (
    <button
      type="button"
      className={`btn ${style}`}
      disabled={!!busy}
      title="Merges on its own as checks and reviews pass, while agentvcd runs. Editing one of the branches calls it off."
      onClick={() => void run({ op: 'merge_when_ready', branch: b!.name }, () => `${b!.name} merges when it is ready.`)}
    >
      {label}
    </button>
  )
  return (
    <section className="ship" aria-label={`Ship ${name}`} id="ship">
      {b && (
        <ol className="ship-stages" aria-label="Steps to main">
          {STAGES.map((s, i) => {
            const at = STAGES.findIndex((x) => x.key === stage)
            const state = step.kind === 'merged' || i < at ? 'done' : i === at ? 'now' : 'later'
            return (
              <li key={s.key} className={`ship-stage ship-${state}`} aria-current={state === 'now' ? 'step' : undefined}>
                <span className="ship-dot" aria-hidden>
                  {state === 'done' ? '✓' : i + 1}
                </span>
                <span className="ship-label">{s.label}</span>
              </li>
            )
          })}
        </ol>
      )}
      <div className="ship-body">
        {auto && step.kind !== 'merged' && (
          <Line bad={!!auto.stopped} text={autoMergeText(auto, b!)}>
            {auto.stopped && whenReadySteps.has(step.kind) && whenReady('Ask again')}
            <button type="button" className="btn btn-ghost" disabled={!!busy} onClick={() => void run({ op: 'cancel_merge', branch: auto.branch }, () => (auto.stopped ? 'Dismissed.' : `${auto.branch} no longer merges by itself.`))}>
              {auto.stopped ? 'Dismiss' : "Don't merge"}
            </button>
          </Line>
        )}
        {step.kind === 'commit' && (
          <CommitForm
            w={w}
            b={b}
            step={step}
            busy={!!busy}
            onCommit={(message, newBranch) =>
              void run(
                { op: 'commit', message, new_branch: newBranch },
                () => (newBranch ? `Committed as ${newBranch} on ${b?.name ?? trunk}.` : `Committed to ${b?.name}.`),
                () => newBranch && go(branchLink(w.id, newBranch)),
              )
            }
          />
        )}
        {step.kind === 'restack' && (
          <Line text={`${b?.parent.replace(/^origin\//, '')} changed under this branch. Restack it before review.`}>
            <button type="button" className="btn btn-primary" disabled={!!busy} onClick={() => void run({ op: 'restack', branch: b!.name }, () => `Restacked ${b!.name}.`)}>
              Restack
            </button>
          </Line>
        )}
        {step.kind === 'submit' && (
          <Line
            text={
              step.branches.length > 1
                ? `Not on GitHub yet. Submit pushes ${step.branches.join(', ')} and opens a pull request for each, every one based on the branch below it, so each PR shows only its own change.`
                : `Not on GitHub yet. Submit pushes ${step.branches[0]} and opens a pull request into ${b?.parent === w.trunk ? trunk : b?.parent}.${aboveText(step.above)}`
            }
          >
            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busy}
              aria-busy={busy === 'submit'}
              onClick={() => void run({ op: 'submit', branch: b!.name }, (r) => submitted(r.result))}
            >
              {busy === 'submit' ? <Working text="Submitting" /> : step.branches.length > 1 ? `Submit ${step.branches.length} for review` : 'Submit for review'}
            </button>
            {busy === 'submit' && <span className="ship-note">Agents write the PR descriptions; this takes up to a minute.</span>}
          </Line>
        )}
        {step.kind === 'push' && (
          <Line text={`${step.branches.join(', ')} ha${step.branches.length === 1 ? 's' : 've'} commits that are not on GitHub yet. Push updates the open pull request${step.branches.length === 1 ? '' : 's'}.${aboveText(step.above)}`}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busy}
              aria-busy={busy === 'submit'}
              title={step.above.length ? `Push ${[...step.branches, ...step.above].join(', ')}; a branch above with uncommitted edits or unpushed commits of its own is left alone` : undefined}
              onClick={() => void run({ op: 'submit', branch: b!.name }, (r) => submitted(r.result, true))}
            >
              {busy === 'submit' ? <Working text="Pushing" /> : step.above.length ? `Push ${step.branches.length + step.above.length} updates` : 'Push update'}
            </button>
            {busy === 'submit' && <span className="ship-note">Updating the PR description{step.branches.length + step.above.length > 1 ? 's' : ''} too; this can take up to a minute.</span>}
          </Line>
        )}
        {step.kind === 'draft' && <Line text={`PR #${step.number} of ${step.branch} is a draft. Mark it ready for review on GitHub, then merge here.`}>{prLink(b)}</Line>}
        {step.kind === 'wait' && !auto && (
          <Line text={`Checks are running on PR #${step.number}${step.branch !== b?.name ? ` of ${step.branch}` : ''}.`}>
            {whenReady('Merge when ready')}
            {prLink(b)}
          </Line>
        )}
        {step.kind === 'fix' && <FixLine w={w} b={b} step={step} agents={agents} />}
        {step.kind === 'merge' && !(auto && !auto.stopped) && (
          <Line text={mergeText(step.chain, step.above, trunk)}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!!busy}
              onClick={() =>
                void run({ op: 'merge', branch: b!.name }, (r) => {
                  if (r.result?.merged?.some((x) => x.branch === b!.name)) go(branchLink(w.id, step.above[0] ?? w.trunk))
                  const merged = r.result?.merged ?? []
                  const stop = r.result?.stopped
                  const queued = r.result?.queued ?? []
                  const how = r.result?.native_stack ? ` as GitHub stack #${r.result.native_stack}` : ''
                  const m = merged.length
                    ? `Merged ${merged.map((x) => `#${x.number}`).join(', ')}${how}.`
                    : queued.length
                      ? `Added ${queued.map((x) => `#${x.number}`).join(', ')} to the merge queue${how}. Sync drops them once they land.`
                      : 'Nothing merged.'
                  return stop ? `${m} Stopped at ${stop.branch}: ${stop.message}` : `${m}${step.above.length ? ` ${step.above.join(', ')} moved onto ${trunk}.` : ''}`
                })
              }
            >
              {step.chain.length > 1 ? `Merge ${step.chain.length} PRs` : 'Merge'}
            </button>
            {!auto && (step.chain.length > 1 || held) && whenReady(step.chain.length > 1 ? 'Merge all as they get ready' : 'Merge when ready', 'btn-ghost')}
            {prLink(b)}
          </Line>
        )}
        {step.kind === 'merged' && <Line text={`PR #${step.number} is merged. Sync removes the branch and moves anything above it onto ${trunk}.`}>{prLink(b)}</Line>}
      </div>
    </section>
  )
}

/** A PR in the way fails: who is fixing it (by default an agent, started by itself), or how to. */
function FixLine({ w, b, step, agents }: { w: WorkspaceInfo; b: WsBranch | null; step: Extract<ShipStep, { kind: 'fix' }>; agents: Agent[] }) {
  const toast = useToast()
  const go = useGo()
  const { refresh } = useLive()
  const [busy, setBusy] = useState(false)
  const of = step.branch !== b?.name ? ` of ${step.branch}` : ''
  const target = w.branches.find((x) => x.name === step.branch)
  const st = target?.pr?.status
  const checksFail = st?.checks === 'fail'
  if (!checksFail) {
    return (
      <Line bad text={`PR #${step.number}${of}: ${step.why}. Fix it (or send it to an agent below), commit, then Push.`}>
        {prLink(b)}
      </Line>
    )
  }
  const failing = st?.failing?.length ? st.failing.join(', ') : 'checks'
  const fixer = fixerOf(agents, w.id, step.branch, st?.head)
  const act = async (f: () => Promise<{ agent: Agent }>, done: (a: Agent) => string, open = false) => {
    setBusy(true)
    try {
      const r = await f()
      toast.ok(done(r.agent), { undo: false })
      if (open) go(agentLink(r.agent.id))
    } catch (e) {
      toast.error(e)
    } finally {
      setBusy(false)
      refresh()
    }
  }
  const fixNow = (
    <button
      type="button"
      className="btn btn-primary"
      disabled={busy || w.kind === 'remote'}
      title={`Start an agent that fixes ${failing}; its fix goes on ${step.branch} and is pushed to PR #${step.number} by itself`}
      onClick={() => void act(() => api.agentFixChecks(w.id, step.branch), (a) => `${a.id} is fixing ${failing}.`, true)}
    >
      Fix with an agent
    </button>
  )
  if (fixer) {
    const s = agentState(fixer)
    const working = ['queued', 'running', 'asking', 'needs_approval'].includes(fixer.state)
    const watch = (
      <Link className={`btn ${working ? 'btn-primary' : 'btn-ghost'}`} to={agentLink(fixer.id)}>
        {working ? 'Watch the agent' : 'Open the agent'}
      </Link>
    )
    if (working) {
      return (
        <Line text={`PR #${step.number}${of}: ${failing} failed. ${fixer.id} is fixing it (${s.label.toLowerCase()}); the fix goes on ${step.branch} and is pushed by itself once its checks pass.`}>
          {watch}
          <button
            type="button"
            className="btn btn-ghost"
            disabled={!!busy}
            title="Stop the agent; what it did so far is kept, and nothing is pushed"
            onClick={() => void act(() => api.agentStop(fixer.id), (a) => `Stopping ${a.id}. Nothing is pushed.`)}
          >
            Stop
          </button>
          {prLink(b)}
        </Line>
      )
    }
    if (fixer.fix?.pushed && fixer.fix.pushed === st?.head) {
      return (
        <Line bad text={`PR #${step.number}${of}: ${failing} still fails after ${fixer.id}'s fix. Another agent tries soon, up to three in all; or fix it yourself, commit, then Push.`}>
          {watch}
          {prLink(b)}
        </Line>
      )
    }
    const why =
      fixer.state === 'landed'
        ? fixer.fix?.unchanged
          ? 'it changed nothing, so the failing checks are yours to look at; see why in its reply'
          : fixer.fix?.push_error
            ? `its fix is on ${step.branch}, but the push failed: ${fixer.fix.push_error}`
            : `its fix is on ${step.branch} and being pushed`
        : fixer.state === 'ready'
          ? 'it changed nothing; see why in its reply'
          : fixer.state === 'stopped'
            ? 'it was stopped, and nothing was pushed'
            : fixer.state === 'tests_failing'
              ? 'its own checks still fail, so nothing was pushed'
              : `${s.label.toLowerCase()}, and nothing was pushed`
    return (
      <Line bad={fixer.state !== 'landed' || !!fixer.fix?.push_error} text={`PR #${step.number}${of}: ${failing} failed. ${fixer.id} tried to fix it: ${why}.`}>
        {watch}
        {fixer.state !== 'landed' && fixNow}
        {prLink(b)}
      </Line>
    )
  }
  const skipped = st?.auto_fix?.head === st?.head ? st?.auto_fix?.skipped : undefined
  if (st?.auto_fix?.head === st?.head && st?.auto_fix?.editor) {
    return (
      <Line bad text={`PR #${step.number}${of}: ${failing} failed. Sent to the agent open in your editor on ${step.branch}, which fixes and pushes it; if it doesn't pick it up within a few minutes, a new agent does.`}>
        {fixNow}
        {prLink(b)}
      </Line>
    )
  }
  return (
    <Line bad text={`PR #${step.number}${of}: ${failing} failed. ${skipped ? `Not fixed by itself: ${skipped}.` : st?.pending ? 'An agent fixes it once the other checks finish.' : 'An agent picks it up at the next check refresh, or start one now.'}`}>
      {fixNow}
      {prLink(b)}
    </Line>
  )
}

function Line({ text, bad, children }: { text: string; bad?: boolean; children?: ReactNode }) {
  return (
    <div className={`ship-line ${bad ? 'ship-bad' : ''}`}>
      <p>{text}</p>
      {children && <div className="ship-acts">{children}</div>}
    </div>
  )
}

function prLink(b: WsBranch | null) {
  if (!b?.pr?.url) return null
  return (
    <a className="btn btn-ghost" href={b.pr.url} target="_blank" rel="noreferrer">
      PR #{b.pr.number} on GitHub ↗
    </a>
  )
}

type EditResult = Awaited<ReturnType<typeof api.stackEdit>>['result']

/** What Submit / Push did: the PRs, the branches above that came along, and the ones left alone and why. */
function submitted(r: EditResult, update = false): string {
  const prs = r?.prs ?? []
  let text = prs.length
    ? `${update ? 'Pushed' : 'Submitted'}: ${prs.map((p) => `${p.branch} #${p.number}`).join(', ')}.`
    : update
      ? 'Pushed.'
      : 'Pushed; no pull request was opened.'
  if (r?.above?.length) text += ` ${r.above.join(', ')} ${r.above.length === 1 ? 'was' : 'were'} restacked and pushed with it.`
  for (const a of r?.resolving ?? []) if (a.agent) text += ` ${a.branch} conflicts; ${a.agent} is resolving it, so it was not pushed.`
  const resolving = new Set((r?.resolving ?? []).filter((a) => a.agent).map((a) => a.branch))
  for (const h of r?.held ?? []) if (!resolving.has(h.branch)) text += ` Not pushed: ${h.reason}.`
  return text
}

/** A button's label while its request runs. */
function Working({ text }: { text: string }) {
  return (
    <>
      <span className="ship-spin" aria-hidden />
      {text}…
    </>
  )
}

function CommitForm({
  w,
  b,
  step,
  busy,
  onCommit,
}: {
  w: WorkspaceInfo
  b: WsBranch | null
  step: Extract<ShipStep, { kind: 'commit' }>
  busy: boolean
  onCommit: (message: string, newBranch?: string) => void
}) {
  const [message, setMessage] = useState('')
  const [branch, setBranch] = useState('')
  const trunk = w.trunk.replace(/^origin\//, '')
  const auto = branchFromMessage(message)
  const newName = branch.trim().replace(/\s+/g, '-') || auto
  const shown = step.files.slice(0, 6)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (!message.trim()) return
    if (b) onCommit(message.trim())
    else if (newName) onCommit(message.trim(), newName)
  }
  return (
    <form className="ship-commit" onSubmit={submit}>
      <p>
        {plural(step.count, 'file')} changed in {w.folder ?? w.path} and not committed:{' '}
        <span className="mono">{shown.join(', ')}</span>
        {step.count > shown.length ? ` and ${step.count - shown.length} more` : ''}.
      </p>
      <input
        className="input"
        value={message}
        onChange={(e) => setMessage(e.target.value)}
        placeholder="Commit message"
        aria-label="Commit message"
        spellCheck
      />
      <div className="ship-acts">
        {b && (
          <button type="submit" className="btn btn-primary" disabled={busy || !message.trim()} title={`Add a commit to ${b.name}; branches above it are rebased onto it`}>
            Commit to {b.name}
          </button>
        )}
        <span className="ship-newbranch">
          <button
            type={b ? 'button' : 'submit'}
            className={`btn ${b ? 'btn-ghost' : 'btn-primary'}`}
            disabled={busy || !message.trim() || !newName}
            onClick={b ? () => message.trim() && newName && onCommit(message.trim(), newName) : undefined}
            title={`Start ${newName || 'a new branch'} on ${b?.name ?? trunk} with these changes, so it gets its own pull request`}
          >
            {b ? 'Commit as new branch' : `Commit as new branch on ${trunk}`}
          </button>
          <input
            className="input mono"
            value={branch}
            onChange={(e) => setBranch(e.target.value)}
            placeholder={auto || 'branch-name'}
            aria-label="New branch name"
            spellCheck={false}
          />
        </span>
      </div>
    </form>
  )
}
