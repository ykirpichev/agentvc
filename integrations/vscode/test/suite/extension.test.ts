import * as assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import * as path from 'node:path'
import * as vscode from 'vscode'
import type { AgentvcApi } from '../../src/extension'
import type { Node } from '../../src/tree'
import type { Attempt } from '../../src/types'

const bin = process.env.AGENTVC_BIN_DIR!
const fixture = process.env.AGENTVC_FIXTURE!

function cli(...args: string[]): Record<string, any> {
  return JSON.parse(execFileSync(path.join(bin, 'agentvc'), ['--json', ...args], { cwd: fixture, encoding: 'utf8' }))
}

async function until<T>(what: string, fn: () => T | undefined | Promise<T | undefined>, ms = 10_000): Promise<T> {
  const end = Date.now() + ms
  for (;;) {
    const v = await fn()
    if (v) return v
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`)
    await new Promise((r) => setTimeout(r, 100))
  }
}

const attemptNode = (attempt: Attempt): Node => ({ kind: 'attempt', node: { attempt, children: [] } })

describe('agentvc extension', function () {
  let api: AgentvcApi

  before(async () => {
    const ext = vscode.extensions.getExtension<AgentvcApi>('avc.agentvc')!
    api = await ext.activate()
    await until('connection', () => api.connection.state === 'connected')
    await until('attempts', () => api.tree.allAttempts.length >= 5)
  })

  it('starts its own daemon and shows tasks → attempts', async () => {
    assert.ok(api.connection.daemon, 'uses agentvcd, not the CLI fallback')
    const roots = await api.tree.getChildren()
    const tasks = roots.filter((n) => n.kind === 'task')
    assert.deepEqual(tasks.map((t) => (t.kind === 'task' ? t.task.goal : '')).sort(), [
      'Make a.txt better',
      'Reference task',
    ])
    const t1 = tasks.find((t) => t.kind === 'task' && t.task.id === 1)!
    const attempts = await api.tree.getChildren(t1)
    assert.deepEqual(attempts.map((a) => (a.kind === 'attempt' ? a.node.attempt.id : 0)), [2, 3])
    const item = api.tree.getTreeItem(attempts[0])
    assert.match(String(item.description), /^passed · 1 snap · /)
    assert.equal(item.contextValue, 'attempt:open')
    // Untasked a1 is listed too.
    assert.ok(roots.some((n) => n.kind === 'loose'))
  })

  it('opens added, removed and changed files in the diff editor', async () => {
    const r = (await vscode.commands.executeCommand('agentvc.compareWithParent', attemptNode(api.tree.allAttempts.find((a) => a.id === 2)!))) as Awaited<ReturnType<AgentvcApi['commands']['openCompare']>>
    assert.deepEqual(r.entries.map((e) => [e.path, e.kind]), [
      ['a.txt', 'modified'],
      ['gone.txt', 'removed'],
      ['new.txt', 'added'],
    ])
    const text = async (u: vscode.Uri) => (await vscode.workspace.openTextDocument(u)).getText()
    const [mod, rem, add] = r.resources
    assert.equal(await text(mod[1]), 'one\ntwo\nthree\n')
    assert.equal(await text(mod[2]), 'one\nTWO\nthree\n')
    assert.equal(await text(rem[1]), 'remove me\n')
    assert.equal(await text(rem[2]), '')
    assert.equal(await text(add[1]), '')
    assert.equal(await text(add[2]), 'brand new\n')
    // The diff editor opened (multi-file where available, else one diff).
    await until('a diff tab', () =>
      vscode.window.tabGroups.all.some((g) => g.tabs.some((t) => t.input instanceof vscode.TabInputTextDiff || t.label.includes("a2 vs s1"))),
    )
  })

  it('compares two attempts', async () => {
    const r = await api.commands.compareAttempts(attemptNode(api.tree.allAttempts.find((a) => a.id === 3)!), 'a2')
    assert.ok(r)
    assert.deepEqual(r.entries.map((e) => [e.path, e.kind]), [
      ['a.txt', 'modified'],
      ['gone.txt', 'added'],
      ['new.txt', 'removed'],
    ])
    assert.equal((await vscode.workspace.openTextDocument(r.resources[0][2])).getText(), 'one\n2\nthree\n')
  })

  it('refreshes live when an agent forks and snapshots', async () => {
    const before = api.tree.allAttempts.length
    const started = Date.now()
    const created = cli('fork', '--task', 't1', '--from', 'a1', '--backend', 'copy', '--actor', 'agent:live').fork.attempt
    await until('new attempt in tree', () => api.tree.allAttempts.find((a) => a.id === created.id), 5000)
    assert.equal(api.tree.allAttempts.length, before + 1)
    assert.ok(Date.now() - started < 5000)
    // Abandon it again so promotion below has a predictable sibling set.
    cli('abandon', `a${created.id}`, '--reason', 'test cleanup')
    await until('abandoned in tree', () => api.tree.allAttempts.find((a) => a.id === created.id && a.status === 'abandoned'))
  })

  it('promotes like `agentvc promote`', async () => {
    // Reference: promote t2's first attempt from the CLI.
    const ref = cli('promote', 'a4')
    const refSibling = cli('show', 'a5').attempt
    // Same action from the extension on t1.
    const a2 = api.tree.allAttempts.find((a) => a.id === 2)!
    const r = (await vscode.commands.executeCommand('agentvc.promote', attemptNode(a2), { confirm: false })) as {
      attempt: Attempt
      closed_siblings: number[]
    }
    assert.equal(r.attempt.status, ref.attempt.status)
    assert.deepEqual(r.closed_siblings, [3])
    assert.deepEqual(ref.closed_siblings, [5])
    const sibling = cli('show', 'a3').attempt
    assert.equal(sibling.status, refSibling.status)
    assert.equal(sibling.reason, 'lost to a2')
    assert.equal(refSibling.reason, 'lost to a4')
    assert.equal(cli('show', 'a2').attempt.status, 'promoted')
    await until('promoted in tree', () => api.tree.allAttempts.find((a) => a.id === 2 && a.status === 'promoted'))
  })

  it('shows the attempt of an open view in the status bar', async () => {
    // Adding a folder would restart the extension host; check the matching directly.
    const a3 = cli('path', 'a3').path as string
    await api.statusBar.update([path.join(a3, 'src')])
    assert.equal(api.statusBar.current?.attempt.id, 3)
    assert.ok(api.statusBar.current?.head, 'shows its last snapshot')
  })

  it("shows this window's stack and moves a branch by drop", async () => {
    // Branches without commits: the checkout's files stay as they are.
    cli('stack', 'create', 'st1')
    cli('stack', 'create', 'st2')
    cli('stack', 'create', 'st3')
    await api.stack.reload()
    const roots = api.stack.getChildren()
    assert.equal(roots[0].kind, 'trunk')
    const st1 = roots.find((r) => r.kind === 'branch')!
    assert.equal(api.stack.getTreeItem(st1).label, 'st1')
    const st2 = api.stack.getChildren(st1)[0]
    const st3 = api.stack.getChildren(st2)[0]
    const item = api.stack.getTreeItem(st3)
    assert.equal(item.label, 'st3')
    assert.equal(item.contextValue, 'stackBranch:current')
    // Drop st3 onto the trunk row.
    const data = new vscode.DataTransfer()
    api.stack.handleDrag([st3], data)
    await api.stack.handleDrop(roots[0], data)
    const st3now = api.stack.log!.branches.find((b) => b.name === 'st3')!
    assert.equal(st3now.parent, api.stack.log!.trunk)
    assert.equal(st3now.depth, 0)
    // Leave the checkout on the trunk for anything after this.
    cli('stack', 'untrack', 'st3')
  })

  it('opens the shared review UI in a tab, framed from the daemon', async () => {
    const d = api.connection.daemon!
    await vscode.commands.executeCommand('agentvc.openReview', '/review/v/2')
    const html = await until('review tab', () => api.review.panelHtml)
    const origin = new URL(d.baseUrl).origin
    assert.ok(html.includes(`frame-src ${origin}`), html)
    assert.match(html, /"surface":"panel"/)
    assert.match(html, /"path":"\/review\/v\/2"/)
    // The graph it draws comes from the daemon this window uses.
    const g = (await (await fetch(`${d.baseUrl}/api/graph`)).json()) as { attempts: unknown[] }
    assert.ok(g.attempts.length >= 5)
  })

  it('opens links from the review UI in the browser, and tells the page', async () => {
    const opened: string[] = []
    const sent: unknown[] = []
    const webview = { postMessage: async (m: unknown) => (sent.push(m), true) } as unknown as vscode.Webview
    const real = api.review.opener
    try {
      api.review.opener = async (uri) => (opened.push(uri.toString(true)), true)
      // The page says hello: the host says it can open links.
      api.review.onMessage({ type: 'agentvc.ready' }, webview)
      assert.deepEqual(sent.shift(), { type: 'agentvc.host', features: ['openExternal', 'keys'], version: (vscode.extensions.getExtension('avc.agentvc')!.packageJSON as { version: string }).version })
      api.review.onMessage({ type: 'agentvc.openExternal', url: 'https://github.com/acme/widget/pull/7' }, webview)
      await until('opened', () => opened.length > 0 && sent.length > 0)
      assert.deepEqual(opened, ['https://github.com/acme/widget/pull/7'])
      assert.deepEqual(sent.shift(), { type: 'agentvc.opened', url: 'https://github.com/acme/widget/pull/7', ok: true, reason: undefined })
      // Not a web page: refused, and the page hears why.
      assert.equal(await api.review.openExternal('file:///etc/passwd', webview), false)
      assert.equal(opened.length, 1)
      assert.deepEqual(sent.shift(), { type: 'agentvc.opened', url: 'file:///etc/passwd', ok: false, reason: 'not an http(s) link' })
      // The editor refuses: the page hears that too.
      api.review.opener = async () => false
      assert.equal(await api.review.openExternal('https://github.com/x', webview), false)
      assert.equal((sent.shift() as { ok: boolean }).ok, false)
    } finally {
      api.review.opener = real
    }
  })

  it('browses code in the editor itself: this folder in the Explorer, other refs as a read-only tree', async () => {
    // This window's own folder: the Explorer, nothing new opened.
    assert.equal(await api.code.browse('main', fixture), 'explorer')
    // ...with a way back to agentvc until the person takes it.
    assert.equal(api.code.away, true)
    await vscode.commands.executeCommand('agentvc.back')
    assert.equal(api.code.away, false)
    // Not on disk here: the Code view in agentvc's own side bar, changes marked like git's.
    assert.equal(await api.code.browse('a2'), 'tree')
    assert.equal(api.code.shown, 'a2')
    assert.equal(api.code.away, false)
    const top = await api.code.getChildren()
    const names = top.map((n) => n.path)
    assert.deepEqual(names, ['a.txt', 'gone.txt', 'keep.txt', 'new.txt'])
    // A removed file is listed, marked D, with nothing to open.
    const gone = api.code.getTreeItem(top.find((n) => n.path === 'gone.txt')!)
    assert.equal(gone.command, undefined)
    assert.equal(api.code.provideFileDecoration(gone.resourceUri!)?.badge, 'D')
    const item = api.code.getTreeItem(top.find((n) => n.path === 'new.txt')!)
    assert.equal(item.resourceUri?.scheme, 'agentvc')
    assert.equal(item.command?.command, 'vscode.open')
    assert.equal(api.code.provideFileDecoration(item.resourceUri!)?.badge, 'A')
    assert.equal(api.code.provideFileDecoration(vscode.Uri.from({ scheme: 'agentvc', path: '/keep.txt', query: 'a2' })), undefined)
    // Opening a file reads it through the daemon, read-only.
    const doc = await vscode.workspace.openTextDocument(item.resourceUri!)
    assert.equal(doc.getText(), 'brand new\n')
    // A folder that is not there falls back to the tree; junk is refused.
    assert.equal(await api.code.browse('a3', '/no/such/folder'), 'tree')
    assert.equal(api.code.shown, 'a3')
    assert.equal(await api.code.browse('HEAD; rm -rf /'), 'rejected')
    await vscode.commands.executeCommand('agentvc.code.close')
    assert.equal(api.code.shown, undefined)
  })
})
