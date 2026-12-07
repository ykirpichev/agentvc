// The HTML of the editor's review surfaces: a frame holding the daemon's own
// review UI (the same React app as the web UI), so VS Code, Cursor and the
// browser show the same screen. Kept free of `vscode` so it can be unit tested.

import * as path from 'node:path'

export type Surface = 'sidebar' | 'panel'

/** Commands a webview may run; nothing else it sends is acted on. */
export const WEBVIEW_COMMANDS = ['agentvc.startDaemon', 'agentvc.refresh', 'agentvc.install', 'agentvc.setup'] as const

/**
 * The editor theme variables (without `--vscode-`) the frame gets, so its
 * text, inputs, dropdowns and buttons look like the editor's own controls.
 */
export const THEME_VARS = [
  'font-family',
  'font-size',
  'font-weight',
  'foreground',
  'descriptionForeground',
  'errorForeground',
  'focusBorder',
  'input-background',
  'input-foreground',
  'input-border',
  'input-placeholderForeground',
  'dropdown-background',
  'dropdown-foreground',
  'dropdown-border',
  'button-background',
  'button-foreground',
  'button-hoverBackground',
  'button-border',
  'button-secondaryBackground',
  'button-secondaryForeground',
  'button-secondaryHoverBackground',
  'checkbox-background',
  'checkbox-border',
  'textLink-foreground',
  'textLink-activeForeground',
  'textCodeBlock-background',
  'widget-border',
  'panel-border',
  'sideBar-background',
  'sideBar-border',
  'editor-background',
  'editorWidget-background',
  'list-hoverBackground',
  'list-inactiveSelectionBackground',
  'list-activeSelectionBackground',
  'list-activeSelectionForeground',
  'menu-background',
  'menu-foreground',
  'menu-border',
  'menu-selectionBackground',
  'menu-selectionForeground',
  'menu-separatorBackground',
  'toolbar-hoverBackground',
] as const

/**
 * A ref the review UI may ask the editor to show (`a3`, `s12`, `git:<sha>`,
 * `main`, `branch:w1/x`, `agent:ag2`, `workspace:w1`), or null.
 */
export function safeRef(r: unknown): string | null {
  return typeof r === 'string' && /^(a\d+|s\d+|git:[0-9a-f]{4,64}|main|(branch|agent|workspace):[\w.\/-]{1,200})$/.test(r) ? r : null
}

/** An http(s) page the review UI may open in the system browser, or null. */
export function webUrl(u: unknown): string | null {
  if (typeof u !== 'string' || u.length > 2000) return null
  try {
    const p = new URL(u)
    return (p.protocol === 'https:' || p.protocol === 'http:') && !p.username && !p.password ? p.toString() : null
  } catch {
    return null
  }
}

/** A repo-relative file path with no way out of the repo, or null. */
export function safePath(p: unknown): string | null {
  if (typeof p !== 'string' || !p || p.length > 1000 || p.includes('\0') || p.includes('\\')) return null
  if (p.startsWith('/') || /^[A-Za-z]:/.test(p)) return null
  return p.split('/').some((seg) => seg === '..' || seg === '') ? null : p
}

/** A short name for a ref in an editor tab title: `git:abc1234…` -> `abc1234`. */
export function refLabel(r: string): string {
  if (r.startsWith('git:')) return r.slice(4, 11)
  const i = r.indexOf(':')
  return i < 0 ? r : r.slice(r.lastIndexOf('/') + 1 || i + 1)
}

export function nonce(): string {
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
  let s = ''
  for (let i = 0; i < 32; i++) s += chars[Math.floor(Math.random() * chars.length)]
  return s
}

const esc = (s: string) =>
  s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]!)

/** The origin (scheme://host:port) of a URL, for CSP and postMessage. */
export function originOf(url: string): string {
  const u = new URL(url)
  return `${u.protocol}//${u.host}`
}

/**
 * A webview page that frames `base + path` with `?embed=<surface>`, the
 * editor's theme and the window's folder, and relays messages both ways:
 * the frame's `agentvc.*` messages go to the extension, the extension's
 * `agentvc.navigate` goes to the frame, and theme changes follow the editor.
 */
