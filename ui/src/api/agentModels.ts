// The models each runner's tool offers (GET /api/agent-models), shared by
// every picker on the page: one fetch, then followed live while the daemon
// asks the tools in the background.

import { useSyncExternalStore } from 'react'
import { api } from './client'
import { onAgentModelsChanged } from './live'
import type { AgentModels } from './types'

interface Snapshot {
  data?: AgentModels
  /** The last fetch failed (the daemon is down or too old to have the endpoint). */
  failed: boolean
  /** Refreshes this page asked for that have not answered yet. */
  asking: number
}

/** How often to look again while the daemon is still asking a tool, in case the live event is missed. */
const POLL_MS = 1500
/** A page opened later than this after the last fetch fetches again. */
const STALE_MS = 30_000

let snap: Snapshot = { failed: false, asking: 0 }
let loadedAt = 0
let poll: number | undefined
let unlisten: (() => void) | null = null
const listeners = new Set<() => void>()

function set(patch: Partial<Snapshot>) {
  snap = { ...snap, ...patch }
  listeners.forEach((l) => l())
}

/** Whether the daemon is still asking some tool for its models. */
export function stillAsking(d: AgentModels | undefined): boolean {
  if (!d) return false
  return !!d.refreshing || Object.values(d.tools).some((c) => !!c && (!!c.refreshing || c.status === 'asking'))
}

/** When the oldest list that a tool did give was asked, in seconds; tools not installed or never asked don't count. */
export function oldestFetch(d: AgentModels | undefined): number | undefined {
  const times = Object.values(d?.tools ?? {})
    .filter((c) => !!c && (c.status ?? 'ok') === 'ok' && c.fetched_at > 0)
    .map((c) => c!.fetched_at)
  return times.length ? Math.min(...times) : undefined
}

/** Look again in a moment while something is still being asked and someone is looking. */
function follow() {
  window.clearTimeout(poll)
  if (listeners.size && stillAsking(snap.data)) poll = window.setTimeout(() => load(), POLL_MS)
}

function load(refresh = false) {
  window.clearTimeout(poll)
  if (refresh) set({ asking: snap.asking + 1 })
  const done = (patch: Partial<Snapshot>) => set({ ...patch, asking: Math.max(0, snap.asking - (refresh ? 1 : 0)) })
  api.agentModels(refresh).then(
    (data) => {
      loadedAt = Date.now()
      done({ data, failed: false })
      follow()
    },
    () => done({ failed: true }),
  )
}

function subscribe(l: () => void) {
  listeners.add(l)
  if (listeners.size === 1) {
    unlisten = onAgentModelsChanged((why) => {
      // A reconnect only matters when an answer may have been missed.
      if (why === 'changed' || snap.failed || stillAsking(snap.data)) load()
    })
    if (!snap.data || Date.now() - loadedAt > STALE_MS) load()
    else follow()
  }
  return () => {
    listeners.delete(l)
    if (!listeners.size) {
      unlisten?.()
      unlisten = null
      window.clearTimeout(poll)
    }
  }
}

export interface ToolCatalogs {
  /** Each runner's catalog; undefined until the first answer. */
  catalogs: AgentModels['tools'] | undefined
  /** The daemon answered at least once. */
  loaded: boolean
  /** The last fetch failed: menus fall back to the lists built in. */
  failed: boolean
  /** Some tool is being asked right now. */
  refreshing: boolean
  /** Ask every tool again (`?refresh=1`), then follow the answers. */
  refresh: () => void
  /** The oldest list's time, in seconds since the epoch. */
  fetchedAt?: number
}

const refresh = () => load(true)

/** The tools' model lists, the same for every component on the page. */
export function useToolCatalogs(): ToolCatalogs {
  const s = useSyncExternalStore(subscribe, () => snap)
  return {
    catalogs: s.data?.tools,
    loaded: !!s.data,
    failed: s.failed,
    refreshing: s.asking > 0 || stillAsking(s.data),
    refresh,
    fetchedAt: oldestFetch(s.data),
  }
}
