// "Browse code" in the editor itself: the editor already is a code browser,
// so inside VS Code / Cursor the review UI's Browse code links come here
// instead of opening agentvc's own browser (which stays for the web).
//
// - A folder on this machine opens as itself: this window's folder shows in
//   the Explorer (with a "Back to agentvc" button in its title and the status
//   bar until the person is back), another one (a workspace, an agent's worktree) opens in a
//   new window, with search, go to definition and everything else.
// - Anything that is not on disk (a branch that is not checked out, a
//   version, a commit) shows in agentvc's own side bar, as a "Code" view
//   under Branches: a read-only tree whose files open as `agentvc:` documents
//   beside the review tab, changed files marked like the editor marks git
//   changes. Nothing switches away from agentvc.

import * as path from 'node:path'
import * as vscode from 'vscode'
import { errorText, type Connection } from './connection'
import { SCHEME, fileUri } from './content'
import { besideReview } from './review'
import { inThisWindow, refLabel, safeFolder, safeRef } from './reviewHtml'
import type { ChangeKind, Ref, TreeResponse } from './types'

export const CODE_VIEW = 'agentvc.code'
const OPEN_CONTEXT = 'agentvc.codeOpen'
/** Set while the person was sent to the Explorer from agentvc and has not come back. */
const AWAY_CONTEXT = 'agentvc.away'

interface Node {
  path: string
  dir: boolean
  /** Removed on this ref: listed (marked D) but there is nothing to open. */
  removed?: boolean
}

/** What a Browse code click did, for tests. */
export type BrowseOutcome = 'explorer' | 'window' | 'tree' | 'rejected'

async function isDir(folder: string): Promise<boolean> {
  try {
    return (await vscode.workspace.fs.stat(vscode.Uri.file(folder))).type === vscode.FileType.Directory
  } catch {
    return false
  }
}

const BADGE: Record<ChangeKind, [string, string]> = {
  added: ['A', 'gitDecoration.addedResourceForeground'],
  modified: ['M', 'gitDecoration.modifiedResourceForeground'],
  removed: ['D', 'gitDecoration.deletedResourceForeground'],
}

export class CodeBrowser implements vscode.TreeDataProvider<Node>, vscode.FileDecorationProvider, vscode.Disposable {
  private ref: Ref | undefined
  private label = ''
  private changes = new Map<string, ChangeKind>()
  /** Folders holding a changed file. */
  private changedDirs = new Set<string>()
  private view: vscode.TreeView<Node> | undefined
  private readonly subs: vscode.Disposable[] = []
  private readonly treeChanged = new vscode.EventEmitter<Node | undefined>()
  readonly onDidChangeTreeData = this.treeChanged.event
  private readonly decoChanged = new vscode.EventEmitter<vscode.Uri[] | undefined>()
  readonly onDidChangeFileDecorations = this.decoChanged.event
  private backItem: vscode.StatusBarItem | undefined
  private awayFlag = false

  constructor(
    private readonly conn: Connection,
    /** Opens a path of the review UI in its tab (the built-in browser, for search). */
    private readonly openReview: (p: string) => Promise<void>,
    /** Brings the review tab back into view; false when none is open. */
    private readonly revealReview: () => boolean = () => false,
  ) {}

  register(ctx: vscode.ExtensionContext) {
    this.view = vscode.window.createTreeView(CODE_VIEW, { treeDataProvider: this, showCollapseAll: true })
    ctx.subscriptions.push(
      this.view,
      vscode.window.registerFileDecorationProvider(this),
      vscode.commands.registerCommand('agentvc.browse', (ref?: unknown, folder?: unknown) => this.browse(ref, folder)),
      vscode.commands.registerCommand('agentvc.code.goToFile', () => this.goToFile()),
      vscode.commands.registerCommand('agentvc.code.refresh', () => this.refresh()),
      vscode.commands.registerCommand('agentvc.code.inReview', () => this.ref && this.openReview(`/review/code/${encodeURIComponent(this.ref)}`)),
      vscode.commands.registerCommand('agentvc.code.close', () => this.close()),
      vscode.commands.registerCommand('agentvc.back', () => this.back()),
      this,
    )
    void vscode.commands.executeCommand('setContext', OPEN_CONTEXT, false)
    void vscode.commands.executeCommand('setContext', AWAY_CONTEXT, false)
  }

