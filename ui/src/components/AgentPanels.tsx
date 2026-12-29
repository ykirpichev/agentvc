// The agent page's tabs beside the conversation: the files it changed (each
// opening to its diff, live while it works) and its checks; and its plan,
// pinned above the reply box like the to-do list in Claude Code.

import { useState } from 'react'
import { ref } from '../api/client'
import type { Agent, ChangeKind, AiReview, CommentThread, Ref } from '../api/types'
import { joinPath, openInEditor } from '../core/editor'
import type { PlanItem } from '../core/plan'
import { useViewed } from '../core/viewed'
import { plural } from '../lib/format'
import { DiffView } from './DiffView'
import { AiReviewBar, ReviewBar, ThreadList } from './Comments'
import { scrollToThread } from '../core/comments'
import { Icon } from './Icon'

/**
 * The agent's own to-do list, as its last TodoWrite / update_plan left it.
 * Folded to one line (what it is on now) unless opened.
 */
export function PlanCard({ plan, working }: { plan: PlanItem[]; working: boolean }) {
  const done = plan.filter((p) => p.status === 'completed').length
  const [open, setOpen] = useState(false)
  const now = plan.find((p) => p.status === 'in_progress')
  const nowText = now ? (working && now.active ? now.active : now.text) : done === plan.length ? 'All done' : undefined
  return (
    <section className="ag-plan" aria-label="Plan">
      <button type="button" className="ag-plan-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        <Icon name="chevron" size={11} className={`ag-plan-caret ${open ? 'ag-plan-caret-open' : ''}`} />
        <span className="ag-side-h">Plan</span>
        <span className="muted ag-plan-n">
          {done}/{plan.length}
        </span>
        <span className="ag-plan-bar" aria-hidden>
          <i style={{ width: `${(100 * done) / plan.length}%` }} />
        </span>
        {!open && nowText && <span className="ag-plan-now">{nowText}</span>}
      </button>
      {open && (
        <ol className="ag-plan-list">
          {plan.map((p, i) => (
            <li key={i} className={`ag-plan-${p.status}`}>
              <span className="ag-plan-box" aria-label={p.status.replace('_', ' ')}>
                {p.status === 'completed' ? '✓' : ''}
              </span>
              <span>{p.status === 'in_progress' && working && p.active ? p.active : p.text}</span>
            </li>
          ))}
        </ol>
      )}
    </section>
  )
}

export type AgentTab = 'conversation' | 'changes' | 'checks'

interface FileChange {
  path: string
  kind: ChangeKind
  insertions?: number
  deletions?: number
  /** Names this exact change; missing while the agent works. */
  change?: string
}

/**
 * Every file it changed, with lines added and removed, each opening to its
 * diff (review comments go on the lines). While it works the diff is of its
 * worktree as it is now, and follows its edits.
 */
