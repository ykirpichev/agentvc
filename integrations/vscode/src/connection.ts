// Finds the space for the workspace and connects to it: an already running
// agentvcd, one we start ourselves, or the CLI as a fallback. Turns the
// daemon's WebSocket events into one debounced "changed" signal.

import { execFile, spawn, type ChildProcess } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import * as os from 'node:os'
import * as path from 'node:path'
import * as vscode from 'vscode'
import WebSocket from 'ws'
import { AgentvcError, CliBackend, DaemonBackend, cliRunner, type Backend } from './client'
import { INSTALL_COMMAND, INSTALL_WITH_EXTENSION_COMMAND, machineLabel, parseVersion, remoteHost, resolveBinary, resolveDaemon, staleDaemon } from './setup'
import type { DaemonEvent } from './types'

/**
 * `nocli`: the agentvc CLI is not installed on the machine the workspace is
 * on (the remote host in a Remote-SSH window). `nospace`: it is, but the
 * folder has no space yet.
 */
export type ConnState = 'connecting' | 'connected' | 'cli' | 'offline' | 'nospace' | 'nocli' | 'localonly'

/**
 * True when this copy of the extension runs on the local machine while the
 * window's folder lives on a remote host (Remote-SSH, containers): it cannot
 * see the folder's files or run agentvc there. Happens when the .vsix was
 * installed only locally and the editor runs it on the UI side anyway.
 */
export function runsBesideRemoteWindow(): boolean {
  const f = vscode.workspace.workspaceFolders?.[0]
  return !!vscode.env.remoteName && !!f && f.uri.scheme !== 'file'
}

/** The directory holding `.agentvc` at or above `dir`. */
export function findSpaceRoot(dir: string): string | undefined {
  let d = path.resolve(dir)
  for (;;) {
    const marker = path.join(d, '.agentvc')
    try {
      if (existsSync(marker) && statSync(marker).isDirectory()) return d
    } catch {
      /* keep walking */
    }
    const up = path.dirname(d)
    if (up === d) return undefined
    d = up
  }
}

function config() {
  const c = vscode.workspace.getConfiguration('agentvc')
  const cliSetting = c.get<string>('cliPath', 'agentvc') || 'agentvc'
  const daemonSetting = c.get<string>('daemonPath', 'agentvcd') || 'agentvcd'
  // Found on PATH or in ~/.local/bin (get.sh) and friends; undefined if missing.
  const cli = resolveBinary(cliSetting)
  return {
    daemonUrl: c.get<string>('daemonUrl', 'http://127.0.0.1:7420'),
    autoStart: c.get<boolean>('autoStartDaemon', true),
    cliSetting,
    cli,
    daemon: resolveDaemon(daemonSetting, cli),
  }
}

/** The machine the workspace (and this extension) runs on, as the panel names it. */
export function machine(): string {
  const f = vscode.workspace.workspaceFolders?.[0]
  // A local copy in a remote window: name the remote host, not this one.
  if (runsBesideRemoteWindow() && f) return machineLabel(vscode.env.remoteName, remoteHost(f.uri.authority))
  return machineLabel(vscode.env.remoteName, os.hostname())
}

/** Minimum gap between refreshes triggered by events; live runs poll no faster than this. */
const DEBOUNCE_MS = 300
const LIVE_POLL_MS = 3000

export class Connection implements vscode.Disposable {
  private _state: ConnState = 'connecting'
  private _backend: Backend | undefined
  private _root: string | undefined
  private child: ChildProcess | undefined
  private ws: WebSocket | undefined
  private wsRetry: NodeJS.Timeout | undefined
  private wsBackoff = 1000
  private debounce: NodeJS.Timeout | undefined
  private livePoll: NodeJS.Timeout | undefined
  private disposed = false
  private readonly _onDidChange = new vscode.EventEmitter<DaemonEvent | undefined>()
  private readonly _onDidChangeState = new vscode.EventEmitter<ConnState>()
  /** Fires (debounced) when the space changed, with the last event if any. */
  readonly onDidChange = this._onDidChange.event
  readonly onDidChangeState = this._onDidChangeState.event

