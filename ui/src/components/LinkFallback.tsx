// Inside an editor, links to GitHub open through the extension. When it
// can't (an older extension, or the editor refused), say so and offer the link.

import { useEffect } from 'react'
import { onLinkFailed } from '../core/embed'
import { useToast } from './Toaster'

export function LinkFallback() {
  const toast = useToast()
  useEffect(
    () =>
      onLinkFailed(({ url, reason }) => {
        toast.ok(
          <>
            Could not open the link: {reason}.{' '}
            <button
              type="button"
              className="linkish"
              onClick={() => {
                void navigator.clipboard?.writeText(url).then(
                  () => toast.ok('Link copied.'),
                  () => toast.ok(url),
                )
              }}
            >
              Copy link
            </button>
          </>,
        )
      }),
    [toast],
  )
  return null
}
