// The branch graph in the side bar and the review in an editor tab, both the
// daemon's own review UI in a frame (see reviewHtml.ts). Clicking something in
// the side bar opens it in the review tab.

import * as vscode from 'vscode'
import { machine, type Connection } from './connection'
import { WEBVIEW_COMMANDS, frameHtml, webUrl, nonce, offlineHtml, refLabel, safePath, safeRef, type Surface } from './reviewHtml'
import { fileUri } from './content'
import type { Ref } from './types'

/**
 * What the review UI may ask this host for, beyond navigation (sent on
 * `agentvc.ready`). `keys`: the frame page replays shortcuts the UI hands it
 * (reviewHtml.ts), so the editor's own keys work in the panel.
 */
export const HOST_FEATURES = ['openExternal', 'keys'] as const

const EXTENSION_VERSION: string = (vscode.extensions.getExtension('avc.agentvc')?.packageJSON as { version?: string } | undefined)?.version ?? ''

export const BRANCHES_VIEW = 'agentvc.branches'

/** The review tab, when one is open: files open beside it, not over it. */
let reviewPanel: vscode.WebviewPanel | undefined

/**
 * Where a file opened from agentvc goes: next to the review tab while it is
 * showing, so the review stays in view and is one click away; otherwise the
 * active group, as usual.
 */
export function besideReview(): vscode.ViewColumn {
  const p = reviewPanel
  if (!p || !p.visible || p.viewColumn === undefined) return vscode.ViewColumn.Active
  return p.viewColumn === vscode.ViewColumn.One ? vscode.ViewColumn.Two : vscode.ViewColumn.One
}

type FromWebview = { type?: unknown; url?: unknown; path?: unknown; command?: unknown; file?: unknown; line?: unknown; base?: unknown; head?: unknown; ref?: unknown; folder?: unknown }

export class ReviewHost implements vscode.WebviewViewProvider, vscode.Disposable {
  private view: vscode.WebviewView | undefined
  private panel: vscode.WebviewPanel | undefined
  private panelPath = '/review'
  private readonly subs: vscode.Disposable[] = []
  private shown: string | undefined
  private readonly branchesShown = new vscode.EventEmitter<void>()
  /** The Branches view came back into sight (the person is back in agentvc). */
  readonly onDidShowBranches = this.branchesShown.event

  constructor(
    private readonly conn: Connection,
    /** Browse a ref's code in the editor (browse.ts). */
    private readonly browse: (ref: unknown, folder: unknown) => Promise<unknown> = async () => undefined,
    /** Where "open in browser" and other host actions are logged (the agentvc output channel). */
    private readonly log?: vscode.OutputChannel,
  ) {
    // Reconnects repeat the same state; only a real change reloads the frames.
    this.subs.push(
      conn.onDidChangeState((s) => {
        if (s === this.shown) return
        this.shown = s
        void this.renderAll()
      }),
    )
  }

  register(ctx: vscode.ExtensionContext) {
    ctx.subscriptions.push(
      vscode.window.registerWebviewViewProvider(BRANCHES_VIEW, this, { webviewOptions: { retainContextWhenHidden: true } }),
      vscode.commands.registerCommand('agentvc.openReview', (path?: unknown) => this.openPanel(typeof path === 'string' ? path : '/review')),
      this,
    )
  }

  resolveWebviewView(view: vscode.WebviewView): void {
    this.view = view
    view.webview.options = { enableScripts: true }
    view.webview.onDidReceiveMessage((m: FromWebview) => this.onMessage(m, view.webview), undefined, this.subs)
    view.onDidDispose(() => (this.view = undefined), undefined, this.subs)
    view.onDidChangeVisibility(() => view.visible && this.branchesShown.fire(), undefined, this.subs)
    void this.render(view.webview, 'sidebar', '/review')
  }

  /** Show `path` (like `/review/v/3`) in the review tab, opening it if needed. */
  async openPanel(path: string): Promise<void> {
    this.panelPath = path.startsWith('/') ? path : '/review'
    if (this.panel) {
      this.panel.reveal(undefined, false)
      void this.panel.webview.postMessage({ type: 'agentvc.navigate', path: this.panelPath })
      return
    }
    const panel = vscode.window.createWebviewPanel('agentvc.review', 'agentvc Review', vscode.ViewColumn.Active, {
      enableScripts: true,
      retainContextWhenHidden: true,
    })
    this.panel = panel
    reviewPanel = panel
    panel.webview.onDidReceiveMessage((m: FromWebview) => this.onMessage(m, panel.webview), undefined, this.subs)
    panel.onDidDispose(
      () => {
        this.panel = undefined
        if (reviewPanel === panel) reviewPanel = undefined
      },
      undefined,
      this.subs,
    )
    await this.render(panel.webview, 'panel', this.panelPath)
  }

  /** Opens web pages; replaced in tests. */
  opener: (uri: vscode.Uri) => Thenable<boolean> = (uri) => vscode.env.openExternal(uri)