  constructor(private readonly log: vscode.OutputChannel) {}

  get state(): ConnState {
    return this._state
  }

  /** The space's work directory, once found. */
  get root(): string | undefined {
    return this._root
  }

  get backend(): Backend {
    if (!this._backend) throw new AgentvcError('offline', 'not connected to agentvc')
    return this._backend
  }

  get daemon(): DaemonBackend | undefined {
    return this._backend instanceof DaemonBackend ? this._backend : undefined
  }

  /** Runs the CLI in the space, for commands the daemon does not serve (fork, pr). */
  cli(args: string[]): Promise<Record<string, unknown>> {
    const root = this._root ?? this.workspaceDir()
    if (!root) return Promise.reject(new AgentvcError('no_space', 'open a folder with an agentvc space'))
    const cfg = config()
    return cliRunner(cfg.cli ?? cfg.cliSetting, root, 10 * 60_000)(args)
  }

  workspaceDir(): string | undefined {
    return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath
  }

  private setState(s: ConnState) {
    this._state = s
    void vscode.commands.executeCommand('setContext', 'agentvc.state', s)
    this._onDidChangeState.fire(s)
  }

  /** (Re)connects: configured daemon, else our own daemon, else the CLI. */
  async connect(opts: { forceStart?: boolean } = {}): Promise<ConnState> {
    this.closeEvents()
    this.setState('connecting')
    if (runsBesideRemoteWindow()) {
      this.log.appendLine(`the window is remote (${vscode.env.remoteName}) but this extension runs locally`)
      this._backend = undefined
      this.setState('localonly')
      return this._state
    }
    const folders = vscode.workspace.workspaceFolders ?? []
    this._root = undefined
    for (const f of folders) {
      this._root = findSpaceRoot(f.uri.fsPath)
      if (this._root) break
    }
    const cfg = config()

    // 1. A daemon that is already running for this space.
    const configured = new DaemonBackend(cfg.daemonUrl, fetch, 2000)
    try {
      const info = await configured.space()
      if (!this._root || samePath(info.workdir, this._root)) {
        this._root = info.workdir
        const fresh = await this.replaceStale(info.daemon_version, cfg.daemonUrl, cfg.daemon, info.workdir)
        return this.useDaemon(new DaemonBackend(fresh ?? cfg.daemonUrl))
      }
      this.log.appendLine(`agentvcd at ${cfg.daemonUrl} serves ${info.workdir}, not ${this._root}`)
    } catch (e) {
      this.log.appendLine(`no daemon at ${cfg.daemonUrl}: ${String(e)}`)
    }

    if (!this._root) {
      this._backend = undefined
      this.setState(cfg.cli ? 'nospace' : 'nocli')
      return this._state
    }

    // 2. One we start (or already started) for this workspace.
    if (this.child && this.childUrl) {
      try {
        const d = new DaemonBackend(this.childUrl)
        await d.space()
        return this.useDaemon(d)
      } catch {
        this.stopChild()
      }
    }
    if ((cfg.autoStart || opts.forceStart) && cfg.daemon) {
      try {
        const url = await this.startDaemon(cfg.daemon, this._root)
        return this.useDaemon(new DaemonBackend(url))
      } catch (e) {
        this.log.appendLine(`could not start agentvcd: ${String(e)}`)
        if (opts.forceStart) void vscode.window.showErrorMessage(`agentvc: ${errorText(e)}`)
      }
    }

    // 3. The CLI.
    if (!cfg.cli) {
      this.log.appendLine(`agentvc CLI not found (agentvc.cliPath = ${cfg.cliSetting}, PATH and ~/.local/bin searched)`)
      this._backend = undefined
      this.setState('nocli')
      return this._state
    }
    const cli = new CliBackend(cliRunner(cfg.cli, this._root))
    try {
      await cli.attempts()
      this._backend = cli
      this.setState('cli')
      this._onDidChange.fire(undefined)
    } catch (e) {
      this.log.appendLine(`CLI fallback failed: ${String(e)}`)
      this._backend = undefined
      this.setState(e instanceof AgentvcError && e.code === 'no_space' ? 'nospace' : 'offline')
    }
    return this._state
  }