export function frameHtml(o: { base: string; path: string; surface: Surface; folder?: string; cspSource: string; nonce: string }): string {
  const origin = originOf(o.base)
  const cfg = JSON.stringify({ base: o.base.replace(/\/+$/, ''), path: o.path, surface: o.surface, folder: o.folder ?? '', origin, vars: THEME_VARS })
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${esc(origin)}; style-src ${o.cspSource} 'unsafe-inline'; script-src 'nonce-${o.nonce}';">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
  html, body { margin: 0; padding: 0; height: 100%; overflow: hidden; background: transparent; }
  iframe { border: 0; width: 100%; height: 100vh; display: block; background: transparent; }
</style>
</head>
<body>
<iframe id="f" title="agentvc review" allow="clipboard-read; clipboard-write"></iframe>
<script nonce="${o.nonce}" type="application/json" id="cfg">${cfg.replace(/</g, '\\u003c')}</script>
<script nonce="${o.nonce}">
(function () {
  const vscode = acquireVsCodeApi();
  const cfg = JSON.parse(document.getElementById('cfg').textContent);
  const frame = document.getElementById('f');
  const theme = () => /vscode-light|vscode-high-contrast-light/.test(document.body.className) ? 'light' : 'dark';
  const bg = () => {
    const v = cfg.surface === 'sidebar' ? '--vscode-sideBar-background' : '--vscode-editor-background';
    return getComputedStyle(document.documentElement).getPropertyValue(v).trim();
  };
  const q = new URLSearchParams({ embed: cfg.surface, theme: theme() });
  if (bg()) q.set('bg', bg());
  if (cfg.folder) q.set('here', cfg.folder);
  const sep = cfg.path.includes('?') ? '&' : '?';
  frame.src = cfg.base + cfg.path + sep + q.toString();
  const toFrame = (m) => frame.contentWindow && frame.contentWindow.postMessage(m, cfg.origin);
  const vars = () => {
    const cs = getComputedStyle(document.documentElement);
    const out = {};
    for (const k of cfg.vars) {
      const v = cs.getPropertyValue('--vscode-' + k).trim();
      if (v) out[k] = v;
    }
    return out;
  };
  // A shortcut pressed in the frame: replay it on this page, where the editor
  // listens for keys (VS Code's way for webviews that hold a frame), so
  // Cmd+P, Cmd+Shift+P, Ctrl+\` and friends work while the frame has focus.
  const replayKey = (d) => {
    if (d.event !== 'keydown' && d.event !== 'keyup') return;
    if (typeof d.key !== 'string' || typeof d.code !== 'string' || typeof d.keyCode !== 'number') return;
    const flag = (k) => d[k] === true;
    window.dispatchEvent(new KeyboardEvent(d.event, {
      key: d.key, code: d.code, keyCode: d.keyCode, which: d.keyCode,
      shiftKey: flag('shiftKey'), altKey: flag('altKey'), ctrlKey: flag('ctrlKey'), metaKey: flag('metaKey'), repeat: flag('repeat'),
      bubbles: true, cancelable: true,
    }));
  };
  const sendTheme = () => toFrame({ type: 'agentvc.theme', theme: theme(), bg: bg(), vars: vars() });
  frame.addEventListener('load', sendTheme);
  // VS Code swaps the body class and the html style's color variables on a theme change.
  const follow = new MutationObserver(sendTheme);
  follow.observe(document.body, { attributes: true, attributeFilter: ['class'] });
  follow.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] });
  window.addEventListener('message', (e) => {
    const d = e.data;
    if (!d || typeof d.type !== 'string' || !d.type.startsWith('agentvc.')) return;
    if (e.source === frame.contentWindow) {
      if (e.origin !== cfg.origin) return;
      // The page listens once it has rendered: send the theme then too.
      if (d.type === 'agentvc.ready') sendTheme();
      if (d.type === 'agentvc.key') return replayKey(d);
      vscode.postMessage(d);
      return;
    }
    if (d.type === 'agentvc.navigate' || d.type === 'agentvc.host' || d.type === 'agentvc.opened') toFrame(d);
  });
})();
</script>
</body>
</html>`
}

/** What the panel shows instead of the frame, by connection state. */
export function offlineContent(o: { state: string; machine?: string; folder?: string }): { text: string; buttons: string } {
  const on = o.machine ?? 'this computer'
  const retry = `<button data-cmd="agentvc.refresh" class="sec">Retry</button>`
  switch (o.state) {
    case 'connecting':
      return { text: 'Connecting to agentvcd…', buttons: '' }
    case 'localonly':
      return {
        text: `This window's folder is on ${esc(on)}, but this copy of the agentvc extension runs on your computer, so it cannot see the folder. Install agentvc and the extension on ${esc(on)}: the button runs <code>get.sh --vscode</code> in this window's terminal (which runs on ${esc(on)}). Then reload the window.`,
        buttons: `<button data-cmd="agentvc.install">Install on ${esc(on)}</button> ${retry}`,
      }
    case 'nocli':
      return {
        text: `agentvc is not installed on ${esc(on)}. Install puts <code>agentvc</code> and <code>agentvcd</code> in <code>~/.local/bin</code>, then sets up this folder.`,
        buttons: `<button data-cmd="agentvc.install">Install agentvc on ${esc(on)}</button> ${retry}`,
      }
    case 'nospace':
      if (!o.folder) return { text: 'Open a folder to use agentvc.', buttons: '' }
      return {
        text: `This folder is not set up for agentvc yet. Set up creates its space in <code>.agentvc</code> (ignored by git) and starts agentvcd on ${esc(on)}.`,
        buttons: `<button data-cmd="agentvc.setup">Set up agentvc here</button> ${retry}`,
      }
    default:
      return {
        text: `The branch graph and review need agentvcd running for this workspace on ${esc(on)}.`,
        buttons: `<button data-cmd="agentvc.startDaemon">Start agentvcd</button> ${retry}`,
      }
  }
}

/**
 * Shown instead of the frame when no daemon is reachable: what is missing on
 * which machine, and a button that fixes it (install, set up, start).
 */
export function offlineHtml(o: { state: string; machine?: string; folder?: string; cspSource: string; nonce: string }): string {
  const { text, buttons } = offlineContent(o)
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${o.cspSource} 'unsafe-inline'; script-src 'nonce-${o.nonce}';">
<style>
  body { font-family: var(--vscode-font-family); font-size: var(--vscode-font-size); color: var(--vscode-foreground); padding: 8px 12px; }
  button { font: inherit; color: var(--vscode-button-foreground); background: var(--vscode-button-background); border: 0; padding: 4px 10px; margin: 6px 6px 0 0; cursor: pointer; border-radius: 2px; }
  button.sec { color: var(--vscode-button-secondaryForeground); background: var(--vscode-button-secondaryBackground); }
</style>
</head>
<body>
<p>${text}</p>
${buttons}
<script nonce="${o.nonce}">
  const vscode = acquireVsCodeApi();
  document.querySelectorAll('button[data-cmd]').forEach((b) =>
    b.addEventListener('click', () => vscode.postMessage({ type: 'agentvc.command', command: b.dataset.cmd })));
</script>
</body>
</html>`
}

const normDir = (p: string) => path.resolve(p).replace(/[\\/]+$/, '')

/** Whether `folder` is (inside) one of this window's folders. */
export function inThisWindow(folder: string, windowFolders: readonly string[]): boolean {
  const f = normDir(folder)
  return windowFolders.some((w) => {
    const r = normDir(w)
    return f === r || f.startsWith(r + path.sep)
  })
}

/** An absolute folder path, nothing else: the page is a frame of the daemon and is not trusted with more. */
export function safeFolder(f: unknown): string | null {
  if (typeof f !== 'string' || !f || f.length > 4096 || f.includes('\0')) return null
  return /^(\/|[A-Za-z]:[\\/])/.test(f) ? f : null
}
