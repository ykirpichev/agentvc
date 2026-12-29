# agentvc

Stacked PRs where every checkout of a repo keeps its own stack, and coding
agents work inside the same review loop as you.

![The review UI: each folder's stack on the left; on the right the agents that wait for you: one needs an OK for a command, one has a question, one failed](docs/img/needs-you.png)

## Try it without touching your code

```sh
curl --retry 5 -fsSL https://raw.githubusercontent.com/ykirpichev/agentvc/main/scripts/get.sh | sh
agentvc demo          # a throwaway repo with stacks and agents; prints a link to open
agentvc demo --stop   # deletes all of it
```

The demo's agents are scripts, so it needs no account and spends nothing
(macOS and Linux). An agent you start in it yourself is your own Claude Code.

## What it is

If you check out one repo in several folders (a monorepo whose build can't
run twice in one folder, one editor window per folder), each folder works
its own stack of PRs. Graphite keeps one stack tree per repo for all of them,
so the windows fight over it. agentvc gives each folder its own stack and
still shows them all together. Three ideas:

- **Space**: the repository, with all its checkouts. Clones of one repo in
  separate folders join the same space on their own (by remote URL), so a
  monorepo checked out five times shows up once.
- **Workspace**: one checkout folder or worktree, usually one editor window,
  with its **own stack** of branches and PRs. Hand branches between
  workspaces with `stack give`; bring a Graphite stack over with
  `stack adopt`.
- **Agent**: a coding agent started on any branch of any workspace. It works
  in its own worktree and asks you when it needs you. You read its diff,
  send line comments back to it, and it lands on the stack as a new branch
  (or a new version of the branch). Failing PR checks go to an agent too.

Ordinary git branches and GitHub PRs throughout, so nobody else on the repo
has to change anything. The basics you would expect from a stacking tool are
there as well: stacks restack themselves when their base moves, conflicts
resolve deterministically or go to a resolve agent for you to accept, and
Git LFS files are handled.

What takes work off you:

- **Agents get a folder the app runs in.** Your build folders and `.env` files, a setup
  command, and ports of its own ([docs](docs/agents.md#a-folder-the-app-runs-in)).
- **A second opinion.** Another agent can review its work first and send it
  back ([docs](docs/agents.md#a-second-agent-reviews)).
- **A merge that finishes by itself.** `agentvc stack merge --when-ready`
  merges the stack PR by PR as the checks pass
  ([docs](docs/stacks.md)).

Status: early, used daily on this repository; a Graphite-free week on a
monorepo is next ([checklist](docs/graphite-free-week.md)).

## Use it on your own repo

```sh
curl --retry 5 -fsSL https://raw.githubusercontent.com/ykirpichev/agentvc/main/scripts/get.sh | sh -s -- --vscode
# agentvc, agentvcd and the VS Code / Cursor extension from the latest release;
# Claude Code and by-hand steps: docs/install.md

cd ~/src/my-repo
agentvcd start                             # review UI at http://localhost:7420, in the background
agentvc stack create my-fix -am "Fix it"   # a branch on this workspace's stack
agentvc stack submit                       # push and open one PR per branch
agentvc agent start --from my-fix "Add tests for the fix"   # an agent on top of it
agentvc agent ls                           # who needs you; answer and review from the UI
```

Finished work whose checks pass lands on your local stack by itself, as a new
branch you can review, send back or undo; nothing is pushed until you submit.
To land by hand instead: `agentvc workspace agents --auto-land false`.

Coming from Graphite: [docs/switch-from-graphite.md](docs/switch-from-graphite.md)
is the guide for the first day, with the `gt` to `agentvc stack` table, and
[docs/graphite-free-week.md](docs/graphite-free-week.md) the checklist for a
week without `gt`.

## Docs

- Stacks, one per workspace: [docs/stacks.md](docs/stacks.md)
- Spaces and workspaces across folders and machines: [docs/spaces.md](docs/spaces.md)
- Swarms, several people's agents on one goal (early): [docs/swarm.md](docs/swarm.md)
- Agents (start, needs you, review, land, permissions): [docs/agents.md](docs/agents.md)
- Conflicts and auto-restack of open PRs: [docs/restack.md](docs/restack.md)
- Attempt history under the hood (several agents racing on one task,
  compare, promote, export): [docs/attempts.md](docs/attempts.md)
- Design: [docs/design.md](docs/design.md); how this repo is built with
  agentvc: [docs/dogfooding.md](docs/dogfooding.md)

Code: [CLI](crates/agentvc-cli), [daemon and API](crates/agentvcd),
[core](crates/agentvc-core), [MCP server](crates/agentvc-mcp),
[review UI](ui), [VS Code / Cursor extension](integrations/vscode),
[Claude Code plugin](integrations/claude-code), [agent skills](skills).

Every command takes `--json` and returns one JSON object; errors carry a
stable `error.code`. `agentvc -h` lists the everyday commands; `agentvc --help`
also names the attempt history, CI and upkeep commands.

## Side panel in Claude

`integrations/claude-desktop` is a Claude Code plugin that shows the review
UI's branch tree in a pane beside the chat (desktop app Code tab or terminal):
main, each window's stack, and agent versions, with the same actions, move
preview, conflict resolver and diffs as the web and VS Code UI, read live from
agentvcd:

```
/plugin install agentvc-panel --marketplace ykirpichev/agentvc
```

See [its README](integrations/claude-desktop/README.md) for the desktop app
steps and options.

## MCP server

`agentvc mcp` serves agentvc to coding agents over the Model Context Protocol
(stdio). By default it offers the stack and review tools: `stack_log`,
`stack_create`, `stack_modify`, `stack_submit`, `stack_sync`, `stack_restack`,
`review_comments`, `reply_comment`, `resolve_comment`. Inside an agent started
from the control center it offers that agent's own tools instead of the stack
edits (`ask_human`, `approve`, `commit_review`, `squash_branch`, `fold_branch`,
plus `stack_log` and the review
tools), since agentvc commits and lands its work. `agentvc mcp --attempts` adds
the attempt-tree tools (`task_new`, `fork`, `snapshot`, `mark`, `promote`,
`log`, `show`, `diff`, `run`, `pr`, `rebase`, `take`, ...) and the resources
`agentvc://tree` and `agentvc://attempt/aN`.

Each tool runs the matching command with `--json` and returns the same JSON,
with `isError` set and the stable `error.code` (for example `conflict`) on
failure. Commands run in the directory the server starts in, or `--space DIR`,
which picks the workspace (and, with `--attempts`, the current attempt).

Claude Code: install the plugin, which bundles the MCP server with the hooks,
slash commands and a skill. See
[integrations/claude-code](integrations/claude-code/README.md):

```sh
claude plugin marketplace add ykirpichev/agentvc
claude plugin install agentvc@agentvc
```

Or just the MCP server, run in the repo: `claude mcp add agentvc -- agentvc mcp`.

Claude Desktop (`claude_desktop_config.json`; Desktop has no working
directory, so pass the space):

```json
{
  "mcpServers": {
    "agentvc": {
      "command": "/path/to/agentvc",
      "args": ["mcp", "--space", "/path/to/your/repo"]
    }
  }
}
```

Cursor: run `agentvc integrate cursor` in the space (see below), or add
`.cursor/mcp.json` by hand:

```json
{
  "mcpServers": {
    "agentvc": {
      "command": "agentvc",
      "args": ["mcp", "--space", "${workspaceFolder}"]
    }
  }
}
```

Try it by hand with the MCP inspector:
`npx @modelcontextprotocol/inspector agentvc mcp`.

## Cursor

```sh
agentvc integrate cursor           # in a space; --json for scripts
agentvc integrate cursor --remove  # revert every file it wrote
```

This writes three files under `.cursor/`, merging into any that exist:

- `mcp.json`: the `agentvc` MCP server, so Cursor's agent can list, fork,
  snapshot and mark attempts.
- `hooks.json`: Cursor hooks. `afterFileEdit` runs `agentvc hook
  cursor-after-file-edit`, which snapshots the attempt whose view holds the
  edited file. `stop` records the end of each agent turn. Snapshots show up in
  the review UI within a second.
- `rules/agentvc.mdc`: an always-on rule describing the attempt workflow,
  including that background and parallel agents each fork their own attempt and
  work only in its view.

`--remove` takes out only agentvc's entries, keeps your own MCP servers, hooks
and rules, and deletes files and directories that are then empty. The command
is written as a bare `agentvc` when that is the binary on `PATH`, so the files
can be committed. Otherwise it is written as an absolute path.

To review attempts inside Cursor, install the VS Code extension
([integrations/vscode](integrations/vscode)): Cursor runs VS Code extensions.

## Build

```sh
(cd ui && npm ci && npm run build)   # the review UI; agentvcd embeds ui/dist
cargo build
cargo run -p agentvc-cli -- --help
cargo test --workspace
```

Without the UI build, `agentvcd` serves a page saying the review UI has not
been built. `scripts/install.sh` does both and installs into `~/.cargo/bin`;
for everyday use, prefer the release install above (`get.sh`, `~/.local/bin`).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option. Unless you state otherwise, any
contribution you submit for inclusion is dual-licensed the same way, without
additional terms.