  /** Running daemons already checked against the installed version (url@version). */
  private readonly staleChecked = new Set<string>()

  /**
   * After an upgrade, a daemon left running from before keeps serving its
   * old review UI: the panel then lacks screens the release added (the
   * branch page's tabs went missing that way). Replace it with the installed
   * agentvcd (`agentvcd start` restarts an older background daemon on the
   * same port; agents run in their own processes and carry on). Returns the
   * new daemon's URL, or undefined to keep the running one.
   */
  private async replaceStale(running: string | undefined, url: string, daemon: string | undefined, root: string): Promise<string | undefined> {
    const key = `${url}@${running ?? '?'}`
    if (!daemon || this.staleChecked.has(key)) return undefined
    this.staleChecked.add(key)
    const installed = await run(daemon, ['--version'], root)
      .then((o) => parseVersion(o.stdout))
      .catch(() => undefined)
    if (!staleDaemon(running, installed)) return undefined
    const old = running ? `agentvcd ${running}` : 'An older agentvcd'
    this.log.appendLine(`${old} at ${url} is older than the installed ${installed}; restarting it`)
    const port = new URL(url).port || '7420'
    const out = await run(daemon, ['start', '-C', root, '--port', port, '--json'], root, 90_000).catch((e: { stdout?: string }) => ({ stdout: e.stdout ?? '' }))
    let res: { ok?: boolean; url?: string; error?: { message?: string } } = {}
    try {
      res = JSON.parse(out.stdout.trim().split('\n').pop() ?? '{}') as typeof res
    } catch {
      /* not JSON: reported below */
    }
    if (res.ok && res.url) {
      this.log.appendLine(`restarted agentvcd ${installed} at ${res.url}`)
      void vscode.window.showInformationMessage(`agentvc: restarted agentvcd to the installed ${installed} (it was ${running ?? 'older'}).`)
      return res.url
    }
    this.log.appendLine(`could not restart agentvcd: ${res.error?.message ?? out.stdout}`)
    void vscode.window
      .showWarningMessage(
        `agentvc: ${old} is still running at ${url}, but ${installed} is installed, so the panel shows the old version. Stop it (Ctrl+C in its terminal, or \`agentvcd stop\`), then reconnect.`,
        'Reconnect',
      )
      .then((pick) => {
        if (!pick) return
        this.staleChecked.delete(key)
        void this.connect()
      })
    return undefined
  }

