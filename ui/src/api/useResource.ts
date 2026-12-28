import { useEffect, useRef, useState } from 'react'
import { ApiError } from './client'
import { useLive } from './live'

export interface Resource<T> {
  data: T | undefined
  error: ApiError | undefined
  loading: boolean
}

/**
 * Fetch `load()` when `key` changes and again whenever the space changes.
 * Keeps showing the previous data while a refetch is in flight, so live
 * updates never flash a spinner.
 */
export function useResource<T>(key: string | null, load: () => Promise<T>): Resource<T> {
  const { revision } = useLive()
  const [state, setState] = useState<{ key: string | null; data?: T; error?: ApiError }>({
    key: null,
  })

  // The request on its way, and whether the space changed since it left. One
  // at a time: when changes come faster than answers, each answer still
  // shows, and the last change is always followed by a request.
  const flight = useRef<{ key: string; again: boolean } | null>(null)
  const latest = useRef(load)

  useEffect(() => {
    latest.current = load
    if (key === null) {
      flight.current = null
      return
    }
    if (flight.current?.key === key) {
      flight.current.again = true
      return
    }
    const run = () => {
      const mine = { key, again: false }
      flight.current = mine
      const settle = (set: () => void) => {
        // Another key took over, or the component is gone.
        if (flight.current !== mine) return
        flight.current = null
        set()
        if (mine.again) run()
      }
      latest.current().then(
        (data) => settle(() => setState({ key, data })),
        (e: unknown) =>
          settle(() => {
            const error = e instanceof ApiError ? e : new ApiError(0, 'client', String(e))
            setState((s) => ({ key, data: s.key === key ? s.data : undefined, error }))
          }),
      )
    }
    run()
    // `load` is expected to be an inline closure over `key`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, revision])

  useEffect(
    () => () => {
      flight.current = null
    },
    [],
  )

  const fresh = state.key === key
  return {
    data: fresh ? state.data : undefined,
    error: fresh ? state.error : undefined,
    loading: key !== null && (!fresh || (state.data === undefined && state.error === undefined)),
  }
}
