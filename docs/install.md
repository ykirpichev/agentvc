# Install agentvc

Four pieces. You need the first one; add the others for the editors you use.
Each works on its own and they all talk to the same local daemon.

## 1. The CLI and the review UI (agentvc + agentvcd)

macOS or Linux:

```sh
curl --retry 5 -fsSL https://raw.githubusercontent.com/ykirpichev/agentvc/main/scripts/get.sh | sh
```

That downloads the latest release for your machine into `~/.local/bin`
(set `AGENTVC_INSTALL_DIR` to change it) and says if that folder is not on
your `PATH`. Run it again to upgrade. Add `-s -- --vscode` to also install
the editor extension into every VS Code, Cursor and Antigravity IDE it finds.

By hand, or on Windows: download `agentvc-<version>-<target>.tar.gz` (`.zip`
on Windows) from the [latest release](https://github.com/ykirpichev/agentvc/releases/latest),
unpack it, and put `agentvc` and `agentvcd` on your `PATH`. On macOS, if the
binaries were downloaded with a browser, clear the quarantine flag once:
`xattr -d com.apple.quarantine agentvc agentvcd`.

Then, in each repository:

```sh
cd ~/src/my-repo
agentvcd start              # review UI on http://localhost:7420, in the background
agentvc stack create my-fix -am "Fix it"   # or start work from the UI
```

Check it with `agentvc --version`.

To look around first, `agentvc demo` makes a throwaway repo with stacks, agents
and review comments in your temp folder, with agentvc settings of its own, and
prints the link of its review UI (macOS and Linux). `agentvc demo --stop`
deletes it.

### Running the daemon

`agentvcd start` runs the daemon for the repository you are in in the
background and returns once it listens (or says why it could not, e.g.
`port_in_use`: pass `--port N`, or `--port 0` for any free port). It takes the
same options as plain `agentvcd`, which runs in the foreground until Ctrl+C.

```sh
agentvcd status             # running? pid, URL and log file
agentvcd stop               # SIGTERM, then SIGKILL after --timeout-secs (default 10)
```

Each takes `--json` and `-C DIR`; errors carry stable codes (`already_running`,
`not_running`, `port_in_use`, `start_failed`, `stop_failed`). The pidfile and
log live outside the repository, in `$AGENTVC_HOME/daemons/<folder>-<id>/`
(`agentvcd.pid`, `agentvcd.log`), one per checkout, so each clone of a repo
can run its own daemon on its own port. A pidfile left behind by a daemon that
died is ignored and removed. On Windows `stop` ends the process with
`taskkill /F`.

### Who can use the daemon

`agentvcd` listens on 127.0.0.1 only and answers only requests addressed to
`localhost`, `127.0.0.1` or `[::1]` (the `Host` header, nothing else in it)
whose `Origin`, when there is one, is the daemon itself: other websites and
pages on other localhost ports get `forbidden_host` or `forbidden_origin`.
Reads and the UI's pages need nothing more. Anything that changes the space
or runs code (every `POST`, `PUT`, `PATCH` and `DELETE`, including starting
agents) also needs the daemon token in an `x-agentvc-token` header, else
`401 token_required` (or `403 bad_token`). The token is in
`$AGENTVC_HOME/agentvcd.token` (default `~/.agentvc/agentvcd.token`, mode
600), made on first start and shared by your daemons. The review UI's pages
carry it (other sites cannot read them: the `Host` check stops DNS rebinding
and agentvcd sends no CORS headers); the VS Code / Cursor extension and the
Claude panel read the file, and so can scripts:

```sh
curl -X POST -H "x-agentvc-token: $(cat ~/.agentvc/agentvcd.token)" \
  localhost:7420/api/attempts/a3/mark -d '{"status":"passed"}' -H 'content-type: application/json'
```

Delete the file and restart `agentvcd` to change the token, then reload open
review tabs. The token keeps web pages out; it does not stop other programs
that can reach the port, which can read a page as well.

## 2. VS Code

Download `agentvc.vsix` from the [latest release](https://github.com/ykirpichev/agentvc/releases/latest), then:

```sh
code --install-extension agentvc.vsix
```

(or *Extensions → … → Install from VSIX…*). The agentvc icon in the activity
bar opens the Branches panel; it starts `agentvcd` for you when it is not
running.

## 3. Cursor

Install the same file (the extension is not on Open VSX yet):

```sh
cursor --install-extension agentvc.vsix
```

### Antigravity

Not tried with the real app yet: written from Google's docs, so please report
what does not work.

- **Antigravity IDE** is a VS Code fork and takes the same file
  (`antigravity-ide --install-extension agentvc.vsix`; `get.sh --vscode` does
  it). The Antigravity app that only runs agents has no extensions: use the
  review UI in a browser next to it.
- **Its agent, and the `agy` CLI**: run `agentvc integrate antigravity` in each
  checkout. It writes the agentvc MCP server to `.agents/mcp_config.json` (kept
  out of git, since it names this folder) and a rule to
  `.agents/rules/agentvc.md`, next to what is already there. `--remove` reverts
  both.
- **Agents started by agentvc** can run `agy` as the workspace's command:

  ```sh
  agentvc workspace agents --runner command \
    --command 'agy -p "$AGENTVC_AGENT_PROMPT" --dangerously-skip-permissions'
  ```

  Without that flag `agy -p` skips every action it would have to ask about, so
  the agent can end without a change. With it nothing is asked and nothing is
  sandboxed; `--sandbox` restricts its terminal commands. Or allow what it
  needs under `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`.

## 4. Claude Code and Claude for Mac

Two plugins: `agentvc` adds the MCP server, hooks, slash commands and a skill;
`agentvc-panel` shows your branch tree in a pane beside the chat. They work in
the terminal and in the **Code** tab of the Claude desktop app, which reads the
same `~/.claude` settings. From a shell:

```sh
claude plugin marketplace add ykirpichev/agentvc
claude plugin install agentvc@agentvc          # MCP server, hooks, commands
claude plugin install agentvc-panel@agentvc    # the branch tree pane
```

or at a Claude Code prompt: `/plugin marketplace add ykirpichev/agentvc`,
then `/plugin install agentvc@agentvc` and `/plugin install agentvc-panel@agentvc`.
Both need `agentvc` on your `PATH` and the panel needs `agentvcd` running in
the repository.

To check: open a session on the repository (in the desktop app, a local
session in the Code tab; **+** next to the prompt box, then **Plugins →
Manage plugins** lists both). `/mcp` shows the `agentvc` server and
`/agentvc` opens the pane.

To upgrade, refresh the marketplace, then each plugin, then start a new
session (or run `/reload-plugins`):

```sh
claude plugin marketplace update agentvc
claude plugin update agentvc@agentvc
claude plugin update agentvc-panel@agentvc
```

Both plugins carry the release's version. Through 0.2.12 the panel stayed at
0.3.0, so `plugin update` kept an old copy: uninstall it
(`claude plugin uninstall agentvc-panel@agentvc`) and install it again once.

The release also has the two plugins as zips
(`agentvc-claude-code-plugin.zip`, `agentvc-claude-panel-plugin.zip`) for
offline installs: unzip and run `claude --plugin-dir <folder>`.

Just the MCP server, without the plugin: `claude mcp add agentvc -- agentvc mcp`.

### The Chat tab of Claude for Mac

Plugins do not load in the Chat tab, but the MCP server does. In the app,
**Settings → Developer → Edit Config**, add this under `mcpServers` and
restart the app. Use full paths: the app does not see your shell's `PATH`.

```json
"agentvc": {
  "command": "/Users/YOU/.local/bin/agentvc",
  "args": ["mcp", "--space", "/Users/YOU/path/to/repo"]
}
```

## Coming from Graphite

[docs/switch-from-graphite.md](https://github.com/ykirpichev/agentvc/blob/main/docs/switch-from-graphite.md)
has the day-one steps and the `gt` to `agentvc stack` table.
