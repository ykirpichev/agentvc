# Agents: run coding agents on your stacks

`agentvc agent` starts a coding agent on top of any branch of any
workspace's stack, keeps track of it, and puts its work on the stack when
you are happy with it. It is the engine behind the control center in the
review UI (#143). The goal is one person running 10 to 20 agents without
losing track of them.

## The flow

1. Pick a **workspace**, a **branch** of its stack (or main), and optionally
   an older **version** of that branch.
2. Tell the agent what to do:

   ```sh
   agentvc agent start --workspace dates --from iso-dates "Reject dates before 1900, with tests"
   ```

3. The agent works in **its own git worktree on its own branch**, created
   from that point. Your checkout of the workspace is never touched, and
   five agents can start from the same branch.
4. When it stops, agentvc commits what it changed, runs the check command
   and sets its state. `agentvc agent ls` shows what needs you.
5. Review it (`agentvc agent show agN`, or the diff of its branch). Then
   either **land** it or **discard** it:
   - as a new branch: the agent's branch joins the stack on top of the
     start branch (`--new` on `start`; its name is a few words of the
     prompt, e.g. `changes-small-enough-squash`);
   - as a revision (`--revise`): landing makes the agent's commit the start
     branch's new version and restacks the branches above it;
   - left to the prompt (the default, "Follow the prompt" in Start agent): a
     prompt that asks to change the start branch itself (squash, fold,
     reword, amend, fix its review, update its PR or commit message, "this
     branch") revises it; anything else is a new branch on top. The trunk
     always gets a new branch.

   - an agent asked to squash, fold or reword does that to your stack in
     place with `squash_branch` / `fold_branch` (below), whatever its mode.
     An agent that changed no files (it only edited the stack, reviewed, or
     answered) has nothing to land: it closes on its start branch with no
     branch of its own, even with auto-land off, and a reply to it revises
     that branch.

   - an agent asked for several reviews (a stack of PRs) commits each one
     on its own branch with `commit_review` (below), stacked on the one
     before; landing adopts the whole chain onto the stack in order, and
     you submit the PRs from there. Branches it made with plain git in its
     worktree count the same way.

   Landing goes through the workspace's edit queue. If an agent is working
   in that workspace's own checkout, the edit waits until it stops.

6. **Auto-land** (on by default): when a turn ends with its checks passing
   (or there are none), the agent lands by itself, as a new branch or a new
   version as chosen at start, and you go straight to reviewing the branch
   on your stack. Failing checks, failures and stops still wait for you. A
   landing that can't happen (a revised branch moved meanwhile) leaves the
   agent ready for review with the reason. Turn it off per workspace
   (`agentvc workspace agents --auto-land false`, or the Agent settings
   form), or per agent (`agent start --no-auto-land` / `--auto-land`, or the
   "Land automatically" box in Start agent).
7. **Failing PR checks fix themselves** (on by default). When `agentvcd`'s PR
   poller sees the checks of a submitted branch's PR fail (and none still
   running), it starts an agent that revises the branch, with the failing
   checks' summaries and the end of their GitHub Actions logs in its prompt.
   When it finishes with its own checks passing, its fix lands on the branch
   and `stack submit --branch` pushes it to the PR; the checks then run
   again. Guards: one agent per PR head (a new push is a new head), at most
   three per PR (`git config agentvc.agent-fix-checks-tries`), none while the
   branch has local commits the PR lacks or another agent revises it, and
   none when every failing check fails on the trunk's tip too. A fix agent
   counts toward the agent caps (it waits as `queued`), shows under its
   branch with a Stop button on the branch page, and an agent that finds the
   failure is not the branch's doing changes nothing and says why. The branch
   page says why when none was started, and **Fix with an agent** (or
   `agentvc agent fix-checks BRANCH`) starts one by hand. Turn it off per
   workspace with `agentvc workspace agents --fix-checks manual` (or Failing
   checks in Agent settings, or `git config agentvc.agent-fix-checks manual`).
   When a Claude Code session open in your editor works on the branch (see
   [comments.md](comments.md#the-agent-open-in-your-editor)), the failure goes
   to it instead, with the same check output, and it commits and pushes its
   fix with agentvc; if it has not taken it after
   `git config agentvc.agent-editor-wait` minutes (default 10), or the session
   goes away, a fix agent starts after all.
8. **A landed agent keeps listening.** Reply to it, or send review comments
   on the branch its work landed on, and it gets a fresh worktree at that
   branch's tip; its next result lands as a new version of the branch
   (by itself with auto-land). It stays listed while that branch is on the
   stack.
9. **Review comments nobody takes start an agent** (on by default, #280).
   Comments sent to the agent on a branch (Send in the review bar, or
   `agentvc comment send --agent`) where no agent works and no editor session
   takes them within `agentvc.agent-editor-wait` minutes go to a new agent
   that revises the branch, the review in its prompt, as failing checks do.
   An agent still working on the branch gets them when its turn ends instead.
   `agentvcd` checks every PR poll (5 minutes by default). Turn it off with
   `git config agentvc.agent-review-comments manual`.

## In the review UI

- **Sidebar**: each agent is a line under the branch it started from (under
  main for agents started there), with a dot and its state in plain words.
  **Needs you** at the top counts the agents waiting on you; the browser tab
  shows the count too.
- **Home (Needs you)**: one card per agent that waits on you, most urgent
  first. Answer its question, approve or deny a command, land it, send failing
  checks back, or discard it, right on the card. Agents still working are
  listed below with their last step and the slots in use.
- **Branch page** (click a branch or main): **Start agent**, a prompt box
  like the chat composers of Cursor, Claude Code and Codex. Enter starts the
  agent, Shift+Enter adds a line (Cmd/Ctrl+Enter also starts). Chips under
  the prompt pick, for this agent only: the model and its effort (one menu
  grouped by runner; picking a Codex or Cursor model switches the runner;
  "Default" is what you picked in that tool; effort is Claude Code's
  `--effort`, low to max, or Codex's `model_reasoning_effort`, minimal to
  xhigh, and defaults to Claude Code's `effortLevel` /
  `CLAUDE_CODE_EFFORT_LEVEL` or Codex's `config.toml`), the permission level (Claude Code), and
  the result (new branch on top or a new version of this branch, landing by
  itself when checks pass, a check command). The workspace's defaults are
  under **Agent settings**, folded at the bottom of the main page. The page
  also lists the agents started from there.

  The models in that menu come from the tools installed on the machine, not
  from a list in agentvc: Claude Code's own `/model` list (asked with the
  `initialize` request of `claude -p --input-format stream-json`, which
  sends no prompt), Codex's picker (`model/list` of `codex app-server`) and
  `cursor-agent --list-models`. Effort levels follow what the tool says the
  picked model takes. The lists are cached in
  `~/.cache/agentvc/models.json` for six hours and asked again when a tool is
  upgraded or the environment that changes its answer does
  (`ANTHROPIC_BASE_URL`, `CLAUDE_CODE_USE_BEDROCK`, `CODEX_HOME`, ...); a
  tool that failed is asked again after ten minutes. The daemon never waits
  for a tool: it answers with the cache and asks in the background (the menu
  updates on `agent_models_changed`). **Refresh model list** at the bottom of
  the menu, or `agentvc agent models --refresh`, asks again now;
  `agentvc agent models` says for each tool whether it answered, is not
  installed, did not answer (and why), or is not signed in. A tool that is
  missing or does not answer gets a short built-in list (Claude Code's
  aliases) and "Other model…" for any name. The menu and the agent runner
  find the tools the same way: `AGENTVC_CLAUDE` / `AGENTVC_CODEX` /
  `AGENTVC_CURSOR`, then `PATH`, then the usual install folders
  (`~/.local/bin`, `~/.claude/local`, `~/.npm-global/bin`, `~/.bun/bin`,
  `~/.volta/bin`, `~/.cargo/bin`, the newest nvm node, `/opt/homebrew/bin`,
  `/usr/local/bin`); starting an agent whose tool is not found fails at once
  with `runner_not_installed`.
- **Agent page** (`/review/a/agN`): its conversation, time, cost, checks, its
  changes as diffs and its recent steps, with the same actions.

To try it without Claude Code, `integrations/vscode/scripts/demo-workspaces.sh
DIR BINDIR` then `demo-agents.sh DIR BINDIR` start 11 script agents in every
state across three workspaces, plus review comments in every state
([comments.md](comments.md)).

### Conversation, steering and speed

- The agent page shows the conversation like Claude Code or Cursor: every text the agent
  writes, rendered as markdown (headings, tables, lists, code with highlighting), and the
  reply it is writing now as it streams in (Claude Code runs with
  `--include-partial-messages`; the daemon pushes `agent_text` events, ~100 ms behind).
- The conversation stays with the agent after its work lands. The branch its work landed
  on shows it too, with a box to continue it (same Claude Code session, next result lands
  as a new version of that branch).
- While it works, the message box steers it: **Send now** (Enter) interrupts its turn and
  it goes on with your message, keeping what it did and its session; **After this turn**
  (Alt+Enter) queues the message for the end of the turn. Stop sits next to the box.
  CLI: `agentvc agent reply [--now] agN "..."`; API: `POST /api/agents/{id}/reply {text, now}`.
- **What it did** lists every step; a line opens to the whole tool call: the full command
  (paths in the agent's worktree shortened), what it printed and whether it failed, the
  file it read, wrote or edited (as a diff), and the files a command mentions, each with
  *Open* (in your editor) and *Browse* (the agent's worktree in the Code tab). Long
  commands and outputs come shortened; *Show all* loads them in full
  (`GET /api/agents/{id}/tools/{tool_id}`).
- Starting returns at once: the agent's worker checks out its worktree (in parallel,
  `checkout.workers=0`, unless you set `checkout.workers`).

## States

| State | Shown as | Needs you | What you do |
| --- | --- | --- | --- |
| `asking` | Has a question | 1st | `agentvc agent reply agN "..."` |
| `needs_approval` | Needs your OK | 1st | `agentvc agent approve agN` or `deny agN --reason ...` |
| `failed` | Failed | 2nd | read the error, `reply` to try again, or `discard` |
| `tests_failing` | Tests failing | 3rd | `reply` with what to fix, or review anyway |
| `ready` | Ready to review | 4th (5th when stale) | `land` or `discard` |
| `stopped` | Stopped | 4th | `land`, `reply` to continue, or `discard` |
| `queued` | Waiting for a slot | no | nothing: it starts when a slot frees up |
| `running` | Working | no | watch its last step, or `stop` it |
| `landing` | Waiting to land | no | nothing: its landing waits in the workspace's edit queue (an agent works in that checkout); `agentvc workspace cancel REQUEST` takes it back |
| `landed` | Landed | no | review its branch; `reply` (or review comments on that branch) sends it back to revise it |
| `discarded` | | no | kept for history (`ls --all`) |

An agent is **stale** when its start branch moved after the agent started.
It can still land as a new branch, and the stack's restack moves it on top.
A revision of a branch that moved is refused with `branch_moved`.

Landing is all or nothing (#203). It moves (or adds) the branches and
restacks the ones above; only then is the agent `landed` and its worktree
removed. When any step fails, the branches are put back, the agent stays as
it was with its worktree, and the error says why: for example
`branch_missing` (a tracked branch below was deleted), `conflict` (a branch
above conflicts and the workspace's `conflicts` setting does not hand it to
an agent), or `dirty_worktree` (the revised branch is checked out in the
workspace with local changes to the files it changes). When the
workspace's edit queue holds the landing, the agent is `landing`, keeps its
worktree, and `reply`/`discard` get `landing_queued`; once the queued edit
runs it becomes `landed`, or goes back to its earlier state with the reason
in `land_error` if the edit failed or was cancelled. `land_incomplete`
means a later branch of a stack of reviews failed and putting the earlier
ones back failed too (see `agentvc stack undo --list`).

Processes. The runner and the check each run in their own process group,
recorded as the agent's `child_pid`. `stop` sends the group SIGTERM, then
SIGKILL if it is still there after 5 seconds (`AGENTVC_AGENT_GRACE_MS`), so a
runner that ignores SIGTERM or a long check still stops. When an agent's
worker dies, the next read marks it `failed` and kills its runner, and a
`reply` never starts a second runner next to an old one. `landed` and
`discarded` are final: a worker that finishes after a discard leaves it
discarded. The daemon watches open agents only.

Watchdogs. An agent that runs with no output from its runner for
`agentvc.agents-stall-after` (15 minutes) is flagged **stalled**: it stays
`running`, but it shows in Needs you ("no output lately") so you can look
at it or stop it. A runner that is busy in one long tool call (a build)
writes nothing either, which is why it is only a flag. A turn that runs
past `agentvc.agents-turn-timeout` (4 hours, not counting time it waits on
you) is stopped like `stop` would and ends `failed`, saying why.

## Runners

- **Claude Code** (default): `claude -p --output-format stream-json`, run in
  the worktree with agentvc's MCP server attached. Its steps, cost and turns
  are recorded as they stream; while it works, its time and its changes so
  far (uncommitted files included) are live, and its cost arrives when the
  turn ends. Its own MCP tools:
  - `ask_human`: the agent asks one question and waits for your reply;
  - `commit_review`: commits what changed since its last review as one
    review on a new branch stacked on the last, and the agent goes on on
    top of it (`agentvc agent commit <branch> -m <message>` from a
    command runner);
  - `squash_branch` / `fold_branch`: squash a branch of your stack into
    one commit (with a message: reword it), or fold it into the branch
    below so two PRs become one, right away through the workspace's edit
    queue (`agentvc agent squash [BRANCH] [-m MSG]`, `agentvc agent fold
    [BRANCH]`). They default to the branch the agent started from; the
    branches above restack, and `agentvc stack undo` reverses them. When
    the start branch moved and the agent had committed nothing, its
    worktree follows it;
  - `approve`: the permission prompt tool. A command the agent may not run
    on its own becomes an Approve / Deny request instead of a failure.

  Edits are allowed (`--permission-mode acceptEdits`). A reply after it
  stopped resumes the same Claude Code session. `AGENTVC_CLAUDE` names
  another `claude` program.
- **Any command**: `--command "<shell>"` runs that instead. The prompt is in
  `$AGENTVC_AGENT_PROMPT` and each output line becomes a step. It can ask
  you a question with `"$AGENTVC_BIN" agent ask "..."`, which prints your
  answer.

## Settings

Agent settings belong to the **workspace**: each workspace says how agents
started in it run, and every agent started there inherits that. Set them on
the workspace's main page in the review UI (click main under the workspace),
or:

```sh
agentvc workspace agents                                   # show
agentvc workspace agents --runner claude --model opus --check "cargo test" --permissions auto --sandbox true --max 3
agentvc workspace agents --workspace dates --runner codex  # another workspace
agentvc workspace agents --clear                           # back to the defaults
```

| Setting | Values | Meaning |
| --- | --- | --- |
| `runner` | `claude` (default), `codex`, `cursor`, `command` | what runs the agent |
| `command` | shell | for `command`: the prompt is in `$AGENTVC_AGENT_PROMPT` |
| `model` | any | passed to the runner |
| `check` | shell | run when an agent stops; failing makes it "Tests failing" |
| `permissions` | `auto` (default), `edits`, `ask`, `bypass` | Claude Code: auto mode (a safety check approves routine steps, risky ones come to you); edit files and ask before commands; ask before every change; never ask (no checks) |
| `sandbox` | `true`, `false` (default) | Claude Code: run commands in its sandbox, so they write only inside the agent's worktree |
| `max` | number | agents working at once in this workspace; the rest wait |
| `auto_land` | `true` (default), `false` | land finished work with passing checks by itself, or wait for Land |
| `fix_checks` | `agent` (default), `manual` | when a submitted branch's PR checks fail, an agent fixes them and the fix is pushed by itself, or they wait for you |
| `env_files` | files, `none` | ignored files a new agent's worktree gets a copy of (`--env-file`, repeatable; below); unset: `.env` and friends |
| `setup` | shell | run once in each fresh agent worktree before the agent starts (below) |
| `review` | `off` (default), `agent` | a second agent reviews finished work before it lands (below) |
| `reviewer` | a runner | the program that reviews; unset: the `runner` |
| `review_model` | any | the reviewer's model; unset: the agents' when it is the same program |
| `seed` | `auto` (default), `copy`, `hardlink`, `off` | how a new agent's worktree gets the workspace's build and dependency folders (below) |
| `seed_paths` | folders | which folders to seed (`--seed-path`, repeatable); unset: git config `agentvc.seed`, else the usual build folders |
| `build_lock` | `true`, `false` (default) | one build at a time in this space on this machine (below) |
| `build_commands` | programs | build tools that take the lock in agents' worktrees (`--build-command`, repeatable); unset: `cargo make gmake bazel bazelisk buck2 gradle mvn ninja xcodebuild` |

They are kept in the workspace's `stack.json`, so `stack submit` publishes
them with the workspace and other machines see them. A start can override
any of them (`agent start --runner/--model/--check/--permissions/--no-auto-land`, or "Just
for this agent" in the UI). Unset fields fall back to the repo's
`git config` below, then the defaults. (Through a hosted service, now
paused, nobody can set `command`, `check` or `setup` (`remote_shell_off`) or choose
`bypass` (`remote_bypass_off`), even with `--allow-remote-agents`.)

### A folder the app runs in

Git leaves out what it ignores, so a fresh worktree has no `.env` and
nothing installed. Before a new agent starts, its worktree gets:

- **Local files.** `.env`, `.env.*`, `.envrc`, `.dev.vars` and
  `local.properties`, at the top and up to two folders down, or the files you
  name with `env_files` (`none`: nothing). Only files git ignores there are
  copied, so they can't end up in the agent's commit. An agent can read what
  is in them; name other files, or `none`, if one holds a key it shouldn't
  see.
- **A setup command**, if you set one (`setup`, for example `npm ci`). It runs
  once per fresh worktree, after the files above and the build folders below
  are there. If it fails, the agent does not start and shows the error; reply
  to it to try again. Files git tracks that it changes become part of the
  agent's work.
- **Ten ports of its own**, from `$AGENTVC_PORT`, so two agents can run the
  app at once. The agent is told to use them, and the setup and check commands
  see the variable. An app with a fixed port has to read it, for example
  `PORT=$AGENTVC_PORT npm run dev`.

`$AGENTVC_WORKSPACE_DIR` is the checkout the worktree was made from.

```sh
agentvc workspace agents --setup 'npm ci && echo "PORT=$AGENTVC_PORT" >> .env.local'
agentvc workspace agents --env-file .env --env-file 'config/*.key'
```

For the whole repo: `git config agentvc.agent-setup "npm ci"` and
`git config --add agentvc.env-file .env`. `agentvc workspace new` copies the
same local files into a new workspace.

### A second agent reviews

With `review` set to `agent` ("Second opinion" in the settings), an agent's
finished work goes to a reviewer before it lands, once the check command has
passed. The reviewer is a separate run that can only read files. It gets what
you asked for and the diff, and writes comments on the lines
([comments.md](comments.md#a-second-opinion)).

- Problems go back to the agent as its next turn. It fixes them or answers,
  and the reviewer looks again.
- After two such rounds, what is left waits for you: the work does not land by
  itself and says why. A message from you starts the count again.
- Comments marked "Minor:" don't hold the work up. They go along to the branch
  it lands on.
- If the reviewer can't run, the work waits for you too: no review is not a
  good review.

Each finished turn costs one review. Agents of a swarm are left out, since a
swarm has verifiers, and so are conflict resolutions, which you review anyway.

```sh
agentvc workspace agents --review agent                    # the same program reviews
agentvc workspace agents --review agent --reviewer codex   # another one does
```

### Warm builds

An agent's worktree is a fresh checkout, so without help its first build and
install start cold: in a monorepo that can be most of the agent's time. Each
new agent worktree (and a landed agent's fresh one for a follow-up, and a
resolve or fix agent's) is seeded from its workspace's checkout with the same
folders `agentvc workspace new` seeds ([spaces.md](spaces.md#cheap-workspaces)):
`target`, `node_modules` (also in packages one and two levels down), `.venv`,
`build`, `dist`, `.next`, `.turbo`, `.gradle` and friends, when they exist and
git ignores them, or the folders you name.

| `seed` | With copy-on-write (APFS, btrfs, XFS) | Without (ext4, NTFS) |
| --- | --- | --- |
| `auto` (default) | `clonefile` / reflinks: seconds, no extra disk | not seeded; the agent's steps say so |
| `copy` | same | byte-by-byte copy (disk and time grow with the folder) |
| `hardlink` | same | hard links: instant and free, but the folders share files, so a tool that rewrites a file in place (rather than writing a new one) changes the workspace's copy too |
| `off` | nothing | nothing |

The agent's conversation shows what was seeded and how long it took
("Seeded target, node_modules from the workspace in 0.4s (reflink)").
Tracked files are never seeded, so Git LFS files come from the checkout
as usual: worktrees share the repo's LFS object store, so their files are
not downloaded again.

```sh
agentvc workspace agents --seed copy --seed-path target --seed-path 'packages/*/node_modules'
```

### One build at a time (build lock)

Some builds can't run twice on one machine, or two at once would starve
each other. With `build_lock` on, agents of the space take turns:

- the check command runs holding the space's build lock;
- inside the agent's worktree the build tools in `build_commands` go through
  the lock too: small shims first on the agent's `PATH` run
  `agentvc build-lock -- <tool> ...`, for every runner; for Claude Code the
  guard hook also asks the agent to wrap a build it runs directly
  (`"$AGENTVC_BIN" build-lock -- cargo test`), in case its shell profile puts
  the real tool first on `PATH`;
- a waiting agent shows "Waiting for the build lock (held by ...)".

The lock is per space and per machine (`$AGENTVC_HOME/build-locks/<space
id>.lock`), so it covers every checkout folder and agent worktree of the
repo on this machine. It is an OS file lock, released the moment its holder
exits or is killed. Commands run under it get `AGENTVC_BUILD_LOCK_HELD=1`,
so a build tool started by another (`make` running `cargo`) doesn't wait
for itself. You can share it from your own terminal or scripts:

```sh
agentvc workspace agents --build-lock true --build-command bazel --build-command make
agentvc build-lock -- bazel build //...      # waits for agents' builds, then runs
agentvc build-lock --status                  # who holds it
agentvc build-lock --wait 600 -- make        # give up after 10 minutes (code build_lock_busy)
```

Package managers and dev servers are not in the defaults: a long-running
`npm run dev` would hold the lock for as long as it runs.

### Your setup and what agents may do

Claude Code agents reuse your own setup, so they ask as rarely as your
interactive sessions do. Claude Code reads your user settings
(`~/.claude/settings.json`), your user MCP servers and the repo's checked-in
`.claude/settings.json` and `.mcp.json` itself. Because the agent's worktree
is at another path, agentvc passes on what is keyed by the workspace's
checkout: its `.claude/settings.local.json` (allow rules, hooks, env) and its
entry in `~/.claude.json` (local MCP servers, approved `.mcp.json` servers,
`allowedTools`). `CLAUDE_CONFIG_DIR` is honoured.

Guard rails on every Claude Code agent, whatever the level:

- a `PreToolUse` hook (`agentvc agent guard`) refuses file edits outside the
  agent's worktree or inside `.git`;
- `git push` is denied; agentvc commits and lands the work after review;
- the same hook refuses `git commit`, `git checkout -b`, `git switch -c` and
  `gh pr create/merge/edit/ready`, pointing the agent at `commit_review`
  instead, so its reviews reach your stack;
- `permissions.additionalDirectories` and `permissions.defaultMode` from your
  local settings are not passed on.

`agentvc agent permissions` (and *What agents may do* in the UI, at
`/settings/agents`, linked from each workspace's agent settings and each
agent's page) shows, per workspace, the level and where it comes from, the
files and rules agents inherit, their MCP servers, and each open agent's
mode as Claude Code reported it.

Codex runs as `codex exec --full-auto` and Cursor as `cursor-agent -p
--force`; `AGENTVC_CODEX` and `AGENTVC_CURSOR` name other programs.

Repo-wide defaults and the machine's cap:

| `git config` | Default | Meaning |
| --- | --- | --- |
| `agentvc.agent-check` | none | check command run when an agent stops, e.g. `cargo test --workspace` |
| `agentvc.agent-effort` | none | effort level: `--effort` for Claude Code, `model_reasoning_effort` for Codex |
| `agentvc.agent-runner`, `-model`, `-permissions`, `-sandbox`, `-command`, `-auto-land`, `-fix-checks`, `-seed`, `-build-lock` | | defaults for the workspace settings above |
| `agentvc.agent-build-command` | | multi-valued: default build tools that take the build lock |
| `agentvc.seed` | | multi-valued: default folders to seed into new workspaces and agent worktrees |
| `agentvc.agent-editor-wait` | 10 | minutes failing checks wait for the agent open in your editor on the branch to take them before a fix agent starts |
| `agentvc.agent-review-comments` | agent | `manual`: review comments sent to no agent wait for the next one instead of starting one |
| `agentvc.agent-fix-checks-tries` | 3 | fix agents a PR gets by itself, over all its pushes, before failing checks wait for you |
| `agentvc.agents-max` | 8 | safety cap: agents working at once on this machine across all workspaces and repos (slots in `$AGENTVC_HOME/agent-slots`, default `~/.agentvc`); the rest wait as `queued` |
| `agentvc.agents-stall-after` | `15m` | a `running` agent whose runner wrote nothing for this long is marked `stalled` and shows in Needs you; `0` turns it off |
| `agentvc.agents-turn-timeout` | `4h` | a turn that runs longer (time waiting on you not counted) is stopped and the agent fails; `0` turns it off |
| `agentvc.agents-archive-after` | `14d` | landed and discarded agents older than this move to `agents/archive/` (out of `ls --all`; `show agN` still finds them); `0` keeps them |
| `agentvc.agent-worktrees` | `~/.agentvc/worktrees/<repo>-<hash>` | where agent worktrees go (never under `.git`: Claude Code refuses to edit there) |

## Where things live

Each agent is a directory `<git-common-dir>/agentvc/agents/agN/` (moved to
`agents/archive/agN/` once archived) with
`agent.json` (the record), `steps.jsonl`, `output.log` and `answers/`. The
CLI, the daemon, the MCP server inside the agent and the agent's worker
process all read and write the same files. Agent worktrees carry a marker
in their git directory, so they never show up as workspaces.

## Daemon API

Every call that changes something needs the daemon token
(`x-agentvc-token`, from `$AGENTVC_HOME/agentvcd.token`; see
[install](install.md#who-can-use-the-daemon)), so no other local user or
web page can start agents or set their commands.

- `GET /api/agents[?all=1]`: agents newest first, plus `needs_you`,
  `working`, `limit`, `machine` and `can_steer`.
- `POST /api/agents` with `{workspace, from, at?, prompt, mode?: "new"|"revise" (left out: the prompt decides), runner?, model?, check?, permissions?, command?}`.
- `GET /api/agent-models[?refresh=1]`: `{tools: {claude, codex, cursor: {status: "ok"|"not_installed"|"failed"|"asking", error?, refreshing, failed_at?, signed_in?, default_model?, models: [{id, label, detail?, efforts?, default?, resolved?}], default_detail?, source, fetched_at, program, program_mtime}}, refreshing}`, the models each tool offers (`agentvc agent models --json`). It answers at once from the cache; tools that are due are asked in the background and event `agent_models_changed` says when one answered.
- `GET /api/workspaces/{id}/agent-settings`: `{settings, defaults, machine_limit}`; `PUT` (or `POST`) the settings to replace them. `/api/workspaces` also carries each workspace's `agent_settings`.
- `GET /api/agents/{id}`: `{agent, steps}`.
- `POST /api/agents/{id}/reply {text}`, `/approve`, `/deny {reason?}`,
  `/stop`, `/land`, `/discard`.
- Event `agent_changed {agent, state}`; `agent_models_changed` when a tool's
  model list was asked again.

The hosted service is paused; agents are started and answered from the local
UI, editors and CLI. For a self-hosted `agentvc-cloud` (see `deploy/`): calls
that come through it may read agents. Starting,
answering, stopping or landing them from there needs
`agentvcd --cloud ... --allow-remote-agents`, because it runs code on this
machine. Without the flag those calls get `remote_agents_off`, and `GET /api/agents`
says `can_steer: false`, so the hosted UI shows the agents read-only and
says how to allow it.

## Error codes

`prompt_required`, `no_branch`, `bad_ref`, `bad_mode`, `not_in_stack`,
`agent_busy`, `needs_approval`, `no_question`, `no_tool_call`, `reply_required`,
`allow_required`, `not_running`, `not_ready`, `nothing_to_land`,
`branch_moved`, `agent_closed`, `not_an_agent`, `remote_agents_off`,
`bad_setting`, `command_required`, `runner_not_installed` (the runner's
`claude`, `codex` or `cursor-agent` was not found; `AGENTVC_CLAUDE`,
`AGENTVC_CODEX` or `AGENTVC_CURSOR` can name it), `remote_shell_off`, `message_required`,
`bad_branch`, `branch_exists`, `nothing_to_commit`, `landing_queued`,
`land_incomplete`, `build_lock_busy` (`build-lock --wait` ran out),
`command_failed` (`build-lock` could not start the command); a failed landing also passes on the stack's codes
(`branch_missing`, `conflict`, `dirty_worktree`, ...).
