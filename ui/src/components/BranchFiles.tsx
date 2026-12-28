// The files a stacked branch changes, each opening to its diff: a filter,
// lines added and removed, and "Viewed" marks to work through a big change.

import { useEffect, useRef, useState } from 'react'
import { ref } from '../api/client'
import type { BranchDetail, CommentThread, WorkspaceInfo } from '../api/types'
import { joinPath } from '../core/editor'
import { useViewed } from '../core/viewed'
import { useHotkeys } from '../keyboard/hotkeys'
import { plural } from '../lib/format'
import { DiffView } from './DiffView'
import { Icon } from './Icon'

type File = BranchDetail['files'][number]

export function BranchFiles({
  d,
  w,
  target,
  threads,
  readOnly,
  open,
  setOpen,
}: {
  d: BranchDetail
  w: WorkspaceInfo
  target: string
  threads: CommentThread[]
  readOnly: boolean
  /** The path whose diff shows. */
  open: string | null
  setOpen: (path: string | null) => void
}) {
  const [filter, setFilter] = useState('')
  const { isViewed, mark } = useViewed(target)
  const rows = useRef(new Map<string, HTMLDivElement>())
  // A file opened by a key or by finishing the one before it: bring it up.
  const bringUp = useRef<string | null>(null)
  useEffect(() => {
    if (!open || bringUp.current !== open) return
    bringUp.current = null
    rows.current.get(open)?.scrollIntoView({ block: 'start' })
  }, [open])

  const q = filter.trim().toLowerCase()
  const shown = q ? d.files.filter((f) => f.path.toLowerCase().includes(q)) : d.files
  const viewed = d.files.filter(isViewed).length
  const at = shown.findIndex((f) => f.path === open)
  const show = (f: File | undefined) => {
    if (!f) return
    bringUp.current = f.path
    setOpen(f.path)
  }
  const setViewed = (f: File, on: boolean) => {
    mark(f, on)
    if (!on || open !== f.path) return
    // Done with the open one: on to the next that is left.
    const i = shown.indexOf(f)
    const next = [...shown.slice(i + 1), ...shown.slice(0, i)].find((x) => !isViewed(x))
    if (next) show(next)
    else setOpen(null)
  }
  const group = 'Files'
  useHotkeys([
    { keys: 'n', description: 'Next file', group, handler: () => show(shown[at + 1]) },
    { keys: 'p', description: 'Previous file', group, handler: () => show(at > 0 ? shown[at - 1] : undefined) },
    {
      keys: 'v',
      description: 'Mark the open file viewed and go to the next',
      group,
      handler: () => {
        const f = shown[at]
        if (f) setViewed(f, !isViewed(f))
      },
    },
  ])

  const sum = (k: 'insertions' | 'deletions') => d.files.reduce((n, f) => n + (f[k] ?? 0), 0)
  return (
    <section>
      <h2 className="rv-h2">
        Files{' '}
        <span className="muted">
          · {plural(d.files.length, 'file')} <span className="ag-ins">+{sum('insertions')}</span> <span className="ag-del">−{sum('deletions')}</span>
          {viewed > 0 && ` · ${viewed} viewed`}
        </span>
      </h2>
      {d.files.length > 6 && (
        <div className="ag-files-bar bf-bar">
          <input className="ag-filter" type="search" value={filter} onChange={(e) => setFilter(e.target.value)} placeholder={`Filter ${d.files.length} files…`} aria-label="Filter changed files" />
        </div>
      )}
      <div className="rv-files">
        {shown.map((f) => {
          const isOpen = open === f.path
          const done = isViewed(f)
          const comments = threads.filter((t) => t.anchor?.path === f.path && t.state !== 'resolved').length
          return (
            <div
              key={f.path}
              className={`rv-file bf-file ${done ? 'bf-viewed' : ''}`}
              ref={(el) => {
                if (el) rows.current.set(f.path, el)
                else rows.current.delete(f.path)
              }}
            >
              <div className="ag-file-row">
                <button type="button" className="rv-file-head" onClick={() => setOpen(isOpen ? null : f.path)} aria-expanded={isOpen}>
                  <span className="ag-caret">{isOpen ? '▾' : '▸'}</span>
                  <span className={`change change-${f.kind}`}>{f.kind}</span>
                  <span className="mono ag-file-path" title={f.path}>
                    {f.path}
                  </span>
                  {comments > 0 && (
                    <span className="file-ncomments" title={plural(comments, 'open comment')}>
                      <Icon name="comment" size={12} /> {comments}
                    </span>
                  )}
                  {(f.insertions ?? 0) + (f.deletions ?? 0) > 0 && (
                    <span className="ag-file-stat mono">
                      {f.insertions ? <span className="ag-ins">+{f.insertions}</span> : null} {f.deletions ? <span className="ag-del">−{f.deletions}</span> : null}
                    </span>
                  )}
                </button>
                {f.change && (
                  <label className="bf-mark" title="Your own mark, kept in this browser until the file's change is different (v)">
                    <input type="checkbox" checked={done} onChange={(e) => setViewed(f, e.target.checked)} /> Viewed
                  </label>
                )}
              </div>
              {isOpen && (
                <DiffView
                  base={ref.git(d.base)}
                  head={ref.git(d.tip)}
                  path={f.path}
                  kind={f.kind}
                  codeRef={readOnly ? undefined : `branch:${w.id}/${d.name}`}
                  localFile={!readOnly && w.this_machine !== false && d.current ? joinPath(w.folder ?? w.path, f.path) : undefined}
                  comments={{ target, threads, readOnly }}
                />
              )}
            </div>
          )
        })}
        {shown.length === 0 && <p className="muted ag-empty">No changed file matches “{filter}”.</p>}
      </div>
    </section>
  )
}