export function ChangesPanel({
  a,
  files,
  active,
  threads,
  review,
  readOnly,
  clashed,
  open,
  setOpen,
}: {
  a: Agent
  files: FileChange[]
  active: boolean
  threads: CommentThread[]
  review?: AiReview
  readOnly: boolean
  clashed: Set<string>
  open: Set<string>
  setOpen: (s: Set<string>) => void
}) {
  const [filter, setFilter] = useState('')
  const target = `agent:${a.id}`
  const { isViewed, mark } = useViewed(target)
  const viewed = files.filter(isViewed).length
  // Its worktree as it is now while it works; its last commit after.
  const head: Ref | null = active ? (target as Ref) : a.result?.commit ? ref.git(a.result.commit) : null
  const local = a.state !== 'landed' && a.state !== 'discarded'
  const shown = filter.trim() ? files.filter((f) => f.path.toLowerCase().includes(filter.trim().toLowerCase())) : files
  const toggle = (p: string) => {
    const next = new Set(open)
    if (next.has(p)) next.delete(p)
    else next.add(p)
    setOpen(next)
  }
  // Marked viewed, it folds away.
  const setViewed = (f: FileChange, on: boolean) => {
    mark(f, on)
    if (on === open.has(f.path)) toggle(f.path)
  }
  const allOpen = shown.length > 0 && shown.every((f) => open.has(f.path))
  return (
    <div className="ag-changes">
      {(review || !active) && a.worktree && a.state !== 'landed' && a.state !== 'discarded' && files.length > 0 && <AiReviewBar target={target} threads={threads} review={review} agent={a} readOnly={readOnly || active} />}
      <ReviewBar target={target} threads={threads} agent={a} readOnly={readOnly} />
      <ThreadList
        target={target}
        threads={threads}
        onJump={(t) => {
          if (t.anchor) setOpen(new Set(open).add(t.anchor.path))
          scrollToThread(t.id)
        }}
        readOnly={readOnly}
      />
      {files.length === 0 ? (
        <p className="muted ag-empty">{active ? 'No files changed yet.' : 'It changed no files.'}</p>
      ) : (
        <>
          <div className="ag-files-bar">
            {files.length > 6 && (
              <input className="ag-filter" type="search" value={filter} onChange={(e) => setFilter(e.target.value)} placeholder={`Filter ${files.length} files…`} aria-label="Filter changed files" />
            )}
            <span className="muted ag-files-sum">
              {active ? 'So far · ' : ''}
              {plural(files.length, 'file')}
              {a.result ? (
                <>
                  {' '}
                  <span className="ag-ins">+{a.result.insertions}</span> <span className="ag-del">−{a.result.deletions}</span>
                </>
              ) : null}
              {viewed > 0 && ` · ${viewed} viewed`}
            </span>
            {head && (
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                onClick={() => {
                  const next = new Set(open)
                  for (const f of shown) {
                    if (allOpen) next.delete(f.path)
                    else next.add(f.path)
                  }
                  setOpen(next)
                }}
              >
                {allOpen ? 'Collapse all' : 'Expand all'}
              </button>
            )}
          </div>
          <div className="rv-files">
            {shown.map((f) => {
              const isOpen = open.has(f.path)
              const done = isViewed(f)
              return (
                <div key={f.path} className={`rv-file ${done ? 'bf-viewed' : ''}`} id={`agf-${f.path}`}>
                  <div className="ag-file-row">
                    <button type="button" className="rv-file-head" onClick={() => head && toggle(f.path)} disabled={!head} aria-expanded={isOpen}>
                      <span className="ag-caret">{head ? (isOpen ? '▾' : '▸') : ''}</span>
                      <span className={`change change-${f.kind}`}>{f.kind}</span>
                      <span className="mono ag-file-path" title={f.path}>
                        {f.path}
                      </span>
                      {clashed.has(f.path) && <span className="tone tone-conf">clashed</span>}
                      {(f.insertions ?? 0) + (f.deletions ?? 0) > 0 && (
                        <span className="ag-file-stat mono">
                          {f.insertions ? <span className="ag-ins">+{f.insertions}</span> : null} {f.deletions ? <span className="ag-del">−{f.deletions}</span> : null}
                        </span>
                      )}
                    </button>
                    {local && f.kind !== 'removed' && (
                      <button type="button" className="st-link ag-file-open" onClick={() => openInEditor(joinPath(a.worktree, f.path))} title="Open the agent's copy in your editor">
                        Open
                      </button>
                    )}
                    {f.change && (
                      <label className="bf-mark" title="Your own mark, kept in this browser until the agent changes this file again">
                        <input type="checkbox" checked={done} onChange={(e) => setViewed(f, e.target.checked)} /> Viewed
                      </label>
                    )}
                  </div>
                  {isOpen && head && (
                    <DiffView
                      base={ref.git(a.start.commit)}
                      head={head}
                      path={f.path}
                      kind={f.kind}
                      codeRef={target}
                      localFile={local ? joinPath(a.worktree, f.path) : undefined}
                      comments={{ target, threads, readOnly: readOnly || active || a.state === 'discarded' }}
                    />
                  )}
                </div>
              )
            })}
            {shown.length === 0 && <p className="muted ag-empty">No changed file matches “{filter}”.</p>}
          </div>
        </>
      )}
    </div>
  )
}

/** The page's tabs, with counts: the conversation (what it did folds in there), its changes, its checks. */
export function AgentTabs({ tab, setTab, files, a }: { tab: AgentTab; setTab: (t: AgentTab) => void; files: number; a: Agent }) {
  const tabs: { id: AgentTab; label: string; count?: string; tone?: string }[] = [
    { id: 'conversation', label: 'Conversation', count: a.messages.length ? String(a.messages.length) : undefined },
    { id: 'changes', label: 'Changes', count: files ? String(files) : undefined },
  ]
  if (a.tests) tabs.push({ id: 'checks', label: 'Checks', count: a.tests.passed ? 'pass' : 'fail', tone: a.tests.passed ? 'ok' : 'bad' })
  return (
    <div className="ag-tabs" role="tablist">
      {tabs.map((t) => (
        <button key={t.id} type="button" role="tab" aria-selected={tab === t.id} className={`ag-tab ${tab === t.id ? 'ag-tab-on' : ''}`} onClick={() => setTab(t.id)}>
          {t.label}
          {t.count && <span className={`ag-tab-n ${t.tone ? `ag-tab-${t.tone}` : ''}`}>{t.count}</span>}
        </button>
      ))}
    </div>
  )
}

/** The check command's result. */
export function ChecksPanel({ a }: { a: Agent }) {
  const t = a.tests
  if (!t) return <p className="muted ag-empty">No check command ran.</p>
  return (
    <div className="ag-checks">
      <p>
        <span className={t.passed ? 'ag-ins' : 'ag-del'}>{t.passed ? 'Passed' : `Failed${t.exit_code !== null ? ` (exit ${t.exit_code})` : ''}`}</span>{' '}
        <span className="muted">
          · <span className="mono">{t.command}</span> · {(t.duration_ms / 1000).toFixed(1)} s
        </span>
      </p>
      {t.tail.length > 0 && <pre className="ag-cmd">{t.tail.join('\n')}</pre>}
    </div>
  )
}
