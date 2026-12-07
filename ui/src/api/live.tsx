import { createContext, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import type { DaemonEvent } from './types'
import { apiUrl } from '../core/base'

export type Connection = 'connecting' | 'live' | 'offline'

export interface ReceivedEvent {
  seq: number
  at: number
  event: Exclude<DaemonEvent, { type: 'hello' } | { type: 'resync' } | { type: 'agent_text' } | { type: 'agent_models_changed' }>
}

interface LiveState {
  connection: Connection
  /** Bumped on every change in the space; data hooks refetch when it moves. */
  revision: number
  /** Newest first, capped. */
  recent: ReceivedEvent[]
  /** Refetch everything now, e.g. right after this client wrote. */
  refresh: () => void
}

const LiveContext = createContext<LiveState>({
  connection: 'connecting',
  revision: 0,
  recent: [],
  refresh: () => {},
})

const MAX_RECENT = 200

// The replies agents are writing, as they stream in (`agent_text`). Kept
// out of `revision` on purpose: a word arriving must not refetch the page.
const streaming = new Map<string, string>()
const listeners = new Set<() => void>()
function setStreaming(agent: string, text: string) {
  if (streaming.get(agent) === text) return
  // '' stays: "nothing streaming now" overrides a fetched, older live_text.
  streaming.set(agent, text)
  listeners.forEach((l) => l())
}
const subscribe = (l: () => void) => {
  listeners.add(l)
  return () => {
    listeners.delete(l)
  }
}

/** The reply agent `id` is writing now, as streamed over the event socket; `undefined` before any arrived. */
// eslint-disable-next-line react-refresh/only-export-components
export function useStreamingText(id: string): string | undefined {
  return useSyncExternalStore(subscribe, () => streaming.get(id))
}

// Told when the tools' model lists changed (`agent_models_changed`), and on
// every (re)connect in case one was missed. Kept out of `revision` too: the
// lists are not part of the space.
const modelListeners = new Set<(why: 'changed' | 'connected') => void>()
const modelsChanged = (why: 'changed' | 'connected') => modelListeners.forEach((l) => l(why))

/** Call `l` when the daemon says the tools' model lists changed, or the socket (re)connected; returns the unsubscribe. */
// eslint-disable-next-line react-refresh/only-export-components
export function onAgentModelsChanged(l: (why: 'changed' | 'connected') => void): () => void {
  modelListeners.add(l)
  return () => {
    modelListeners.delete(l)
  }
}

/** Keeps one WebSocket to `/api/events` open, reconnecting with backoff. */
export function LiveProvider({ children }: { children: ReactNode }) {
  const [connection, setConnection] = useState<Connection>('connecting')
  const [revision, setRevision] = useState(0)
  const [recent, setRecent] = useState<ReceivedEvent[]>([])
  const seq = useRef(0)

  useEffect(() => {
    let socket: WebSocket | null = null
    let retry: number | undefined
    let attempt = 0
    let stopped = false

    const connect = () => {
      const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
      socket = new WebSocket(`${proto}//${location.host}${apiUrl('/events')}`)
      socket.onmessage = (msg) => {
        let ev: DaemonEvent
        try {
          ev = JSON.parse(String(msg.data)) as DaemonEvent
        } catch {
          return
        }
        if (ev.type === 'agent_text') {
          setStreaming(ev.agent, ev.text)
          return
        }
        if (ev.type === 'agent_models_changed') {
          modelsChanged('changed')
          return
        }
        if (ev.type === 'agent_changed' && !['queued', 'running', 'asking', 'needs_approval'].includes(ev.state)) setStreaming(ev.agent, '')
        if (ev.type === 'hello') {
          attempt = 0
          setConnection('live')
          modelsChanged('connected')
          // We may have missed changes while disconnected.
          setRevision((r) => r + 1)
          return
        }
        setRevision((r) => r + 1)
        if (ev.type === 'resync') return
        const entry = { seq: ++seq.current, at: Date.now(), event: ev }
        setRecent((xs) => [entry, ...xs].slice(0, MAX_RECENT))
      }
      socket.onclose = () => {
        if (stopped) return
        setConnection('offline')
        const delay = Math.min(10_000, 500 * 2 ** attempt++)
        retry = window.setTimeout(connect, delay)
      }
    }
    connect()
    return () => {
      stopped = true
      window.clearTimeout(retry)
      socket?.close()
    }
  }, [])

  const value = useMemo(
    () => ({ connection, revision, recent, refresh: () => setRevision((r) => r + 1) }),
    [connection, revision, recent],
  )
  return <LiveContext.Provider value={value}>{children}</LiveContext.Provider>
}

// eslint-disable-next-line react-refresh/only-export-components
export function useLive(): LiveState {
  return useContext(LiveContext)
}
