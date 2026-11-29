// What it did between two messages, inside the conversation under "Worked
// for 21s": every step, one line each, that opens to the whole thing: the full command (paths inside its worktree shortened), what
// it printed and whether it failed, the file it read or wrote, and the files
// a command mentions, to open in the editor or browse.

import { useState } from 'react'
import { Link } from 'react-router'
import { api } from '../api/client'
import type { Agent, AgentStep, AgentToolCall } from '../api/types'
import { codeLink } from '../core/links'
import { joinPath, openInEditor } from '../core/editor'
import { CodeBlock, Markdown } from './Markdown'
import { Icon } from './Icon'
import { mentionedFiles, shortenPaths } from '../core/steps'
import { PLAN_TOOLS } from '../core/plan'

const SHOWN = 200

const str = (v: unknown) => (typeof v === 'string' ? v : undefined)

const extOf = (p: string) => (p.includes('.') ? (p.split('.').pop() ?? '').toLowerCase() : '')

/** Open in the editor (the worktree on this machine) and browse it in the Code tab. */
function FileActions({ a, path }: { a: Agent; path: string }) {
  const rel = shortenPaths(path, a.worktree)
  const abs = rel.startsWith('/') ? rel : joinPath(a.worktree, rel)
  const here = a.state !== 'landed' && a.state !== 'discarded'
  return (
    <span className="st-file">
      <span className="mono">{rel}</span>
      {here && (
        <button type="button" className="st-link" onClick={() => openInEditor(abs)} title="Open the agent's copy of this file in your editor">
          Open
        </button>
      )}
      {!rel.startsWith('/') && (
        <Link className="st-link" to={codeLink(`agent:${a.id}`, rel)} title="Browse it in the agent's worktree">
          Browse
        </Link>
      )}
    </span>
  )
}

/** A tool's output: its tail first in view, red when it failed. */
function Output({ step, onMore, busy }: { step: AgentStep; onMore?: () => void; busy: boolean }) {
  const lines = step.text.split('\n').length
  return (
    <div className="st-out-box">
      <div className="st-label">
        {step.error ? <span className="st-bad">Failed</span> : 'Output'}
        <span className="muted"> · {lines === 1 && !step.text ? 'nothing printed' : `${lines} lines`}</span>
        {step.cut && onMore && (
          <button type="button" className="st-link" disabled={busy} onClick={onMore}>
            {busy ? 'Loading…' : 'Show all'}
          </button>
        )}
      </div>
      {step.text && <pre className={`st-out ${step.error ? 'st-out-bad' : ''}`}>{step.text}</pre>}
    </div>
  )
}

function Detail({ a, step, output }: { a: Agent; step: AgentStep; output?: AgentStep }) {
  const [full, setFull] = useState<AgentToolCall | null>(null)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const call = full?.call ?? step
  const out = full?.output ?? output
  const more = async () => {
    if (!step.id) return
    setBusy(true)
    try {
      setFull(await api.agentTool(a.id, step.id))
    } catch (e) {
      setErr(String(e))
    } finally {
      setBusy(false)
    }
  }
  if (step.kind !== 'tool') {
    return (
      <div className="st-detail">
        <Markdown text={shortenPaths(step.text, a.worktree)} />
      </div>
    )
  }
  const input = call.input ?? {}
  const tool = call.tool ?? ''
  const file = str(input.file_path) ?? str(input.notebook_path)
  const command = str(input.command)
  const cmd = command ? shortenPaths(command, a.worktree) : undefined
  const files = cmd ? mentionedFiles(cmd) : []
  let body
  if (cmd !== undefined) body = <CodeBlock code={cmd} lang="bash" />
  else if (tool === 'Write' && str(input.content) !== undefined) body = <CodeBlock code={str(input.content)!} lang={extOf(file ?? '')} />
  else if ((tool === 'Edit' || tool === 'MultiEdit') && (input.old_string !== undefined || Array.isArray(input.edits))) {
    const edits = Array.isArray(input.edits) ? (input.edits as Record<string, unknown>[]) : [input]
    const diff = edits
      .map((e) => [...(str(e.old_string) ?? '').split('\n').map((l) => `- ${l}`), ...(str(e.new_string) ?? '').split('\n').map((l) => `+ ${l}`)].join('\n'))
      .join('\n…\n')
    body = <CodeBlock code={diff} lang="diff" />
  } else if (tool !== 'Read' && Object.keys(input).length > 0) {
    const shown = Object.fromEntries(Object.entries(input).filter(([k]) => k !== 'file_path' && k !== 'description'))
    if (Object.keys(shown).length) body = <CodeBlock code={shortenPaths(JSON.stringify(shown, null, 2), a.worktree)} lang="json" />
  }
  return (
    <div className="st-detail">
      {str(input.description) && <p className="muted st-desc">{str(input.description)}</p>}
      {file && (
        <div className="st-files">
          <FileActions a={a} path={file} />
        </div>
      )}
      {body}
      {call.cut && !full && !out?.cut && (
        <button type="button" className="st-link" disabled={busy} onClick={() => void more()}>
          {busy ? 'Loading…' : 'Show the whole command'}
        </button>
      )}
      {files.length > 0 && (
        <div className="st-files">
          <span className="st-label">Files</span>
          {files.map((f) => (
            <FileActions key={f} a={a} path={f} />
          ))}
        </div>
      )}
      {out ? <Output step={out} onMore={!full ? () => void more() : undefined} busy={busy} /> : <p className="muted">No output yet.</p>}
      {err && <p className="ag-err">{err}</p>}
    </div>
  )
}

