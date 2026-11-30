import * as vscode from 'vscode'
import { CodeBrowser } from './browse'
import { Commands } from './commands'
import { Connection } from './connection'
import { ReviewHost } from './review'
import { SCHEME, SnapshotContent } from './content'
import { StackView } from './stack'
import { StatusBar } from './statusBar'
import { AttemptsTree } from './tree'

/** Returned from `activate`, for tests and other extensions. */
export interface AgentvcApi {
  connection: Connection
  tree: AttemptsTree
  commands: Commands
  statusBar: StatusBar
  stack: StackView
  review: ReviewHost
  code: CodeBrowser
  /** Resolves after the next tree reload. */
  whenRefreshed(): Promise<void>
}

export async function activate(ctx: vscode.ExtensionContext): Promise<AgentvcApi> {
  const log = vscode.window.createOutputChannel('agentvc')
  const conn = new Connection(log)
  // The attempt and stack models back the commands and the status bar; the
  // one tree people see is the Branches view (the shared review UI).
  const tree = new AttemptsTree(conn)
  const content = new SnapshotContent(conn)
  const statusBar = new StatusBar(conn, tree)
  const commands = new Commands(conn, tree)
  commands.register(ctx)
  // The branch graph and review: the same UI as the browser, in a frame.
  // Browse code in the editor's own Explorer, not a second code browser.
  const code: CodeBrowser = new CodeBrowser(
    conn,
    (p): Promise<void> => review.openPanel(p),
    () => review.revealPanel(),
  )
  const review: ReviewHost = new ReviewHost(conn, (ref, folder): Promise<unknown> => code.browse(ref, folder), log)
  review.register(ctx)
  code.register(ctx)
  // Back in the agentvc side bar on their own: the way back is no longer needed.
  ctx.subscriptions.push(review.onDidShowBranches(() => code.clearAway()))
  // This window's own stack (#107): CLI only, no space or daemon needed.
  const stack = new StackView(log)
  stack.register(ctx)
  ctx.subscriptions.push(stack)
  void stack.reload()

  const refreshed = new vscode.EventEmitter<void>()
  const refresh = async () => {
    await tree.reload()
    await statusBar.update()
    refreshed.fire()
  }

  ctx.subscriptions.push(
    log,
    conn,
    statusBar,
    refreshed,
    vscode.workspace.registerTextDocumentContentProvider(SCHEME, content),
    conn.onDidChange((ev) => {
      if (!ev || ev.type === 'snapshot_created' || ev.type === 'resync') content.refreshAttemptDocs()
      void refresh()
    }),
    conn.onDidChangeState(() => void refresh()),
    vscode.workspace.onDidChangeWorkspaceFolders(() => void conn.connect()),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('agentvc')) void conn.connect()
    }),
  )

  void conn.connect()
  return {
    connection: conn,
    tree,
    commands,
    statusBar,
    stack,
    review,
    code,
    whenRefreshed: () => new Promise((resolve) => {
      const d = refreshed.event(() => {
        d.dispose()
        resolve()
      })
    }),
  }
}

export function deactivate(): void {
  /* disposables are cleaned up via the context */
}