  /** Whether the "Back to agentvc" affordances are showing, for tests. */
  get away(): boolean {
    return this.awayFlag
  }

  /** Sent to the Explorer: offer the way back, in its title and the status bar. */
  private markAway() {
    this.awayFlag = true
    void vscode.commands.executeCommand('setContext', AWAY_CONTEXT, true)
    if (!this.backItem) {
      this.backItem = vscode.window.createStatusBarItem('agentvc.back', vscode.StatusBarAlignment.Left, 1000)
      this.backItem.name = 'Back to agentvc'
      this.backItem.text = '$(arrow-left) agentvc'
      this.backItem.tooltip = 'Back to the agentvc side bar and review'
      this.backItem.command = 'agentvc.back'
    }
    this.backItem.show()
  }

  /** The person is back in agentvc (by the button or on their own): drop the affordances. */
  clearAway() {
    if (!this.awayFlag) return
    this.awayFlag = false
    this.backItem?.hide()
    void vscode.commands.executeCommand('setContext', AWAY_CONTEXT, false)
  }

  /** Back to the agentvc side bar, and the review tab when one is open. */
  async back() {
    this.clearAway()
    await vscode.commands.executeCommand('workbench.view.extension.agentvc')
    this.revealReview()
  }

  /** The ref the code view shows, for tests. */
  get shown(): Ref | undefined {
    return this.ref
  }

