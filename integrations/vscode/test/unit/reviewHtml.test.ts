import * as assert from 'node:assert/strict'
import { THEME_VARS, WEBVIEW_COMMANDS, frameHtml, refLabel, safePath, safeRef, offlineHtml, originOf, inThisWindow, safeFolder, webUrl } from '../../src/reviewHtml'

describe('reviewHtml', () => {
  it('relays the host\'s answers about links to the page', () => {
    const html = frameHtml({ base: 'http://localhost:1', path: '/review', surface: 'panel', cspSource: 'c', nonce: 'n' })
    for (const t of ['agentvc.navigate', 'agentvc.host', 'agentvc.opened']) assert.ok(html.includes(`d.type === '${t}'`), t)
  })

  it('opens only plain web pages in the browser', () => {
    assert.equal(webUrl('https://github.com/o/r/pull/4'), 'https://github.com/o/r/pull/4')
    assert.equal(webUrl('http://example.com/x'), 'http://example.com/x')
    for (const bad of ['javascript:alert(1)', 'file:///etc/passwd', 'vscode://x', 'https://u:p@github.com/', 'not a url', 42, undefined])
      assert.equal(webUrl(bad), null, String(bad))
  })

  it('frames the daemon UI with a CSP limited to its origin', () => {
    const html = frameHtml({
      base: 'http://127.0.0.1:7420/',
      path: '/review/v/3',
      surface: 'sidebar',
      folder: '/repo/wt',
      cspSource: 'vscode-resource:',
      nonce: 'N0NCE',
    })
    assert.match(html, /frame-src http:\/\/127\.0\.0\.1:7420;/)
    assert.match(html, /script-src 'nonce-N0NCE'/)
    const cfg = JSON.parse(/<script nonce="N0NCE" type="application\/json" id="cfg">(.*?)<\/script>/s.exec(html)![1])
    assert.deepEqual(cfg, {
      base: 'http://127.0.0.1:7420',
      path: '/review/v/3',
      surface: 'sidebar',
      folder: '/repo/wt',
      origin: 'http://127.0.0.1:7420',
      vars: [...THEME_VARS],
    })
    // The editor's theme (controls and fonts) follows the frame, on load and on change.
    assert.match(html, /addEventListener\('load', sendTheme\)/)
    assert.match(html, /d\.type === 'agentvc\.ready'\) sendTheme\(\)/)
    assert.ok(THEME_VARS.includes('button-background') && THEME_VARS.includes('dropdown-background'))
  })

  it('cannot be broken out of by a folder name', () => {
    const html = frameHtml({ base: 'http://localhost:1', path: '/review', surface: 'panel', folder: '/x/</script><b>', cspSource: 'c', nonce: 'n' })
    assert.ok(!html.includes('</script><b>'))
  })

  it('offers to start the daemon when offline, and only known commands', () => {
    const html = offlineHtml({ state: 'offline', cspSource: 'c', nonce: 'n' })
    assert.match(html, /data-cmd="agentvc.startDaemon"/)
    assert.ok(!offlineHtml({ state: 'connecting', cspSource: 'c', nonce: 'n' }).includes('data-cmd="'))
    assert.deepEqual([...WEBVIEW_COMMANDS], ['agentvc.startDaemon', 'agentvc.refresh', 'agentvc.install', 'agentvc.setup'])
  })

  it('offers to install agentvc on the remote host when the CLI is missing', () => {
    const html = offlineHtml({ state: 'nocli', machine: 'spark', folder: '/w', cspSource: 'c', nonce: 'n' })
    assert.match(html, /not installed on spark/)
    assert.match(html, /data-cmd="agentvc.install">Install agentvc on spark</)
    assert.ok(!html.includes('agentvc.startDaemon'))
  })

  it('explains a local copy of the extension in a remote window', () => {
    const html = offlineHtml({ state: 'localonly', machine: 'spark', folder: '/w', cspSource: 'c', nonce: 'n' })
    assert.match(html, /runs on your computer/)
    assert.match(html, /data-cmd="agentvc.install">Install on spark</)
  })

  it('offers one-click set up when the folder has no space, not agentvc init', () => {
    const html = offlineHtml({ state: 'nospace', machine: 'spark', folder: '/w', cspSource: 'c', nonce: 'n' })
    assert.match(html, /data-cmd="agentvc.setup">Set up agentvc here</)
    assert.ok(!html.includes('Run <code>agentvc init'))
    assert.ok(!offlineHtml({ state: 'nospace', cspSource: 'c', nonce: 'n' }).includes('agentvc.setup'))
    assert.ok(!offlineHtml({ state: 'nocli', machine: '<b>', cspSource: 'c', nonce: 'n' }).includes('<b>'))
  })

  it('takes the origin of a forwarded URL', () => {
    assert.equal(originOf('https://abc-7420.app.github.dev/'), 'https://abc-7420.app.github.dev')
  })

  it('only lets the page open known refs and paths inside the repo', () => {
    for (const r of ['a3', 's12', 'git:0d7c9cc367443d389e7eb638866dcd5d337fce13', 'main', 'branch:w1/feat-x', 'agent:ag2', 'workspace:wd06']) assert.equal(safeRef(r), r)
    for (const r of ['', 'HEAD', 'git:main', 'branch:a b', 'x:y', 7, 'a3; rm']) assert.equal(safeRef(r), null)
    assert.equal(safePath('src/a.ts'), 'src/a.ts')
    for (const p of ['/etc/passwd', '../x', 'a/../../x', 'C:/x', 'a//b', 'a\\b', '', 3]) assert.equal(safePath(p), null)
    assert.equal(refLabel('git:0d7c9cc367443d'), '0d7c9cc')
    assert.equal(refLabel('branch:w1/feat-x'), 'feat-x')
    assert.equal(refLabel('agent:ag2'), 'ag2')
    assert.equal(refLabel('a3'), 'a3')
  })

  it('browses a folder in this window only when it is one of its folders', () => {
    assert.ok(inThisWindow('/src/repo', ['/src/repo']))
    assert.ok(inThisWindow('/src/repo/', ['/src/repo']))
    assert.ok(inThisWindow('/src/repo/sub', ['/other', '/src/repo']))
    assert.ok(!inThisWindow('/src/repo-b', ['/src/repo']))
    assert.ok(!inThisWindow('/src', ['/src/repo']))
    assert.ok(!inThisWindow('/src/repo', []))
    assert.equal(safeFolder('/home/me/repo'), '/home/me/repo')
    assert.equal(safeFolder('C:\\code\\repo'), 'C:\\code\\repo')
    for (const f of ['', 'repo', '../x', 'vscode://x', 7, null, '/a\0b']) assert.equal(safeFolder(f), null)
  })

  it('replays the frame\'s shortcuts where the editor listens, and does not pass them to the extension', () => {
    const html = frameHtml({ base: 'http://localhost:1', path: '/review', surface: 'panel', cspSource: 'c', nonce: 'n' })
    assert.ok(html.includes("if (d.type === 'agentvc.key') return replayKey(d);"))
    assert.ok(html.indexOf("return replayKey(d)") < html.indexOf('vscode.postMessage(d)'))
    assert.match(html, /window\.dispatchEvent\(new KeyboardEvent\(d\.event/)
  })
})
