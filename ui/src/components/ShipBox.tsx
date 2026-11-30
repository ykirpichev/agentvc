// "Commit · Submit for review · Merge": the branch page's one box that says
// where a branch is on its way to main and offers the next step as the
// primary button. On the trunk page it only commits (as a new branch).

import { useState, type FormEvent, type ReactNode } from 'react'
import { api } from '../api/client'
import { useLive } from '../api/live'
import type { WorkspaceInfo, WsBranch, WsOp } from '../api/types'
import { branchLink, useGo } from '../core/links'
import { branchFromMessage, mergeText, shipStep, stageOf, uncommittedOn, type ShipStage, type ShipStep } from '../core/ship'
import { plural } from '../lib/format'
import { undoIn } from './stackEdit'
import { useToast } from './Toaster'
import './ship.css'

const STAGES: { key: ShipStage; label: string }[] = [
  { key: 'commit', label: 'Commit' },
  { key: 'review', label: 'Submit for review' },
  { key: 'merge', label: 'Merge' },
]

export function ShipBox({ w, b }: { w: WorkspaceInfo; b: WsBranch | null }) {
  const toast = useToast()
  const go = useGo()
  const { refresh } = useLive()
  const [busy, setBusy] = useState(false)
  const trunk = w.trunk.replace(/^origin\//, '')
  const step: ShipStep | null = b ? shipStep(w, b) : uncommittedOn(w, null) ? { kind: 'commit', count: w.uncommitted_count ?? 0, files: w.uncommitted ?? [] } : null
  if (!step) return null
  const stage = stageOf(step)

  const run = async (op: WsOp, done: (r: Awaited<ReturnType<typeof api.stackEdit>>) => string, after?: (r: Awaited<ReturnType<typeof api.stackEdit>>) => void) => {
    setBusy(true)
    try {
      const r = await api.stackEdit(w.id, op)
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
        {step.kind === 'commit' && (
          <CommitForm
            w={w}
            b={b}
            step={step}
            busy={busy}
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
            <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void run({ op: 'restack', branch: b!.name }, () => `Restacked ${b!.name}.`)}>
              Restack
            </button>
          </Line>
        )}
        {step.kind === 'submit' && (
          <Line
            text={
              step.branches.length > 1
                ? `Not on GitHub yet. Submit pushes ${step.branches.join(', ')} and opens a pull request for each, every one based on the branch below it, so each PR shows only its own change.`
                : `Not on GitHub yet. Submit pushes ${step.branches[0]} and opens a pull request into ${b?.parent === w.trunk ? trunk : b?.parent}.`
            }
          >
            <button
              type="button"
              className="btn btn-primary"
              disabled={busy}
              onClick={() => void run({ op: 'submit', branch: b!.name }, (r) => submitted(r.result?.prs))}
            >
              {step.branches.length > 1 ? `Submit ${step.branches.length} for review` : 'Submit for review'}
            </button>
          </Line>
        )}
        {step.kind === 'push' && (
          <Line text={`${step.branches.join(', ')} ha${step.branches.length === 1 ? 's' : 've'} commits that are not on GitHub yet. Push updates the open pull request${step.branches.length === 1 ? '' : 's'}.`}>
            <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void run({ op: 'submit', branch: b!.name }, (r) => submitted(r.result?.prs, true))}>
              Push update
            </button>
          </Line>
        )}
        {step.kind === 'draft' && <Line text={`PR #${step.number} of ${step.branch} is a draft. Mark it ready for review on GitHub, then merge here.`}>{prLink(b)}</Line>}
        {step.kind === 'wait' && (
          <Line text={`Checks are running on PR #${step.number}${step.branch !== b?.name ? ` of ${step.branch}` : ''}. Merge is ready when they pass.`}>
            <button type="button" className="btn btn-ghost" disabled>
              Merge
            </button>
            {prLink(b)}
          </Line>
        )}
        {step.kind === 'fix' && (
          <Line bad text={`PR #${step.number}${step.branch !== b?.name ? ` of ${step.branch}` : ''}: ${step.why}. Fix it (or send it to an agent below), commit, then Push.`}>
            {prLink(b)}
          </Line>
        )}
        {step.kind === 'merge' && (
          <Line text={mergeText(step.chain, step.above, trunk)}>
            <button
              type="button"
              className="btn btn-primary"
              disabled={busy}
              onClick={() =>
                void run({ op: 'merge', branch: b!.name }, (r) => {
                  if (r.result?.merged?.some((x) => x.branch === b!.name)) go(branchLink(w.id, step.above[0] ?? w.trunk))
                  const merged = r.result?.merged ?? []
                  const stop = r.result?.stopped
                  const m = merged.length ? `Merged ${merged.map((x) => `#${x.number}`).join(', ')}.` : 'Nothing merged.'
                  return stop ? `${m} Stopped at ${stop.branch}: ${stop.message}` : `${m}${step.above.length ? ` ${step.above.join(', ')} moved onto ${trunk}.` : ''}`
                })
              }
            >
              {step.chain.length > 1 ? `Merge ${step.chain.length} PRs` : 'Merge'}
            </button>
            {prLink(b)}
          </Line>
        )}
        {step.kind === 'merged' && <Line text={`PR #${step.number} is merged. Sync removes the branch and moves anything above it onto ${trunk}.`}>{prLink(b)}</Line>}
      </div>
    </section>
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

function submitted(prs: { branch: string; number: number }[] | undefined, update = false): string {
  if (!prs?.length) return update ? 'Pushed.' : 'Pushed; no pull request was opened.'
  return `${update ? 'Pushed' : 'Submitted'}: ${prs.map((p) => `${p.branch} #${p.number}`).join(', ')}.`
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
