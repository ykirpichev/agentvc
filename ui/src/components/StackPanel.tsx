// The sidebar: "Needs you" on top, then every workspace's stack, Graphite
// style (newest branch on top, main at the bottom), with Sync and Undo. Each
// agent shows as one line under the branch it started from. Click a branch to
// open it, double-click to check it out, drag it onto another branch or main
// to move it.

import { useMemo, useState, type DragEvent, type ReactNode, type SyntheticEvent } from 'react'
import { useLocation } from 'react-router'
import { api } from '../api/client'
import { useLive } from '../api/live'
import type { Agent, TaskSummary, WorkspaceInfo, WorkspaceList, WsBranch } from '../api/types'
import { useResource } from '../api/useResource'
import { openExternal, thisWorkspace, toHost } from '../core/embed'
import { inEditor } from '../core/editor'
import { arrangeWorkspaces, toolWords, type Placed } from '../core/arrange'
import { canMoveBranch } from '../core/graph'
import { branchLink, selectionFromPath, taskLink, useGo } from '../core/links'
import { agentLink, agentState, agentsOn } from '../core/agents'
import { mainAhead, needsSync, stackGraph, syncPlan, trunkName, windowState } from '../core/stack'
import { Icon } from './Icon'
import { LANE, StackLines } from './StackLines'
import { prWords, shortSha } from '../core/words'
import { plural } from '../lib/format'
import { checkoutsOf, folderOf, machinesOf, shortFolder, whereTitle } from '../core/where'
import { BRANCH_MIME, useStackEdit } from './stackEdit'
import { useToast } from './Toaster'
import './stack.css'

const FOLD_KEY = 'agentvc.folded'
const DISMISSED_KEY = 'agentvc.dismissedEdits'

/** Failed edits the viewer dismissed (request ids), kept in this browser. */
function savedDismissed(): Set<string> {
  try {
    return new Set(JSON.parse(localStorage.getItem(DISMISSED_KEY) ?? '[]') as string[])
  } catch {
    return new Set()
  }
}

function useDismissed(): [Set<string>, (id: string) => void] {
  const [ids, setIds] = useState(savedDismissed)
  const dismiss = (id: string) =>
    setIds((prev) => {
      const next = new Set(prev).add(id)
      try {
        localStorage.setItem(DISMISSED_KEY, JSON.stringify([...next].slice(-50)))
      } catch {
        // Private window or blocked storage: dismissed for this page only.
      }
      return next
    })
  return [ids, dismiss]
}

function savedFolds(): Set<string> {
  try {
    return new Set(JSON.parse(sessionStorage.getItem(FOLD_KEY) ?? '[]') as string[])
  } catch {
    return new Set()
  }
}

/**
 * A button with a card that explains what it will do, shown on hover and on
 * keyboard focus (a native title is slow, plain and easy to miss).
 */
function HoverCard({ id, title, steps, notes, children }: { id: string; title: string; steps: string[]; notes: string[]; children: ReactNode }) {
  return (
    <span className="sp-hc">
      {children}
      <span className="sp-hc-card" role="tooltip" id={id}>
        <strong className="sp-hc-title">{title}</strong>
        <ol className="sp-hc-steps">
          {steps.map((t) => (
            <li key={t}>{t}</li>
          ))}
        </ol>
        {notes.map((t) => (
          <span key={t} className="sp-hc-note">
            {t}
          </span>
        ))}
      </span>
    </span>
  )
}

/** A branch whose pull request merged: Sync drops it, so the stack leaves it out. */
const merged = (b: WsBranch) => b.pr?.state === 'merged'

