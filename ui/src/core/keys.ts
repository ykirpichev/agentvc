// Editor shortcuts inside the editor's frame. VS Code and Cursor show this UI
// in a webview that holds it in a second frame from the daemon's origin, and a
// key pressed there never reaches the editor: Cmd+P, Cmd+Shift+P, Cmd+B,
// Ctrl+` and the rest did nothing while the panel had focus. VS Code's answer
// for webviews that embed a frame is for the frame to hand its keys to the
// webview page, which replays them where the editor listens (reviewHtml.ts).
// Edit keys (select all, undo, redo, copy, cut) run here instead: the editor
// would run them on the webview page around this frame, where they do nothing.

export type KeyInfo = {
  key: string
  code: string
  keyCode: number
  shiftKey: boolean
  altKey: boolean
  ctrlKey: boolean
  metaKey: boolean
  repeat: boolean
}

/** What to do with a key pressed in the frame. */
export type KeyAction = { edit: 'selectAll' | 'undo' | 'redo' | 'copy' | 'cut' } | 'forward' | null

const TEXT_KEYS = new Set(['Backspace', 'Delete', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown', 'Enter'])

const MODIFIERS = new Set(['Shift', 'Control', 'Alt', 'Meta', 'OS', 'AltGraph', 'CapsLock'])

/** Whether `el` takes typed text (inputs, text areas, editable content). */
export function isTextField(el: EventTarget | null): boolean {
  const e = el as HTMLElement | null
  if (!e || typeof e.tagName !== 'string') return false
  if (e.isContentEditable) return true
  if (e.tagName === 'TEXTAREA' || e.tagName === 'SELECT') return true
  if (e.tagName !== 'INPUT') return false
  const t = ((e as HTMLInputElement).type || 'text').toLowerCase()
  return !['button', 'checkbox', 'radio', 'submit', 'reset', 'file', 'image', 'color', 'range'].includes(t)
}

/**
 * Decide what a keydown the page itself did not handle should do. `mac`
 * picks the command key: Cmd on macOS, Ctrl elsewhere. Keys that type or
 * move (letters, arrows, Tab, Escape, Enter) stay in the page; so do the
 * Ctrl+letter (macOS) and Alt+letter line-editing keys while typing, and
 * Cmd+F, which the editor would aim at the page around this frame. Paste is
 * left to the browser: only it may read the clipboard.
 */
export function keyAction(e: KeyInfo, mac: boolean, typing: boolean): KeyAction {
  if (MODIFIERS.has(e.key)) return null
  const cmd = mac ? e.metaKey : e.ctrlKey
  const other = mac ? e.ctrlKey : e.metaKey
  const letter = /^Key[A-Z]$/.test(e.code) ? e.code.slice(3).toLowerCase() : e.key.length === 1 ? e.key.toLowerCase() : ''
  if (cmd && !other && !e.altKey && !(typing && TEXT_KEYS.has(e.key))) {
    if (!e.shiftKey && letter === 'a') return { edit: 'selectAll' }
    if (!e.shiftKey && letter === 'c') return { edit: 'copy' }
    if (!e.shiftKey && letter === 'x') return { edit: 'cut' }
    if (!e.shiftKey && letter === 'z') return { edit: 'undo' }
    if ((e.shiftKey && letter === 'z') || (!mac && !e.shiftKey && letter === 'y')) return { edit: 'redo' }
    if (!e.shiftKey && (letter === 'v' || letter === 'f')) return null
    return 'forward'
  }
  if (/^F([1-9]|1[0-9])$/.test(e.key)) return 'forward'
  // Cmd+Backspace, Cmd+Left... move and delete inside a text field.
  if (typing && TEXT_KEYS.has(e.key)) return null
  if (cmd || other) {
    // Ctrl+A/E/K... on macOS move and delete inside a text field.
    if (typing && mac && e.ctrlKey && !e.metaKey && letter) return null
    return 'forward'
  }
  if (e.altKey) return typing ? null : 'forward'
  return null
}

const info = (e: KeyboardEvent): KeyInfo => ({
  key: e.key,
  code: e.code,
  keyCode: e.keyCode,
  shiftKey: e.shiftKey,
  altKey: e.altKey,
  ctrlKey: e.ctrlKey,
  metaKey: e.metaKey,
  repeat: e.repeat,
})

const isMac = () => /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent)

/**
 * Hand the editor the shortcuts this page does not use. Listens on the
 * window, after the page's own handlers (which listen on the document and
 * below), so a key the page takes stays here. Returns the unsubscribe.
 */
export function forwardKeys(send: (event: 'keydown' | 'keyup', k: KeyInfo) => void, win: Window = window): () => void {
  const mac = isMac()
  const sent = new Set<string>()
  const down = (e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing) return
    const act = keyAction(info(e), mac, isTextField(e.target))
    if (!act) return
    if (act === 'forward') {
      // Handled: the browser and the editor's menu must not act on it too.
      e.preventDefault()
      sent.add(e.code)
      send('keydown', info(e))
      return
    }
    try {
      if (win.document.execCommand(act.edit)) e.preventDefault()
    } catch {
      // The browser's own handling stays.
    }
  }
  const up = (e: KeyboardEvent) => {
    // Releases the editor waits for: a modifier (Ctrl+Tab), or a key it got.
    if (!MODIFIERS.has(e.key) && !sent.delete(e.code)) return
    send('keyup', info(e))
  }
  win.addEventListener('keydown', down)
  win.addEventListener('keyup', up)
  return () => {
    win.removeEventListener('keydown', down)
    win.removeEventListener('keyup', up)
  }
}
