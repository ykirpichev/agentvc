// Files a reviewer has marked as viewed, per branch or agent, kept in this browser. A
// mark names the change it was made on (`old..new` blob ids), so it holds when
// the branch is only restacked, and goes away when the file's change does.

import { useCallback, useState } from 'react'

const KEY = 'agentvc.viewed'
/** Branches remembered; the ones marked longest ago go first. */
const KEEP = 100

type Marks = Record<string, string>

function readAll(): Record<string, Marks> {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(KEY) ?? '{}')
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, Marks>) : {}
  } catch {
    return {}
  }
}

function write(target: string, marks: Marks) {
  const all = readAll()
  delete all[target]
  if (Object.keys(marks).length > 0) all[target] = marks
  try {
    localStorage.setItem(KEY, JSON.stringify(Object.fromEntries(Object.entries(all).slice(-KEEP))))
  } catch {
    // Private mode or a full store: the marks last until the page closes.
  }
}

interface Viewable {
  path: string
  change?: string
}

/** Whether a file of `target` is marked viewed, and how to mark it. */
export function useViewed(target: string): { isViewed: (f: Viewable) => boolean; mark: (f: Viewable, on: boolean) => void } {
  const [state, setState] = useState(() => ({ target, marks: readAll()[target] ?? {} }))
  const marks = state.target === target ? state.marks : (readAll()[target] ?? {})
  const mark = useCallback(
    (f: Viewable, on: boolean) => {
      const next = { ...(readAll()[target] ?? {}) }
      if (on && f.change) next[f.path] = f.change
      else delete next[f.path]
      write(target, next)
      setState({ target, marks: next })
    },
    [target],
  )
  return { isViewed: (f) => !!f.change && marks[f.path] === f.change, mark }
}