  /**
   * Installs agentvc on this machine (the remote host in a remote window)
   * with the release installer, in a terminal so progress and errors show.
   * On success, sets the folder up when it has no space yet.
   */
  async install(): Promise<boolean> {
    if (runsBesideRemoteWindow()) {
      // The window's terminal opens on the remote host: install agentvc and
      // this extension there, then the window must reload to run that copy.
      const t = vscode.window.createTerminal({ name: 'Install agentvc on the remote host' })
      t.show()
      t.sendText(`${INSTALL_WITH_EXTENSION_COMMAND} && echo 'Done: run "Developer: Reload Window".'`)
      const pick = await vscode.window.showInformationMessage(
        'agentvc: installing agentvc and the extension on the remote host in the terminal. Reload the window when it finishes.',
        'Reload Window',
      )
      if (pick) void vscode.commands.executeCommand('workbench.action.reloadWindow')
      return false
    }
    if (process.platform === 'win32') {
      void vscode.env.openExternal(vscode.Uri.parse('https://github.com/ykirpichev/agentvc/blob/main/docs/install.md'))
      return false
    }
    const folder = vscode.workspace.workspaceFolders?.[0]
    const task = new vscode.Task(
      { type: 'shell', id: 'agentvc.install' },
      folder ?? vscode.TaskScope.Global,
      `Install agentvc on ${machine()}`,
      'agentvc',
      new vscode.ShellExecution(INSTALL_COMMAND),
    )
    task.presentationOptions = { reveal: vscode.TaskRevealKind.Always, panel: vscode.TaskPanelKind.Dedicated, clear: true }
    const exec = await vscode.tasks.executeTask(task)
    const code = await new Promise<number | undefined>((resolve) => {
      const d = vscode.tasks.onDidEndTaskProcess((e) => {
        if (e.execution !== exec) return
        d.dispose()
        resolve(e.exitCode)
      })
    })
    if (code !== 0) {
      void vscode.window.showErrorMessage(`agentvc: the installer failed (exit ${code ?? '?'}); see the terminal.`)
      await this.connect()
      return false
    }
    const state = await this.connect()
    if (state === 'nocli') {
      void vscode.window.showErrorMessage('agentvc: installed, but the CLI is still not found. Set agentvc.cliPath to its full path.')
      return false
    }
    if (state === 'nospace') return this.setUp()
    return true
  }

