// Swarms in plain words, and who talks to whom for the graph.

import type { SwarmAgent, SwarmPost, SwarmTask, SwarmTaskState, Swarm } from '../api/types'

export const swarmLink = (id: string, tab?: string) => `/swarm/${encodeURIComponent(id)}${tab && tab !== 'board' ? `?tab=${tab}` : ''}`

/** `human:ana` is mentioned as `ana`. */
export const handle = (name: string) => name.replace(/^human:/, '')

export const TASK_WORDS: Record<SwarmTaskState, string> = {
  proposed: 'Proposed',
  open: 'To do',
  working: 'Working',
  review: 'In review',
  merged: 'Merged',
  dropped: 'Dropped',
}

/** The chip tone of a task's state (see `ag-chip-*`). */
export const TASK_TONE: Record<SwarmTaskState, string> = {
  proposed: 'ask',
  open: 'mute',
  working: 'run',
  review: 'ask',
  merged: 'ok',
  dropped: 'mute',
}

export const ROLE_WORDS: Record<SwarmAgent['role'], string> = {
  coordinator: 'coordinator',
  worker: 'worker',
  verifier: 'verifier',
}

/** A steady colour per name, readable on light and dark. */
export function hue(name: string): number {
  let h = 0
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) >>> 0
  return (h * 137) % 360
}

/** Text split at the @names it mentions. */
export function mentionParts(text: string, to: string[]): { text: string; mention: boolean }[] {
  const out: { text: string; mention: boolean }[] = []
  let last = 0
  for (const m of text.matchAll(/(?<![A-Za-z0-9])@([A-Za-z0-9-]+)/g)) {
    const name = m[1]!.toLowerCase().replace(/-+$/, '')
    // `@fix` also names the group fix-1, fix-2, ...
    if (!to.some((t) => t === name || t.replace(/-\d+$/, '') === name)) continue
    if (m.index > last) out.push({ text: text.slice(last, m.index), mention: false })
    out.push({ text: text.slice(m.index, m.index + name.length + 1), mention: true })
    last = m.index + name.length + 1
  }
  if (last < text.length) out.push({ text: text.slice(last), mention: false })
  return out
}

/** Whoever wrote a post, as it is mentioned. */
export const writer = (p: SwarmPost) => p.agent ?? handle(p.by)

export interface Talk {
  from: string
  to: string
  count: number
}

/** Who mentioned whom, and how often. Notes to everyone draw no line. */
export function talks(feed: SwarmPost[]): Talk[] {
  const all = new Map<string, Talk>()
  for (const p of feed) {
    if (p.kind !== 'posted') continue
    const from = writer(p)
    for (const to of p.to) {
      if (to === 'all' || to === from) continue
      const key = `${from}>${to}`
      const t = all.get(key)
      if (t) t.count++
      else all.set(key, { from, to, count: 1 })
    }
  }
  return [...all.values()]
}

export interface GraphNode {
  /** As it is mentioned. */
  name: string
  person: boolean
  agent?: SwarmAgent
  task?: SwarmTask
  x: number
  y: number
}

export const NODE = { w: 168, h: 52 }
const GAP = { x: 28, y: 64 }

/** One row per person: they come first, their agents after. */
export function layout(s: Swarm, perRow: number): { nodes: GraphNode[]; width: number; height: number } {
  const nodes: GraphNode[] = []
  let row = 0
  let widest = 1
  const seen = new Set<string>()
  for (const m of s.members) {
    const name = handle(m.name)
    // The same person on two machines is mentioned by one name.
    if (seen.has(name)) continue
    seen.add(name)
    const theirs = s.agents.filter((a) => handle(a.owner.name) === name)
    nodes.push({ name, person: true, x: 0, y: row })
    theirs.forEach((a, i) => {
      const col = 1 + (i % perRow)
      widest = Math.max(widest, col + 1)
      nodes.push({ name: a.name, person: false, agent: a, task: s.tasks.find((t) => t.id === a.task), x: col, y: row + Math.floor(i / perRow) })
    })
    row += Math.max(1, Math.ceil(theirs.length / perRow))
  }
  return {
    nodes: nodes.map((n) => ({ ...n, x: n.x * (NODE.w + GAP.x) + 8, y: n.y * (NODE.h + GAP.y) + 30 })),
    width: widest * (NODE.w + GAP.x) - GAP.x + 16,
    height: row * (NODE.h + GAP.y) - GAP.y + 60,
  }
}