  /**
   * Browse `ref` in the editor. With `folder` (the ref's files on this
   * machine, as the page knows them) the folder itself opens; without one,
   * or when it is not here, the read-only code view does.
   */
  async browse(ref: unknown, folder?: unknown): Promise<BrowseOutcome> {
    const f = safeFolder(folder)
    if (f && (await isDir(f))) {
      const mine = (vscode.workspace.workspaceFolders ?? []).filter((w) => w.uri.scheme === 'file').map((w) => w.uri.fsPath)
      if (inThisWindow(f, mine)) {
        await vscode.commands.executeCommand('workbench.view.explorer')
        this.markAway()
        return 'explorer'
      }
      await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(f), { forceNewWindow: true })
      return 'window'
    }
    const r = safeRef(ref) as Ref | null
    if (!r) return 'rejected'
    return (await this.show(r)) ? 'tree' : 'rejected'
  }

  /** Show `ref` in the code view. */
  async show(ref: Ref): Promise<boolean> {
    const d = this.conn.daemon
    if (!d) {
      void vscode.window.showWarningMessage('agentvc: browsing code needs agentvcd. Start it from the agentvc side bar.')
      return false
    }
    let root: TreeResponse
    try {
      root = await d.tree(ref)
    } catch (e) {
      void vscode.window.showErrorMessage(`agentvc: could not browse ${ref}: ${errorText(e)}`)
      return false
    }
    this.ref = ref
    this.label = root.label || refLabel(ref)
    this.setChanges(root)
    if (this.view) {
      this.view.title = `Code: ${this.label}`
      this.view.description = root.commit ? root.commit.slice(0, 7) : root.kind === 'worktree' ? 'live' : undefined
      const n = this.changes.size
      this.view.message = n ? `${n} file${n === 1 ? '' : 's'} changed on ${this.label}, marked like git changes` : undefined
    }
    await vscode.commands.executeCommand('setContext', OPEN_CONTEXT, true)
    this.treeChanged.fire(undefined)
    this.decoChanged.fire(undefined)
    await vscode.commands.executeCommand(`${CODE_VIEW}.focus`)
    return true
  }

  private setChanges(t: TreeResponse) {
    this.changes = new Map((t.changes ?? []).map((c) => [c.path, c.kind]))
    this.changedDirs = new Set()
    for (const p of this.changes.keys()) {
      const parts = p.split('/')
      for (let i = 1; i < parts.length; i++) this.changedDirs.add(parts.slice(0, i).join('/'))
    }
  }

  async refresh() {
    if (this.ref) await this.show(this.ref)
  }

  async close() {
    this.ref = undefined
    this.changes.clear()
    this.changedDirs.clear()
    if (this.view) {
      this.view.title = 'Code'
      this.view.description = undefined
      this.view.message = undefined
    }
    await vscode.commands.executeCommand('setContext', OPEN_CONTEXT, false)
    this.treeChanged.fire(undefined)
  }

  async getChildren(n?: Node): Promise<Node[]> {
    const d = this.conn.daemon
    if (!this.ref || !d || (n && !n.dir)) return []
    try {
      const t = await d.tree(this.ref, n?.path ?? '')
      return (t.entries ?? [])
        .map((e) => ({ path: e.path, dir: e.kind === 'dir', removed: e.change === 'removed' }))
        .sort((a, b) => Number(b.dir) - Number(a.dir) || a.path.localeCompare(b.path))
    } catch (e) {
      void vscode.window.showErrorMessage(`agentvc: could not list ${n?.path || this.label}: ${errorText(e)}`)
      return []
    }
  }

  getTreeItem(n: Node): vscode.TreeItem {
    const uri = fileUri(this.ref as Ref, n.path)
    const item = new vscode.TreeItem(uri, n.dir ? vscode.TreeItemCollapsibleState.Collapsed : vscode.TreeItemCollapsibleState.None)
    item.id = `${this.ref}:${n.path}`
    item.tooltip = n.removed ? `${n.path}: removed on ${this.label}` : `${n.path} at ${this.label}${n.dir ? '' : ' (read-only)'}`
    item.contextValue = n.dir ? 'agentvcCodeDir' : 'agentvcCodeFile'
    if (n.dir) item.iconPath = vscode.ThemeIcon.Folder
    else if (n.removed) item.iconPath = vscode.ThemeIcon.File
    else {
      item.iconPath = vscode.ThemeIcon.File
      item.command = { command: 'vscode.open', title: 'Open', arguments: [uri, { preview: true, viewColumn: besideReview() }] }
    }
    return item
  }

  provideFileDecoration(uri: vscode.Uri): vscode.FileDecoration | undefined {
    if (uri.scheme !== SCHEME || !this.ref || uri.query !== this.ref) return undefined
    const p = uri.path.replace(/^\//, '')
    const kind = this.changes.get(p)
    if (kind) {
      const [badge, color] = BADGE[kind]
      return new vscode.FileDecoration(badge, `${kind} on ${this.label}`, new vscode.ThemeColor(color))
    }
    if (this.changedDirs.has(p)) return new vscode.FileDecoration(undefined, `has changes on ${this.label}`, new vscode.ThemeColor(BADGE.modified[1]))
    return undefined
  }

  /** Quick Open over every file of the shown ref. */
  async goToFile() {
    const d = this.conn.daemon
    if (!this.ref || !d) return
    const ref = this.ref
    let paths: string[]
    try {
      paths = (await d.paths(ref)).paths ?? []
    } catch (e) {
      void vscode.window.showErrorMessage(`agentvc: could not list files: ${errorText(e)}`)
      return
    }
    const pick = await vscode.window.showQuickPick(
      paths.map((p) => ({ label: path.posix.basename(p), description: path.posix.dirname(p) === '.' ? '' : path.posix.dirname(p), path: p })),
      { title: `Go to file in ${this.label}`, matchOnDescription: true, placeHolder: 'File name' },
    )
    if (pick) await vscode.commands.executeCommand('vscode.open', fileUri(ref, pick.path), { preview: false, viewColumn: besideReview() })
  }

  dispose() {
    this.subs.forEach((s) => s.dispose())
    this.backItem?.dispose()
    this.treeChanged.dispose()
    this.decoChanged.dispose()
  }
}
