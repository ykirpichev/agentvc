// The conversation as Codex and Cursor show it: your messages and its
// replies, and between them what it did to get there ("Worked for 21s"),
// folded. Built from the agent's messages (kept for good) and its steps
// (the last few hundred), matched in order.

import type { Agent, AgentStep } from '../api/types'

type Message = Agent['messages'][number]

export type TimelineItem =
  | { kind: 'message'; m: Message; index: number }
  /** What it did between two messages, from `start` to `end` (seconds since the epoch). */
  | { kind: 'work'; steps: AgentStep[]; start: number; end: number; open: boolean }

const WORK_KINDS = new Set<AgentStep['kind']>(['tool', 'output', 'thinking', 'text', 'line', 'check', 'question'])

/** Each message, with the steps between it and the one before as a work item. */
export function timeline(messages: Message[], steps: AgentStep[], working: boolean): TimelineItem[] {
  const out: TimelineItem[] = []
  let mi = 0
  const first = steps[0]?.at
  // Messages from before the steps we have: as they are.
  if (first !== undefined) while (mi < messages.length && messages[mi]!.at < first) out.push({ kind: 'message', m: messages[mi]!, index: mi++ })
  else {
    messages.forEach((m, index) => out.push({ kind: 'message', m, index }))
    return out
  }
  let work: AgentStep[] = []
  let since: number | null = out.length ? out[out.length - 1]!.kind === 'message' ? (out[out.length - 1] as { m: Message }).m.at : null : null
  const flush = (end: number) => {
    if (work.some((s) => s.kind !== 'line')) {
      const start = since ?? work[0]!.at
      out.push({ kind: 'work', steps: work, start, end: Math.max(end, start), open: false })
    }
    work = []
  }
  const emit = (j: number) => {
    // Messages it skipped (no step for them) come first.
    while (mi <= j) {
      const m = messages[mi]!
      flush(m.at)
      out.push({ kind: 'message', m, index: mi++ })
      since = m.at
    }
  }
  // Its replies show as messages; the same text as a step would show it twice.
  const replies = new Set(messages.filter((m) => m.from === 'agent').map((m) => m.text.trim()))
  for (const s of steps) {
    if (s.kind === 'you' || s.kind === 'reviewer') {
      const j = messages.findIndex((m, k) => k >= mi && m.from === s.kind)
      if (j >= 0) emit(j)
      continue
    }
    if (s.kind === 'text' || s.kind === 'result') {
      const next = messages[mi]
      if (next && next.from === 'agent' && next.text.trim() === s.text.trim()) {
        emit(mi)
        continue
      }
      // The result repeats its last reply.
      if (s.kind === 'result') continue
    }
    if (s.kind === 'text' || s.kind === 'line') {
      const t = s.text.trim()
      const prev = work[work.length - 1]
      if (replies.has(t) || (prev && prev.kind === s.kind && prev.text.trim() === t)) continue
    }
    if (WORK_KINDS.has(s.kind)) work.push(s)
  }
  const last = steps[steps.length - 1]!.at
  flush(working ? Math.max(last, Math.floor(Date.now() / 1000)) : last)
  // Working: what it does now stays open.
  const tail = out[out.length - 1]
  if (working && tail?.kind === 'work') tail.open = true
  while (mi < messages.length) out.push({ kind: 'message', m: messages[mi]!, index: mi++ })
  return out
}

/** How long each thought took: from the step before it to it. */
export function thoughtSeconds(steps: AgentStep[], i: number): number {
  const prev = steps[i - 1]
  return prev ? Math.max(0, steps[i]!.at - prev.at) : 0
}