/** Steps worth a line of their own; outputs open under their call. */
const listed = (s: AgentStep) => s.kind !== 'you' && s.kind !== 'output' && s.kind !== 'result' && !(s.kind === 'tool' && s.tool && PLAN_TOOLS.has(s.tool))

/** A thought's first line, and how long it took (from the step before). */
function thoughtLine(steps: AgentStep[], i: number): string {
  const s = steps[i]!
  const prev = steps[i - 1]
  const secs = prev ? Math.max(0, s.at - prev.at) : 0
  return `Thought${secs > 0 ? ` ${secs}s` : ''}`
}

/** Its steps, thoughts as "Thought 7s"; the last few hundred of a long turn, the rest a click away. */
export function AgentSteps({ a, steps }: { a: Agent; steps: AgentStep[] }) {
  const [all, setAll] = useState(false)
  const [open, setOpen] = useState<Set<number>>(new Set())
  const outputs = new Map<string, AgentStep>()
  for (const s of steps) if (s.kind === 'output' && s.id) outputs.set(s.id, s)
  const rows = steps.map((s, i) => ({ s, i })).filter(({ s }) => listed(s))
  const shown = all ? rows : rows.slice(-SHOWN)
  if (rows.length === 0) return <p className="muted">Nothing yet.</p>
  const toggle = (i: number) =>
    setOpen((o) => {
      const n = new Set(o)
      if (n.has(i)) n.delete(i)
      else n.add(i)
      return n
    })
  return (
    <>
      {rows.length > shown.length && (
        <button type="button" className="btn btn-ghost ag-more" onClick={() => setAll(true)}>
          Show the {rows.length - shown.length} earlier steps
        </button>
      )}
      <ol className="ag-steps">
        {shown.map(({ s, i }) => {
          const out = s.id ? outputs.get(s.id) : undefined
          const first = shortenPaths(s.text, a.worktree).split('\n').find((l) => l.trim()) ?? ''
          const line = s.kind === 'thinking' ? thoughtLine(steps, i) : first
          const opens = s.kind === 'tool' || (s.kind === 'thinking' ? s.text.trim() !== '' : s.text.includes('\n') || s.text.length > 100)
          const isOpen = open.has(i)
          return (
            <li key={i} className={isOpen ? 'st-open' : undefined} title={new Date(s.at * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })}>
              <div className="st-main">
                <button type="button" className="st-row" disabled={!opens} aria-expanded={opens ? isOpen : undefined} onClick={() => toggle(i)}>
                  {opens && <Icon name="chevron" size={11} className="st-caret" />}
                  <span className={`ag-step ag-step-${s.kind}`}>
                    {s.kind === 'tool' && s.tool && line.startsWith(s.tool) ? (
                      <>
                        <b className="st-tool">{s.tool}</b>
                        {line.slice(s.tool.length)}
                      </>
                    ) : (
                      line
                    )}
                  </span>
                  {out?.error && <span className="st-bad st-flag">failed</span>}
                </button>
                {isOpen && <Detail a={a} step={s} output={out} />}
              </div>
            </li>
          )
        })}
      </ol>
    </>
  )
}