export function StackPanel({ tasks, agents }: { tasks: TaskSummary[] | undefined; agents: Agent[] }) {
  const ws = useResource('workspaces', api.workspaces)
  const go = useGo()
  const path = useLocation().pathname
  const needs = agents.filter((a) => a.urgency !== null).length
  // Workspace ids in it are folded (open by default); idle-line ids in it
  // are open (folded by default).
  const [folded, setFolded] = useState<Set<string>>(savedFolds)
  const sel = selectionFromPath(useLocation().pathname)
  const toggle = (id: string) =>
    setFolded((f) => {
      const n = new Set(f)
      if (n.has(id)) n.delete(id)
      else n.add(id)
      try {
        sessionStorage.setItem(FOLD_KEY, JSON.stringify([...n]))
      } catch {
        // The choice just doesn't survive a reload.
      }
      return n
    })

  const list = ws.data && !ws.error ? ws.data.workspaces : []
  const here = ws.data && !ws.error ? thisWorkspace(ws.data) : undefined
  // This editor window first, then workspaces with work going on; the idle
  // ones fold into one line, tools' agent worktrees sit under their folder.
  const laid = arrangeWorkspaces(list, here, agents, sel?.kind === 'branch' ? sel.workspace : undefined)
  const stack = (w: WorkspaceInfo, nested = false) => (
    <WindowStack
      key={w.id}
      w={w}
      mine={w === here}
      nested={nested}
      tries={tries}
      agents={agents}
      open={!folded.has(w.id) || (sel?.kind === 'branch' && sel.workspace === w.id)}
      onToggle={() => toggle(w.id)}
    />
  )
  const placed = (p: Placed) => [
    stack(p.w),
    ...p.tools.map((t) => stack(t, true)),
    p.idleTools.length > 0 && (
      <IdleFold
        key={`${p.w.id}-tools`}
        id={`${p.w.id}-tools`}
        label={toolWords(p.idleTools, 'idle')}
        title="Worktrees a coding tool made for its own agents. `agentvc workspace prune` removes the ones that hold no work."
        items={p.idleTools}
        nested
        open={folded.has(`${p.w.id}-tools`)}
        onToggle={() => toggle(`${p.w.id}-tools`)}
      />
    ),
  ]
  // Agent tries of the task a branch was made from (the "N tries" chip).
  const tries = new Map((tasks ?? []).map((t) => [t.id, t.attempts.total - t.attempts.abandoned]))

  if (ws.error) return <div className="sp sp-empty muted">No workspaces here: {ws.error.message}</div>
  if (!ws.data) return <div className="sp sp-empty muted">Loading…</div>

  return (
    <div className="sp">
      <button
        type="button"
        className={`sp-needs ${needs > 0 ? 'on' : ''} ${path === '/review' ? 'sel' : ''}`}
        onClick={() => go('/review')}
        title="Agents waiting on you: questions, approvals, results to review"
      >
        <span>Needs you</span>
        <span className="sp-needs-n">{needs}</span>
      </button>
      <SpaceHead data={ws.data} count={laid.count} tools={laid.toolCount} />
      {list.length === 0 && (
        <p className="sp-empty muted">
          No workspaces yet. Each git worktree or checkout folder (each editor window) is a workspace with its own stack: run <code>agentvc stack create</code> in one.
        </p>
      )}
      {laid.shown.flatMap(placed)}
      {laid.idle.length > 0 && (
        <IdleFold
          id="idle"
          label={plural(laid.idle.length, 'idle workspace')}
          meta={`no unmerged branches${laid.idle.some((p) => p.idleTools.length) ? ` · ${toolWords(laid.idle.flatMap((p) => p.idleTools))}` : ''}`}
          title="Workspaces with no unmerged branches and no agent at work"
          items={laid.idle.flatMap((p) => [p.w, ...p.idleTools])}
          open={folded.has('idle')}
          onToggle={() => toggle('idle')}
        />
      )}
    </div>
  )
}

