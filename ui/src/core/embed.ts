// The review UI inside an editor (VS Code, Cursor) or the Claude app. The host
// loads it in a frame with `?embed=sidebar` (just the branch graph) or
// `?embed=panel` (just the review pane), and may pass `&theme=light|dark`
// and `&here=<folder>`, the editor window's folder (its workspace), and
// `&bg=<color>`, the editor's background there, so the frame blends in.
// In the sidebar, opening anything asks the host to show it in its review
// tab instead of navigating the narrow frame.

import type { WorkspaceInfo, WorkspaceList } from '../api/types'
import { forwardKeys, type KeyInfo } from './keys'

export type EmbedMode = 'sidebar' | 'panel' | null

const KEY = 'agentvc.embed'

/** A plain CSS color, nothing that could carry other CSS. */
export const cssColor = (c: string | null | undefined): string | null =>
  c && /^(#[0-9a-f]{3,8}|rgba?\([\d.,% ]+\))$/i.test(c.trim()) ? c.trim() : null

function read(): { mode: EmbedMode; theme: 'light' | 'dark' | null; here: string | null; bg: string | null } {
  const q = new URLSearchParams(window.location.search)
  let mode = q.get('embed')
  let theme = q.get('theme')
  let here = q.get('here')
  let bg = q.get('bg')
  try {
    // Survives a reload inside the frame, where the query is gone.
    if (mode) sessionStorage.setItem(KEY, JSON.stringify({ mode, theme, here, bg }))
    else {
      const saved = JSON.parse(sessionStorage.getItem(KEY) ?? 'null') as { mode?: string; theme?: string; here?: string; bg?: string } | null
      mode = saved?.mode ?? null
      theme = theme ?? saved?.theme ?? null
      here = here ?? saved?.here ?? null
      bg = bg ?? saved?.bg ?? null
    }
  } catch {
    // No storage; the query alone decides.
  }
  return {
    mode: mode === 'sidebar' || mode === 'panel' ? mode : null,
    theme: theme === 'light' || theme === 'dark' ? theme : null,
    here,
    bg: cssColor(bg),
  }
}

const initial = read()

export const embedMode: EmbedMode = initial.mode
export const hostTheme = initial.theme
/** The editor window's folder, so "This workspace" means that window. */
export const hostFolder = initial.here
export const hostBg = initial.bg

/** Messages the page sends to its host. */
export type ToHost =
  | { type: 'agentvc.open'; path: string }
  | { type: 'agentvc.ready'; mode: EmbedMode }
  /** Open a file of this machine in the editor, at a line (1-based). */
  | { type: 'agentvc.openFile'; file: string; line?: number }
  /** Show `path` from `base` to `head` in the editor's own diff view. */
  | { type: 'agentvc.openDiff'; base: string; head: string; path: string }
  /** Open `path` as it is at `ref`, read-only, in the editor. */
  | { type: 'agentvc.openRef'; ref: string; path: string }
  /** Browse a ref's code in the editor: `folder` (its files on this machine) opens as itself, else a read-only tree. */
  | { type: 'agentvc.browse'; ref: string; folder?: string }
  /** Open a web page (a PR on GitHub) in the system browser: a frame in an editor can't. */
  | { type: 'agentvc.openExternal'; url: string }
  /** A shortcut the page does not use, for the editor (hosts with the `keys` feature replay it). */
  | ({ type: 'agentvc.key'; event: 'keydown' | 'keyup' } & KeyInfo)

/** Messages a host sends to the page. */
export type FromHost =
  | {
      type: 'agentvc.theme'
      theme: 'light' | 'dark'
      bg?: string
      vars?: Record<string, string>
    }
  | { type: 'agentvc.navigate'; path: string }
  /** The host's answer to `agentvc.ready`: what it can do (older hosts never send it). */
  | { type: 'agentvc.host'; features: string[]; version?: string }
  /** Whether an `agentvc.openExternal` opened, and why not. */
  | { type: 'agentvc.opened'; url: string; ok: boolean; reason?: string }

/** A value of one editor theme variable, or null when it is not plain. */
export function hostVar(name: string, value: unknown): string | null {
  if (typeof value !== 'string' || !/^[A-Za-z][\w-]*$/.test(name)) return null
  const v = value.trim()
  if (name === 'font-family') return /^[\w\s"',.-]{1,300}$/.test(v) ? v : null
  if (name === 'font-size') return /^\d{1,2}(\.\d+)?px$/.test(v) ? v : null
  if (name === 'font-weight') return /^(normal|bold|\d{3})$/.test(v) ? v : null
  return cssColor(v)
}

/**
 * Our tokens that follow an editor variable, when the editor has it: the font,
 * hairlines and hover, so the panel sits in the editor's chrome. Text colors
 * and the accent stay ours on purpose. Editors' own foregrounds are often a
 * mid gray (Cursor's light theme paints all text #616161), which flattens
 * headings, body and hints into one tone and leaves buttons a washed-out
 * gray-purple; our ladder (near-black / secondary / muted) and our accent
 * keep the hierarchy and contrast in every light and dark theme.
 */
const TOKENS: [string, string[]][] = [
  ['--font-sans', ['font-family']],
  ['--border', ['widget-border', 'panel-border']],
  ['--border-strong', ['input-border', 'dropdown-border', 'panel-border']],
  ['--hover', ['list-hoverBackground']],
  ['--surface-2', ['textCodeBlock-background', 'editorWidget-background']],
]

let applied: string[] = []

/**
 * Take on the editor's theme: its variables as `--vscode-*` (for the native
 * controls in native.css) and our own tokens where the editor has a value.
 * Each call replaces the last one's, so a theme switch leaves nothing stale.
 */
export function applyHostVars(vars: Record<string, string> | undefined, root: HTMLElement = document.documentElement) {
  for (const p of applied) root.style.removeProperty(p)
  applied = []
  const clean: Record<string, string> = {}
  for (const [k, v] of Object.entries(vars ?? {})) {
    const ok = hostVar(k, v)
    if (ok) clean[k] = ok
  }
  const set = (p: string, v: string) => {
    root.style.setProperty(p, v)
    applied.push(p)
  }
  for (const [k, v] of Object.entries(clean)) set(`--vscode-${k}`, v)
  // The page sits on the editor's own background; cards lift a little off it
  // (native.css derives --surface from --bg) so sections stay distinct.
  const ground = embedMode === 'sidebar' ? ['sideBar-background', 'editor-background'] : ['editor-background']
  for (const [token, from] of [...TOKENS, ['--bg', ground] as [string, string[]]]) {
    const hit = from.map((k) => clean[k]).find(Boolean)
    if (hit) set(token, hit)
  }
  if (Object.keys(clean).length) root.dataset.native = ''
  else delete root.dataset.native
}

export function toHost(msg: ToHost) {
  if (window.parent !== window) window.parent.postMessage(msg, '*')
}

/** Whether `href` is a web page outside this UI, which the host should open in a browser. */
export function isExternal(href: string, here: string = window.location.origin): boolean {
  try {
    const u = new URL(href, here)
    return (u.protocol === 'https:' || u.protocol === 'http:') && u.origin !== here
  } catch {
    return false
  }
}

/** A link the host could not open: the page offers to copy it. */
export type LinkFailure = { url: string; reason: string }

/** What the host said it can do; null until it says (an older extension never does). */
let hostFeatures: string[] | null = null
let stopKeys: (() => void) | null = null
const pendingLinks = new Map<string, number>()
const linkFailed = new Set<(f: LinkFailure) => void>()

/** Hear about links the editor did not open; returns the unsubscribe. */
export function onLinkFailed(fn: (f: LinkFailure) => void): () => void {
  linkFailed.add(fn)
  return () => linkFailed.delete(fn)
}

function failLink(url: string, reason: string) {
  console.warn(`[agentvc] could not open ${url}: ${reason}`)
  linkFailed.forEach((fn) => fn({ url, reason }))
}

/** How long the host has to say it opened a link before the page offers to copy it. */
const LINK_ANSWER_MS = 2000

/** Ask the host to open `url` in the system browser, and notice when it doesn't. */
function openThroughHost(url: string) {
  console.info(`[agentvc] asking the editor to open ${url}`)
  toHost({ type: 'agentvc.openExternal', url })
  window.clearTimeout(pendingLinks.get(url))
  pendingLinks.set(
    url,
    window.setTimeout(() => {
      pendingLinks.delete(url)
      failLink(
        url,
        hostFeatures?.includes('openExternal')
          ? 'the editor did not answer'
          : 'this agentvc extension cannot open links yet: update it and reload the window',
      )
    }, LINK_ANSWER_MS),
  )
}

if (embedMode !== null && typeof window !== 'undefined') {
  window.addEventListener('message', (e: MessageEvent) => {
    if (e.source !== window.parent) return
    const d = e.data as FromHost | undefined
    if (!d || typeof d !== 'object') return
    if (d.type === 'agentvc.host') {
      hostFeatures = Array.isArray(d.features) ? d.features.filter((f) => typeof f === 'string') : []
      // The editor's shortcuts work while this frame has focus.
      if (hostFeatures.includes('keys') && !stopKeys) stopKeys = forwardKeys((event, k) => toHost({ type: 'agentvc.key', event, ...k }))
    }    else if (d.type === 'agentvc.opened' && typeof d.url === 'string') {
      window.clearTimeout(pendingLinks.get(d.url))
      pendingLinks.delete(d.url)
      if (!d.ok) failLink(d.url, d.reason || 'the editor did not open it')
    }
  })
}

/** Open a web page in a new tab, or, inside an editor, in the system browser through the host. */
export function openExternal(url: string) {
  if (embedMode !== null && isExternal(url)) openThroughHost(url)
  else window.open(url, '_blank', 'noopener')
}

/**
 * Inside an editor, links to other sites (a PR on GitHub) go nowhere: the
 * frame can't open a tab. Route every such click through the host instead.
 * Returns the unsubscribe; does nothing outside an editor.
 */
export function routeExternalLinks(doc: Document = document): () => void {
  if (embedMode === null) return () => {}
  const click = (e: MouseEvent) => {
    if (e.button !== 0) return
    const a = (e.target as Element | null)?.closest?.('a[href]') as HTMLAnchorElement | null
    if (!a || !isExternal(a.href)) return
    e.preventDefault()
    openThroughHost(a.href)
  }
  // Capture: a row's handler that stops the click must not swallow it.
  doc.addEventListener('click', click, true)
  return () => doc.removeEventListener('click', click, true)
}

/** Listen for host messages; returns the unsubscribe. */
export function onHost(fn: (msg: FromHost) => void): () => void {
  const on = (e: MessageEvent) => {
    if (e.source !== window.parent) return
    const d = e.data as FromHost | undefined
    if (d && typeof d === 'object' && typeof d.type === 'string' && d.type.startsWith('agentvc.')) fn(d)
  }
  window.addEventListener('message', on)
  return () => window.removeEventListener('message', on)
}

/**
 * Where a link from the branch graph goes: in the sidebar frame, the host's
 * review tab; everywhere else, this page. Picking a rebase target (`?pick=`)
 * stays in the frame because it only changes the graph.
 */
export function routeFor(path: string): 'host' | 'here' {
  return embedMode === 'sidebar' && !path.includes('pick=') ? 'host' : 'here'
}

const norm = (p: string) => p.replace(/[\\/]+$/, '')

/** The workspace this window is: the editor's folder when hosted, else the daemon's own. */
export function thisWorkspace(list: WorkspaceList): WorkspaceInfo | undefined {
  if (hostFolder) {
    const f = norm(hostFolder)
    // The deepest workspace holding the folder (worktrees can nest).
    const hit = list.workspaces
      .filter((w) => w.kind !== 'remote' && (norm(w.path) === f || f.startsWith(norm(w.path) + '/')))
      .sort((a, b) => b.path.length - a.path.length)[0]
    if (hit) return hit
  }
  return list.workspaces.find((w) => w.here) ?? list.workspaces.find((w) => w.id === list.here)
}