  /**
   * Open a web page from the review UI in the system browser. Logs what
   * happened to the agentvc output channel and tells the page, which offers
   * to copy the link when it did not open.
   */
  async openExternal(raw: unknown, webview?: vscode.Webview): Promise<boolean> {
    const url = webUrl(raw)
    let ok = false
    let why = ''
    if (!url) why = 'not an http(s) link'
    else {
      try {
        ok = await this.opener(vscode.Uri.parse(url, true))
        if (!ok) why = 'the editor did not open it'
      } catch (e) {
        why = String(e)
      }
    }
    this.log?.appendLine(`open in browser ${String(raw)}: ${ok ? 'opened' : `failed (${why})`}`)
    void webview?.postMessage({ type: 'agentvc.opened', url: typeof raw === 'string' ? raw : '', ok, reason: why || undefined })
    return ok
  }

  /** What the review UI asked for (public for tests). */
  onMessage(m: FromWebview, webview?: vscode.Webview) {
    if (m.type === 'agentvc.ready') {
      // Tell the page what this host can do, so it knows links open here.
      void webview?.postMessage({ type: 'agentvc.host', features: HOST_FEATURES, version: EXTENSION_VERSION })
    } else if (m.type === 'agentvc.open' && typeof m.path === 'string') void this.openPanel(m.path)
    else if (m.type === 'agentvc.openFile' && typeof m.file === 'string') void openFile(m.file, typeof m.line === 'number' ? m.line : undefined)
    else if (m.type === 'agentvc.openDiff') void openDiff(m.base, m.head, m.path)
    else if (m.type === 'agentvc.openRef') void openRef(m.ref, m.path)
    else if (m.type === 'agentvc.browse') void this.browse(m.ref, m.folder)
    // A frame in a webview can't open a tab: links to GitHub go to the system browser.
    else if (m.type === 'agentvc.openExternal') void this.openExternal(m.url, webview)
    else if (m.type === 'agentvc.command' && typeof m.command === 'string' && (WEBVIEW_COMMANDS as readonly string[]).includes(m.command))
      void vscode.commands.executeCommand(m.command)
  }

  private async renderAll() {
    if (this.view) await this.render(this.view.webview, 'sidebar', '/review')
    if (this.panel) await this.render(this.panel.webview, 'panel', this.panelPath)
  }

  private async render(webview: vscode.Webview, surface: Surface, path: string) {
    const d = this.conn.daemon
    const n = nonce()
    if (!d) {
      webview.html = offlineHtml({
        state: this.conn.state,
        machine: machine(),
        folder: this.conn.workspaceDir(),
        cspSource: webview.cspSource,
        nonce: n,
      })
      return
    }
    // Remote windows (SSH, containers) reach the daemon through a forwarded port.
    const ext = await vscode.env.asExternalUri(vscode.Uri.parse(d.baseUrl))
    const base = ext.toString(true).replace(/\/+$/, '')
    const folder = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath
    webview.html = frameHtml({ base, path, surface, folder, cspSource: webview.cspSource, nonce: n })
  }

  /** Bring the review tab back into view, if it is open. */
  revealPanel(): boolean {
    if (!this.panel) return false
    this.panel.reveal(this.panel.viewColumn, false)
    return true
  }

  /** The review tab's page, for tests. */
  get panelHtml(): string | undefined {
    return this.panel?.webview.html
  }

  dispose() {
    this.subs.forEach((s) => s.dispose())
    this.subs.length = 0
    this.branchesShown.dispose()
    this.panel?.dispose()
  }
}

/**
 * Open a file the review UI points at (Code tab, diffs) in an editor, at a
 * 1-based line. Only absolute paths of existing files: the page is a frame
 * of the daemon and is not trusted with anything else.
 */
export async function openFile(file: string, line?: number): Promise<boolean> {
  if (!/^(\/|[A-Za-z]:[\\/])/.test(file)) return false
  const uri = vscode.Uri.file(file)
  try {
    const stat = await vscode.workspace.fs.stat(uri)
    if (stat.type !== vscode.FileType.File) return false
  } catch {
    void vscode.window.showWarningMessage(`agentvc: ${file} is not on this machine.`)
    return false
  }
  const at = line && line > 0 ? new vscode.Position(line - 1, 0) : undefined
  await vscode.window.showTextDocument(uri, { preview: false, viewColumn: besideReview(), selection: at ? new vscode.Range(at, at) : undefined })
  return true
}

/**
 * Show a file's change from the review UI in the editor's own diff view. The
 * sides are read-only `agentvc:` documents read through the daemon, so this
 * works for branches, agents and commits that are not checked out here.
 */
export async function openDiff(base: unknown, head: unknown, path: unknown): Promise<boolean> {
  // Checked by safeRef: one of the ref forms the daemon's /file reads.
  const a = safeRef(base) as Ref | null
  const b = safeRef(head) as Ref | null
  const p = safePath(path)
  if (!a || !b || !p) return false
  await vscode.commands.executeCommand('vscode.diff', fileUri(a, p), fileUri(b, p), `${p} (${refLabel(a)} ↔ ${refLabel(b)})`, {
    preview: true,
    viewColumn: besideReview(),
  })
  return true
}

/** Open a file as it is at a ref, read-only, when it is not on this machine. */
export async function openRef(ref: unknown, path: unknown): Promise<boolean> {
  const r = safeRef(ref) as Ref | null
  const p = safePath(path)
  if (!r || !p) return false
  await vscode.window.showTextDocument(fileUri(r, p), { preview: true, viewColumn: besideReview() })
  return true
}