/** The space on top of the sidebar: its name, and how many workspaces in how many places. */
function SpaceHead({ data, count, tools }: { data: WorkspaceList; count: number; tools: number }) {
  const sp = data.space_info
  const machines = machinesOf(data).length
  const folders = checkoutsOf(data).length
  const spread = [
    plural(count, 'workspace'),
    folders > 1 ? `${folders} folders` : '',
    tools > 0 ? plural(tools, 'agent worktree') : '',
    machines > 1 ? `${machines} machines` : `on ${data.machine ?? data.workspaces[0]?.machine ?? 'this machine'}`,
  ]
    .filter(Boolean)
    .join(' · ')
  return (
    <div className="sp-space" title={sp ? `Space ${sp.name} (${sp.id})\nKey: ${sp.key}\nEvery workspace in it works on this project without getting in the others' way.` : 'This checkout joins no space: `agentvc space join KEY`'}>
      <div className="sp-h sp-space-label">Space</div>
      <div className="sp-space-name">{sp?.name ?? 'no space'}</div>
      <div className="sp-space-meta">{spread}</div>
    </div>
  )
}

/**
 * Several quiet workspaces as one line ("18 idle workspaces"); open, one
 * short line each that opens its trunk, the place to start work there.
 */
function IdleFold({
  id,
  label,
  meta,
  title,
  items,
  nested = false,
  open,
  onToggle,
}: {
  id: string
  label: string
  meta?: string
  title: string
  items: WorkspaceInfo[]
  nested?: boolean
  open: boolean
  onToggle: () => void
}) {
  const go = useGo()
  return (
    <section className={`sp-idle ${nested ? 'sp-nested' : ''}`} aria-label={label} data-fold={id}>
      <button type="button" className="sp-ws sp-idle-head" onClick={onToggle} aria-expanded={open} title={title}>
        <span className={`sp-caret ${open ? 'open' : ''}`} aria-hidden>
          ▸
        </span>
        <span className="sp-idle-label">{label}</span>
        {meta && <span className="sp-ws-meta">{meta}</span>}
      </button>
      {open && (
        <ul className="sp-idle-list">
          {items.map((w) => (
            <li key={w.id}>
              <button
                type="button"
                className={`sp-idle-row ${w.nested_in && items.some((o) => o.id === w.nested_in) ? 'sp-idle-kid' : ''}`}
                onClick={() => go(branchLink(w.id, w.trunk))}
                title={`${whereTitle(w)}\nOpen ${trunkName(w)} here to start work`}
              >
                <span className="sp-idle-name">{w.name}</span>
                <span className="sp-idle-folder">{shortFolder(folderOf(w))}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

/** One agent under the branch it started from: its state dot and a few words. */
function AgentRow({ a, selected, onOpen }: { a: Agent; selected: boolean; onOpen: () => void }) {
  const st = agentState(a)
  return (
    <div
      role="treeitem"
      aria-selected={selected}
      className={`sp-row sp-agent ${selected ? 'sel' : ''}`}
      onClick={onOpen}
      title={`${a.title}\n${st.label}${a.last_step ? ` · ${a.last_step}` : ''}\n${a.mode === 'resolve' ? 'Resolves the clash of' : a.mode === 'revise' ? 'Revises' : 'New branch on'} ${a.start.branch}`}
    >
      <span className="sp-gutter" aria-hidden />
      <span className="sp-agent-body">
        <span className={`ag-dot ag-${st.tone}`} aria-hidden />
        <span className="sp-agent-title">{a.title}</span>
        <span className={`sp-agent-state ag-text-${st.tone}`}>{st.label}</span>
      </span>
    </div>
  )
}

function WindowStack({
  w,
  mine,
  nested = false,
  tries,
  agents,
  open,
  onToggle,
}: {
  w: WorkspaceInfo
  mine: boolean
  /** A tool's agent worktree, shown under the workspace it came from. */
  nested?: boolean
  agents: Agent[]
  /** Open tries per task, for the "N tries" chip on a branch made from one. */
  tries: Map<number, number>
  open: boolean
  onToggle: () => void
}) {
  const go = useGo()
  const toast = useToast()
  const { refresh } = useLive()
  const { run, busy, submit } = useStackEdit()
  const [dismissed, dismiss] = useDismissed()
  const [drag, setDrag] = useState<string | null>(null)
  const [over, setOver] = useState<string | null>(null)
  const sel = selectionFromPath(useLocation().pathname)
  const live = useMemo(() => w.branches.filter((b) => !merged(b)), [w])
  const gone = w.branches.length - live.length
  const g = useMemo(() => stackGraph({ branches: live }), [live])
  const rows = g.rows
  const readOnly = w.kind === 'remote'
  // In an editor, another folder of this machine opens in its own window (browse.ts).
  const openHere = inEditor && !readOnly && !mine && !!w.this_machine
  const stopped = w.pending !== null || w.branches.some((b) => b.conflicts > 0)
  const ahead = mainAhead(w)
  const sync = needsSync(w)
  const st = windowState(w)
  const hasAgents = agents.some((a) => a.workspace === w.id && a.state !== 'landed' && a.state !== 'discarded')
  // An empty workspace shows just its trunk: the place to start an agent or a first branch.
  const empty = rows.length === 0 && !stopped && gone === 0 && !hasAgents
  const body = open && (!empty || (!readOnly && !!w.base))
  const trunk = trunkName(w)
  const agentsOf = (branch: string) => agentsOn(agents, w.id, branch)
  const extra = rows.map((r) => agentsOf(r.branch.name).length)
  const fromTrunk = agents.filter((a) => a.workspace === w.id && a.start.trunk && a.state !== 'landed' && a.state !== 'discarded')
  const agentRow = (a: Agent) => (
    <AgentRow key={a.id} a={a} selected={sel?.kind === 'agent' && sel.id === a.id} onOpen={() => go(agentLink(a.id))} />
  )
  const queued = w.requests.filter((r) => r.status === 'queued')
  const lastOk = Math.max(0, ...w.requests.filter((r) => r.status === 'applied').map((r) => r.created_at))
  // The latest failed edit, until it is dismissed, a later edit applies or
  // the same edit is tried again, or the branch it named is gone.
  const failed = w.requests
    .filter(
      (r) =>
        r.status === 'failed' &&
        r.op !== 'submit' &&
        r.created_at > lastOk &&
        !dismissed.has(r.id) &&
        (!r.branch || w.branches.some((b) => b.name === r.branch)) &&
        !w.requests.some((o) => o.created_at > r.created_at && o.op === r.op && o.branch === r.branch),
    )
    .slice(0, 1)
  const stoppedAt = w.pending?.branch ?? w.branches.find((b) => b.conflicts > 0)?.name
  // Where uncommitted edits would go: the checked-out branch, else the trunk.
  const currentBranch = w.branches.find((b) => b.current)?.name
  const currentName = currentBranch ?? trunk

  const doSync = () => void run(w, { op: 'sync' }, `Synced ${w.name} with ${trunk}.`, true)
  const restackFirst = w.branches.some((b) => b.needs_restack)
  const doSubmit = async () => {
    const r = await submit(w)
    if (r) toast.ok(r, { undo: false })
  }
  const doUndo = () => void run(w, { op: 'undo' }, 'Undone.')

  const dropOn = (onto: string) => ({
    onDragOver: (e: DragEvent) => {
      if (!drag || readOnly || !canMoveBranch(w, drag, onto)) return
      e.preventDefault()
      e.dataTransfer.dropEffect = 'move'
      setOver(onto)
    },
    onDragLeave: () => setOver((o) => (o === onto ? null : o)),
    onDrop: (e: DragEvent) => {
      e.preventDefault()
      const branch = drag
      setDrag(null)
      setOver(null)
      if (!branch || !canMoveBranch(w, branch, onto)) return
      const name = onto === w.trunk ? trunk : onto
      void run(w, { op: 'move', branch, onto }, `Moved ${branch} onto ${name}.`, true)
    },
  })

  return (
    <section className={`sp-win ${busy ? 'busy' : ''} ${nested ? 'sp-nested' : ''}`} aria-label={`${w.name} stack`}>
      <header className="sp-head">
        <button type="button" className="sp-ws" onClick={onToggle} aria-expanded={open} title={whereTitle(w)}>
          <span className={`sp-caret ${open ? 'open' : ''}`} aria-hidden>
            ▸
          </span>
          <span className="sp-ws-name">{w.name}</span>
          {mine && <span className="sp-here">this window</span>}
          {w.tool && <span className="sp-chip sp-chip-mute">{w.tool} worktree</span>}
          <span className="sp-ws-where" title={whereTitle(w)}>
            <span className="sp-ws-machine">{w.machine} · </span>
            <span className="sp-ws-folder">{shortFolder(folderOf(w))}</span>
          </span>
          <span className="sp-ws-meta">
            {rows.length ? `${rows.length} branch${rows.length === 1 ? '' : 'es'} on ${trunk}` : `no unmerged branches · on ${trunk}`}
            {sync && !stoppedAt && rows.length > 0 && (
              <span className="sp-warn">{ahead > 0 ? ` · ${trunk} +${ahead}, sync` : ' · sync to rebase'}</span>
            )}
          </span>
        </button>
        {!open && st && <span className={`sp-chip sp-chip-${st.tone}`}>{st.label}</span>}
        {openHere && (
          <button
            type="button"
            className="sp-btn sp-btn-ghost sp-open"
            onClick={() => toHost({ type: 'agentvc.browse', ref: `workspace:${w.id}`, folder: w.path })}
            title={`Open ${folderOf(w)} in a new editor window`}
            aria-label={`Open ${w.name} in a new window`}
          >
            <Icon name="folder" size={14} />
          </button>
        )}
        {body && !readOnly && !empty && (
          <span className="sp-tools">
            <HoverCard
              id={`undo-${w.id}`}
              title="Undo"
              steps={[
                'Undo the latest stack change in this workspace: a sync, move, commit, rename or delete, made here or with the CLI.',
                'Click again to walk further back. Undoing an undo redoes it.',
              ]}
              notes={stopped ? ['Finish or abort the stopped clash first.'] : []}
            >
              <button type="button" className="sp-btn sp-btn-ghost" disabled={busy || stopped} onClick={doUndo} aria-label={`Undo in ${w.name}`} aria-describedby={`undo-${w.id}`}>
                ↶
              </button>
            </HoverCard>
            <HoverCard
              id={`sync-${w.id}`}
              {...syncPlan(w)}
              notes={stopped ? [`Sync is off while ${stoppedAt ?? 'a branch'} is stopped on a clash. Resolve or abort it first.`] : syncPlan(w).notes}
            >
              <button type="button" className={`sp-btn ${sync && !stopped ? 'sp-btn-pri' : ''}`} disabled={busy || stopped} onClick={doSync} aria-describedby={`sync-${w.id}`}>
                Sync
              </button>
            </HoverCard>
          </span>
        )}
      </header>
      {body && (
        <>

      {stoppedAt ? (
        <div className="sp-banner sp-banner-bad">
          <span>
            Stopped at <b>{stoppedAt}</b>: a file changed on both sides
          </span>
          <button type="button" className="sp-btn" onClick={() => go(branchLink(w.id, stoppedAt))}>
            Resolve
          </button>
        </div>
      ) : null}
      {w.state === 'agent_running' && <div className="sp-note">An agent is working here; changes wait until it stops.</div>}
      {!readOnly && !stoppedAt && (w.uncommitted_count ?? 0) > 0 && (
        <div className="sp-banner sp-banner-edit">
          <span title={(w.uncommitted ?? []).join('\n')}>
            {plural(w.uncommitted_count ?? 0, 'uncommitted file')}
            {currentName ? ` on ${currentName}` : ''}
          </span>
          <button type="button" className="sp-btn sp-btn-pri" onClick={() => go(`${branchLink(w.id, currentBranch ?? w.trunk)}#ship`)}>
            Commit
          </button>
        </div>
      )}

      <div className="sp-rows" role="tree" aria-label={`${w.name} branches`} style={{ ['--gutter' as string]: `${g.lanes * LANE}px` }}>

        {rows.map(({ branch: b }) => [
          <BranchRow
            key={b.name}
            b={b}
            tries={b.task !== null ? (tries.get(b.task) ?? 0) : 0}
            onTries={() => b.task !== null && go(taskLink(b.task))}
            movable={!readOnly && !stopped}
            selected={sel?.kind === 'branch' && sel.workspace === w.id && sel.name === b.name}
            dragging={drag === b.name}
            over={over === b.name}
            drop={dropOn(b.name)}
            onDragStart={(e) => {
              e.dataTransfer.effectAllowed = 'move'
              e.dataTransfer.setData('text/plain', b.name)
              e.dataTransfer.setData(BRANCH_MIME, JSON.stringify({ workspace: w.id, branch: b.name }))
              setDrag(b.name)
            }}
            onDragEnd={() => {
              setDrag(null)
              setOver(null)
            }}
            onOpen={() => go(branchLink(w.id, b.name))}
            onComments={() => go(`${branchLink(w.id, b.name)}#comments`)}
            onCheckout={() => !b.current && !readOnly && void run(w, { op: 'checkout', branch: b.name }, `Checked out ${b.name}.`)}
          />,
          ...agentsOf(b.name).map(agentRow),
        ])}
        {(rows.length > 0 || w.base) && (
          <div
            className={`sp-row sp-trunk ${over === w.trunk ? 'drop' : ''} ${sel?.kind === 'branch' && sel.workspace === w.id && sel.name === w.trunk ? 'sel' : ''}`}
            {...dropOn(w.trunk)}
            onClick={() => go(branchLink(w.id, w.trunk))}
            title={`${w.base ? `${w.base_ref} · ${shortSha(w.base)}` : w.base_ref}\nStart an agent or a new branch from ${trunk}`}
          >
            <span className="sp-gutter" aria-hidden />
            <span className="sp-name">{trunk}</span>
            {empty && <span className="sp-start">+ Start work</span>}
          </div>
        )}
        {(rows.length > 0 || w.base) && fromTrunk.map(agentRow)}
        {(rows.length > 0 || w.base) && <StackLines g={g} rowH={28} extra={extra} dot={(i) => `${rows[i]!.branch.current ? 'cur' : ''} ${rows[i]!.branch.conflicts > 0 ? 'bad' : ''}`} />}
      </div>

      {gone > 0 && <div className="sp-note">{`${gone} merged branch${gone === 1 ? '' : 'es'} hidden. Sync drops ${gone === 1 ? 'it' : 'them'}.`}</div>}
      {!readOnly && rows.length > 0 && (
        <div className="sp-foot">
          <button
            type="button"
            className="sp-btn sp-btn-pri"
            disabled={busy || stopped || restackFirst}
            onClick={() => void doSubmit()}
            title={restackFirst ? 'Sync first: some branches are not on their parent yet' : 'Push every branch and open or update one pull request per branch'}
          >
            Submit stack
          </button>
        </div>
      )}

      {queued.map((r) => (
        <div key={r.id} className="sp-note">
          Waiting for the agent: {r.op} {r.branch ?? ''}
          {r.onto ? ` onto ${r.onto}` : ''}.{' '}
          <button type="button" className="linkish" onClick={() => void api.cancelRequest(r.id).then(refresh, (e: unknown) => toast.error(e))}>
            Cancel
          </button>
        </div>
      ))}
      {!stoppedAt &&
        failed.map((r) => (
          <div key={r.id} className="sp-note sp-note-bad" title={r.reason ?? r.code}>
            {r.op} {r.branch ?? ''} failed: {r.code === 'conflict' ? 'a file changed on both sides' : (r.reason ?? r.code)}{' '}
            <button type="button" className="linkish" onClick={() => dismiss(r.id)} title="Hide this message">
              Dismiss
            </button>
          </div>
        ))}
        </>
      )}
    </section>
  )
}

function BranchRow({
  b,
  tries,
  onTries,
  movable,
  selected,
  dragging,
  over,
  drop,
  onDragStart,
  onDragEnd,
  onOpen,
  onComments,
  onCheckout,
}: {
  b: WsBranch
  /** Agent tries for the task this branch was made from; a chip when there are several. */
  tries: number
  onTries: () => void
  movable: boolean
  selected: boolean
  dragging: boolean
  over: boolean
  drop: Record<string, unknown>
  onDragStart: (e: DragEvent) => void
  onDragEnd: () => void
  onOpen: () => void
  /** Open the branch at its review comments. */
  onComments: () => void
  onCheckout: () => void
}) {
  const pr = b.pr ? prWords(b.pr.state, b.pr.status) : null
  return (
    <div
      role="treeitem"
      aria-selected={selected}
      className={`sp-row ${b.current ? 'cur' : ''} ${selected ? 'sel' : ''} ${dragging ? 'dragging' : ''} ${over ? 'drop' : ''}`}
      draggable={movable}
      onDragStart={onDragStart}
      onDragEnd={onDragEnd}
      onClick={onOpen}
      onDoubleClick={onCheckout}
      {...drop}
      title={`${b.name} · ${plural(b.commits, 'commit')} on ${b.parent}\nClick to open · double-click to check out · drag onto a branch or main to move`}
    >
      <span className="sp-gutter" aria-hidden />
      <span className="sp-name">
        {b.name}
        {b.current && <span className="sp-sub">you're here</span>}
      </span>
      <span className="sp-chips">
        {b.status === 'running' && <span className="sp-chip sp-chip-run">agent</span>}
        {tries > 1 && (
          <button
            type="button"
            className="sp-chip sp-chip-pr sp-chip-btn"
            title="Compare the agent tries for this branch"
            onClick={(e) => {
              e.stopPropagation()
              onTries()
            }}
          >
            {tries} tries
          </button>
        )}
        {b.conflicts > 0 && <span className="sp-chip sp-chip-bad">clash</span>}
        {(b.comments ?? 0) > 0 && (
          <button
            type="button"
            className="sp-chip sp-chip-warn sp-chip-btn"
            title={`${b.comments} open review comment${b.comments === 1 ? '' : 's'}: show them`}
            onClick={(e) => {
              e.stopPropagation()
              onComments()
            }}
          >
            <Icon name="comment" size={11} className="sp-chip-icon" /> {b.comments}
          </button>
        )}
        {b.parent_kind === 'other_window' && <span className="sp-chip sp-chip-mute">on {b.parent_workspace ?? 'another window'}</span>}
        {b.pr && (
          <PrChip
            url={b.pr.url}
            className={`sp-chip sp-chip-${pr?.tone === 'ok' || pr?.tone === 'win' ? 'ok' : pr?.tone === 'bad' ? 'bad' : 'pr'}`}
            title={`PR #${b.pr.number}${pr ? `: ${pr.label}` : ''}`}
          >
            #{b.pr.number}
            {pr ? ` ${pr.short}` : ''}
          </PrChip>
        )}
      </span>
    </div>
  )
}

/**
 * A branch's PR number: opens the PR on GitHub (in the system browser inside
 * an editor) without also opening the branch row it sits on.
 */
export function PrChip({ url, className, title, children }: { url?: string; className: string; title: string; children: ReactNode }) {
  if (!url) return <span className={className} title={title}>{children}</span>
  const open = (e: SyntheticEvent) => {
    e.preventDefault()
    e.stopPropagation()
    openExternal(url)
  }
  return (
    <span
      role="link"
      tabIndex={0}
      className={`${className} sp-chip-btn`}
      title={`${title} (open on GitHub)`}
      onClick={open}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') open(e)
      }}
    >
      {children}
    </span>
  )
}
