// An agent's plan, as its own to-do list: Claude Code's TodoWrite (or its
// newer TaskCreate / TaskUpdate tools) and Codex's update_plan, read from the
// steps it took. The latest list wins, like the checklist those tools show.

import type { AgentStep } from '../api/types'

export type PlanStatus = 'pending' | 'in_progress' | 'completed'

export interface PlanItem {
  text: string
  status: PlanStatus
  /** What it is doing now, when the tool says (`activeForm`). */
  active?: string
}

const status = (v: unknown): PlanStatus => {
  const s = typeof v === 'string' ? v.toLowerCase() : ''
  if (s === 'completed' || s === 'done' || s === 'complete') return 'completed'
  if (s === 'in_progress' || s === 'in-progress' || s === 'active' || s === 'running') return 'in_progress'
  return 'pending'
}

const str = (v: unknown) => (typeof v === 'string' && v.trim() ? v.trim() : undefined)

/** The plan in `steps`, or null when the agent never wrote one. */
/** Tools that only update its plan: the plan above the reply box shows them, so its steps leave them out. */
export const PLAN_TOOLS = new Set(['TodoWrite', 'update_plan', 'TaskCreate', 'TaskUpdate'])

export function planOf(steps: AgentStep[]): PlanItem[] | null {
  let plan: PlanItem[] | null = null
  // TaskCreate / TaskUpdate keep a list by id.
  const tasks = new Map<string, PlanItem>()
  const outputs = new Map<string, string>()
  for (const s of steps) if (s.kind === 'output' && s.id) outputs.set(s.id, s.text)
  for (const s of steps) {
    if (s.kind !== 'tool' || !s.input) continue
    const input = s.input
    if (s.tool === 'TodoWrite' && Array.isArray(input.todos)) {
      plan = (input.todos as Record<string, unknown>[])
        .map((t) => ({ text: str(t.content) ?? str(t.subject) ?? '', status: status(t.status), active: str(t.activeForm) }))
        .filter((t) => t.text)
      tasks.clear()
    } else if (s.tool === 'update_plan' && Array.isArray(input.plan)) {
      plan = (input.plan as Record<string, unknown>[]).map((t) => ({ text: str(t.step) ?? '', status: status(t.status) })).filter((t) => t.text)
      tasks.clear()
    } else if (s.tool === 'TaskCreate') {
      const text = str(input.subject) ?? str(input.description)
      if (!text) continue
      // "Task #3 created successfully: …"; else count.
      const out = s.id ? outputs.get(s.id) : undefined
      const id = out?.match(/#(\d+)/)?.[1] ?? String(tasks.size + 1)
      tasks.set(id, { text, status: 'pending', active: str(input.activeForm) })
      plan = [...tasks.values()]
    } else if (s.tool === 'TaskUpdate') {
      const id = str(input.taskId) ?? (typeof input.taskId === 'number' ? String(input.taskId) : undefined)
      const t = id ? tasks.get(id) : undefined
      if (!t) continue
      if (input.status === 'deleted') tasks.delete(id!)
      else {
        if (input.status) t.status = status(input.status)
        t.text = str(input.subject) ?? t.text
        t.active = str(input.activeForm) ?? t.active
      }
      plan = [...tasks.values()]
    }
  }
  return plan && plan.length ? plan : null
}