  /**
   * Creates the space for the open folder (at its git repository's top, so a
   * monorepo subfolder joins the whole checkout) and starts agentvcd.
   */
  async setUp(): Promise<boolean> {
    const folder = this.workspaceDir()
    if (!folder) {
      void vscode.window.showWarningMessage('agentvc: open a folder first.')
      return false
    }
    const cfg = config()
    if (!cfg.cli) return this.install()
    const dir = (await gitTop(folder)) ?? folder
    const ok = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: `Setting up agentvc in ${path.basename(dir)}…` },
      async () => {
        try {
          await cliRunner(cfg.cli!, dir)(['init'])
          this.log.appendLine(`agentvc init in ${dir}`)
        } catch (e) {
          if (!(e instanceof AgentvcError && e.code === 'space_exists')) {
            void vscode.window.showErrorMessage(`agentvc: set up failed: ${errorText(e)}`)
            return false
          }
        }
        return true
      },
    )
    if (!ok) return false
    const state = await this.connect({ forceStart: true })
    return state === 'connected' || state === 'cli'
  }

  private useDaemon(d: DaemonBackend): ConnState {
    this._backend = d
    this.log.appendLine(`connected to agentvcd at ${d.baseUrl} for ${this._root}`)
    this.setState('connected')
    this.openEvents(d)
    this._onDidChange.fire(undefined)
    return this._state
  }

  private childUrl: string | undefined

  private startDaemon(bin: string, root: string): Promise<string> {
    this.stopChild()
    return new Promise((resolve, reject) => {
      const child = spawn(bin, ['--json', '--port', '0', '-C', root], {
        cwd: root,
        stdio: ['ignore', 'pipe', 'pipe'],
      })
      this.child = child
      let buf = ''
      const timer = setTimeout(() => reject(new Error('agentvcd did not start within 10s')), 10_000)
      child.on('error', (e) => {
        clearTimeout(timer)
        this.child = undefined
        reject(e)
      })
      child.stderr?.on('data', (d: Buffer) => this.log.append(`[agentvcd] ${d.toString()}`))
      child.stdout?.on('data', (d: Buffer) => {
        buf += d.toString()
        const nl = buf.indexOf('\n')
        if (nl < 0 || this.childUrl) return
        clearTimeout(timer)
        try {
          const out = JSON.parse(buf.slice(0, nl)) as {
            ok: boolean
            url?: string
            error?: { message: string }
          }
          if (out.ok && out.url) {
            this.childUrl = out.url
            this.log.appendLine(`started agentvcd at ${out.url} (pid ${child.pid})`)
            resolve(out.url)
          } else reject(new Error(out.error?.message ?? 'agentvcd failed to start'))
        } catch (e) {
          reject(e as Error)
        }
      })
      child.on('exit', (code) => {
        this.log.appendLine(`agentvcd exited (${code})`)
        if (this.child === child) {
          this.child = undefined
          this.childUrl = undefined
          if (!this.disposed && this._state === 'connected') void this.connect()
        }
      })
    })
  }

  private stopChild() {
    const c = this.child
    this.child = undefined
    this.childUrl = undefined
    c?.kill()
  }

  /** Signals a change now (after a local action) instead of waiting for the event. */
  poke(): void {
    this.schedule(undefined)
  }

  private schedule(ev: DaemonEvent | undefined) {
    if (this.debounce) clearTimeout(this.debounce)
    this.debounce = setTimeout(() => {
      this.debounce = undefined
      this._onDidChange.fire(ev)
    }, DEBOUNCE_MS)
  }

  /** Keep polling the live board while runs are alive, so spinners and logs move. */
  setLiveRuns(alive: boolean): void {
    if (alive && !this.livePoll && this._state === 'connected') {
      this.livePoll = setInterval(() => this._onDidChange.fire(undefined), LIVE_POLL_MS)
    } else if (!alive && this.livePoll) {
      clearInterval(this.livePoll)
      this.livePoll = undefined
    }
  }

  private openEvents(d: DaemonBackend) {
    this.closeEvents()
    const ws = new WebSocket(d.eventsUrl)
    this.ws = ws
    ws.on('open', () => {
      this.wsBackoff = 1000
    })
    ws.on('message', (data) => {
      let ev: DaemonEvent | undefined
      try {
        ev = JSON.parse(data.toString()) as DaemonEvent
      } catch {
        return
      }
      if (ev.type === 'hello') return
      this.schedule(ev)
    })
    ws.on('error', (e) => this.log.appendLine(`events: ${String(e)}`))
    ws.on('close', () => {
      if (this.ws !== ws || this.disposed) return
      this.ws = undefined
      this.wsRetry = setTimeout(async () => {
        try {
          await d.space()
          this.openEvents(d)
          this.schedule({ type: 'resync' })
        } catch {
          this.wsBackoff = Math.min(this.wsBackoff * 2, 30_000)
          void this.connect()
        }
      }, this.wsBackoff)
    })
  }

  private closeEvents() {
    if (this.wsRetry) clearTimeout(this.wsRetry)
    this.wsRetry = undefined
    const ws = this.ws
    this.ws = undefined
    ws?.removeAllListeners('close')
    ws?.on('error', () => undefined)
    ws?.close()
  }

  dispose(): void {
    this.disposed = true
    this.closeEvents()
    this.setLiveRuns(false)
    if (this.debounce) clearTimeout(this.debounce)
    this.stopChild()
    this._onDidChange.dispose()
    this._onDidChangeState.dispose()
  }
}

/** The top of the git repository holding `dir`, if any. */
function gitTop(dir: string): Promise<string | undefined> {
  return new Promise((resolve) => {
    execFile('git', ['rev-parse', '--show-toplevel'], { cwd: dir }, (err, stdout) => resolve(err ? undefined : stdout.trim() || undefined))
  })
}

function samePath(a: string, b: string): boolean {
  return path.resolve(a) === path.resolve(b)
}

export function errorText(e: unknown): string {
  if (e instanceof AgentvcError) return `${e.message} [${e.code}]`
  return e instanceof Error ? e.message : String(e)
}

/** Run a binary; resolves with its output, rejects (with `stdout` on the error) when it fails. */
function run(bin: string, args: string[], cwd: string, timeout = 10_000): Promise<{ stdout: string }> {
  return new Promise((resolve, reject) => {
    execFile(bin, args, { cwd, timeout }, (err, stdout) => {
      if (err) reject(Object.assign(err, { stdout: String(stdout ?? '') }))
      else resolve({ stdout: String(stdout) })
    })
  })
}
