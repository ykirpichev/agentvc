# Agent-First Version Control — Design Doc v3

Nov 30, 2026 · Yury Kirpichev · This file is the current version. The v2 draft of Nov 25 is the [Claude Doc](https://claude.ai/artifact/DzNJbFfuaz4tj3xMoLBpQU).

## Summary

We are building a control room for stacked PRs and coding agents on top of ordinary git and GitHub. Three ideas carry it: a **space** (one repo, with all its checkouts), **workspaces** (one checkout folder or worktree each, usually one editor window, each with its **own stack** of branches and PRs), and **agents** started on a branch of a workspace, whose work comes back through a **review loop**: read the diff, send line comments back to the agent, land it on the stack.

v2 put the **tree of agent attempts** and **copy-on-write views that share builds** at the centre. Both still exist, but under the hood: the attempt tree is how agentvc keeps an agent's history ([attempts.md](attempts.md)), and copy-on-write seeding is how a new workspace folder starts warm ([spaces.md](spaces.md)). Agents today run in plain git worktrees whose build folders are not seeded, so "cheap views that share builds" is not a claim we make until that ships.

**Positioning (refreshed Nov 30, 2026).** One control room for every checkout of a repo and every agent working in it, on top of ordinary git branches and GitHub PRs. The part nobody else has is an **independent stack per workspace inside one shared space**: clones and worktrees of one monorepo each keep their own stack of PRs, show up as one space, and hand branches to each other, so several editor windows never fight over one tree. On top of that sits a local agent loop: start an agent from any branch, review its diff with line comments that go back to it, let it land on the stack, and let failing PR checks and conflicts go to an agent by default.

What is no longer a differentiator: auto-restack (GitHub's native stacked PRs rebase the whole stack on the server, and Graphite and `gh stack` restack locally), AI conflict resolution (GitButler 0.21 has `but resolve --ai`), and a worktree per agent (Cursor 3, Claude Code Agent View and Conductor all do it). Cheap copy-on-write views that share builds remain the technical bet, but today agents run in plain git worktrees without build seeding, so the claim holds only once agent worktrees are seeded (see Prior art). The attempt tree stays under the hood ([attempts.md](attempts.md)).

**Who it is for first.** A developer with a large repo (often a monorepo with Git LFS) checked out in several folders, one editor window and one stack of PRs per folder, who also hands work to 3 to 20 coding agents a day and today juggles Graphite's single shared stack, worktrees and PR reviews one by one.

Status: v3, Nov 30, 2026, rewritten to match what ships (v0.2.11) and the competitor check of the same day. Changes from v2: positioning around the stack per workspace and the agent review loop; auto-restack and conflict resolution treated as table stakes; a "Where we are" status per goal; the review UI section describes the shipped UI; GitHub stacked PRs, Graphite 1.8.4, Cursor 3, Claude Code and Conductor added to prior art; the plan points at the Graphite-free trial week. Sections below that still describe v2 intent say so.

## Problem

Git, GitHub and today's build tools assume one human telling one linear story. Agents run a search instead: they try an idea, test it, back off, and run several alternatives at once.

- **Many checkouts, one fighting stack.** The pain that started this: a monorepo checked out in several folders (its build can't run twice in one folder), one editor window and one stack of PRs per folder. Graphite keeps one stack tree per repo, shared by every worktree, so the windows fight to keep it in sync, and separate clones are separate repos with no shared view at all.
- **The search is lost or pollutes history.** Throwaway worktrees and branches discard failed attempts, or bury reviewers in WIP commits. The next agent repeats the same dead ends.
- **Parallel agents are expensive.** Each worktree, clone or jj workspace is a full checkout with its own dependency install and build, so ten agents cost ten environments. A shared working tree (GitButler) avoids that cost but gives up isolation: agents must not touch the same files.
- **Conflicts arrive late.** Two agents editing the same area find out at merge time, after the work is done.
- **Agent context lives outside version control.** Model, prompt, transcript, cost and test results sit in chat logs, if anywhere.
- **Review does not scale with agents.** GitHub shows one PR at a time, as a flat diff. There is no way to put three competing attempts side by side, pick the winner, see why the losers lost, or steer a running agent. Graphite improves stacking and review speed, but still reviews one line of work per PR.
- **Humans can't follow along.** There is no view between "every keystroke" and "final PR" that shows what was tried and why the winner won.

## Goals and non-goals

**Goals**

1. Every agent action is recorded automatically; no explicit commits.
2. Forking an attempt is instant (target under 100 ms) and needs no reinstall or rebuild, on the same host.
3. Failed and competing attempts stay as queryable history, with the reason they lost.
4. Agent context (model, prompt, transcript, cost, test results) is first-class, structured metadata.
5. A human can compare attempts, pick a winner, steer or stop agents, and approve a clean stack, all from one UI and faster than on GitHub.
6. Full interoperability with git and GitHub at the edges.
7. Many projects can evolve independently inside one space, with atomic cross-project changes (after the MVP).

**Non-goals (for now)**

- Replacing GitHub as a hosting platform. We export PRs to it.
- Multi-machine sync and federation.
- Semantic (AST-level) merging.
- Splitting one tightly coupled edit across agents in real time.
- Building our own agent. We run existing ones (Claude Code headless by default, any CLI with `--command`) and integrate with Claude Code, Codex and Cursor through hooks and MCP. (v2 said we would not run agents at all; the control center does, #143.)

## Where we are (Nov 30, 2026)

The goals above are v2's. What ships in v0.2.11 against each, plus the goal that turned out to matter most:

| Goal | State | What ships / what is missing |
| --- | --- | --- |
| Independent stack per workspace, all checkouts of a repo in one space | Shipped | Each folder or worktree has its own stack; clones join one space by remote URL; `stack give` hands branches between them; Graphite stacks import with `stack adopt` ([stacks.md](stacks.md), [spaces.md](spaces.md)). Workspaces on other machines are read-only (#157). |
| 5. Steer and review agents from one UI | Shipped, reshaped | Needs you list, Start agent on any branch, live conversation with steer and stop, diff with line comments sent back to the agent, land as a new branch or a new version, auto-land when checks pass, failing PR checks and conflicts handed to an agent ([agents.md](agents.md), [comments.md](comments.md)). The compare-attempts screens were removed to keep the UI small (#138). |
| 6. Git and GitHub at the edges | Shipped | Ordinary branches, one PR per branch, agent-written PR descriptions, GitHub review comments synced, Git LFS aware. Not yet: GitHub's native stacked PRs as the submit backend. |
| 2. Instant forks without a rebuild | Partial | Attempt views fork with reflinks or overlayfs; `workspace new` seeds build folders copy-on-write. Agent worktrees start cold, and the benchmark (#7) never ran. Next. |
| 3. Failed and competing attempts as history | Shipped, under the hood | The attempt engine (`agentvc task`, `fork`, `promote`, `mcp --attempts`) keeps them; the everyday UI no longer shows them ([attempts.md](attempts.md)). |
| 1, 4. Automatic capture and agent metadata | Partial | Hooks snapshot attempts per tool call; control-center agents commit at the end of each turn and keep their conversation on the landed branch; `annotate` and `check` record notes and test results. No cost tracking. |
| 7. Many projects in one space, atomic cross-project changes | Not started | #113. |

Auto-restack and conflict resolution (deterministic first, then a resolve agent) ship too, but every serious competitor now has them, so they are table stakes rather than the reason to switch. Leases were cut.

## Prior art

Parallel agents on one host are covered by GitButler, jj workspaces, Cursor, Claude Code, Conductor, Lit, container-use and AgentFS, and stacked PRs are now native to GitHub. Nobody combines an independent stack per workspace in a shared space with a local review loop (diff, comments to the agent, land) built for agent work. GitButler is the closest on agent workflow, Graphite on stacks, jj on data model.

What agentvc ships today, as the baseline for the gaps below: one stack per workspace with branch ownership across checkouts of one repo ([spaces.md](spaces.md)); an operation log with undo; conflicts stored as data, deterministic auto-resolve, and a resolve agent by default; overlap warnings between open work; combining work across attempts (`take`); story mode with change IDs and absorb; agents started from the review UI in their own worktree (not yet seeded with build output) that land by themselves when checks pass; line comments on diffs that reach the agent and sync with GitHub PR reviews; failing PR checks handed to a fix agent by default; agent-written PR descriptions; Git LFS-aware capture, merges and conflicts.

| System | What to borrow | Gap for agents |
| --- | --- | --- |
| [GitButler](https://github.com/gitbutlerapp/gitbutler/releases) (0.22, Aug 2026) | One branch per agent session in a shared working tree ([Claude Code hooks](https://docs.gitbutler.com/features/ai-integration/claude-code-hooks)), `but` CLI and agent skill for parallel or stacked sessions, [oplog with undo](https://docs.gitbutler.com/commands/but-oplog), AI conflict resolution (`but resolve --ai`, 0.21), `but land`, GitHub native stacked PRs (0.22) | One repo per project. Agents share one working tree with no isolated views, so their changes must not overlap. Agent metadata is limited to sessions and commit messages. No attempt tree. |
| [jj (Jujutsu)](https://github.com/jj-vcs/jj) | Working copy as a commit, stable change IDs, operation log with undo, conflicts stored as data, git as a backend, [workspaces](https://man.archlinux.org/man/jj-workspace.1.en) | Single repo, no attempt or agent model. Workspaces give parallel working copies, but each is a full checkout with its own install and build. |
| [Lit](https://docs.rs/litvc/latest/lit/) | Git-compatible reimplementation in Rust for agents: JSON output, typed errors, about 30 MCP tools, conflicts as objects, file leasing, agent identity ([announcement](https://nervosys.ai/blog/introducing-lit-dewey-louie)) | No stack per workspace, no copy-on-write views, no review UI. Its file leasing is the idea we tried and cut. |
| Graphite (`gt` 1.8.x) | Stacked PR CLI and review on GitHub, stack-aware merge queue, AI reviewer (Graphite Agent). Since [1.8.4](https://www.graphite.com/docs/cli-changelog) (Apr 2026) commands only affect the current worktree and refuse branches checked out in another ([multiple worktrees](https://graphite.com/docs/multiple-worktrees)) | Still one stack tree per repo: sync and restack run in each worktree, `sync` may move trunk under other worktrees, and separate clones are separate repos. No agent loop of its own. Acquired by Cursor in Dec 2025 ([TechCrunch](https://techcrunch.com/2025/12/19/cursor-continues-acquisition-spree-with-graphite-deal)); `gt` docs now also live under cursor.com. |
| [GitHub stacked PRs](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available) (GA Oct 6, 2026) | Native stacks: each PR based on the one below, server-side cascading rebase, merging the bottom PR rebases the rest, a stack enters the merge queue as one group; `gh stack` CLI (works with worktrees) and an agent skill ([docs](https://docs.github.com/en/pull-requests/get-started/about-stacked-prs)) | The stack lives on the server; no local view across checkouts and no agents. agentvc should submit to it when a repo is enrolled instead of re-implementing retargeting. |
| Cursor 3, Claude Code, Conductor | A worktree per agent: Cursor's Agents Window and cloud agents ([changelog](https://cursor.com/changelog/04-24-26)), Bugbot Autofix pushing fixes to PRs; Claude Code Agent View with worktree isolation and Routines on GitHub events; Conductor (Mac app, Claude Code, Codex, Cursor) | No stack model; stacking is left to `gt` or GitHub. Each agent starts from a fresh worktree with a cold build. Review stays on GitHub or in the tool's chat. |
| [container-use](https://github.com/dagger/container-use) (Dagger, experimental, Apache-2.0) | MCP server that gives each agent its own container on its own git branch (git worktrees); environments are reproducible | Review is `git checkout <branch>`: no compare, comments or land flow. No shared build cache documented, so each environment rebuilds. No stack per workspace. |
| [AgentFS](https://github.com/tursodatabase/agentfs) (Turso, beta, MIT) | Copy-on-write [overlay over a host directory](https://docs.turso.tech/agentfs/guides/overlay) stored in SQLite (FUSE on Linux, NFS on macOS); every file operation recorded and queryable (`agentfs timeline`); snapshot by copying the db | A filesystem, not version control: no git integration, no branches or stacks, no review. Closest neighbour to our views and per-tool-call snapshots. |
| [Sapling](https://github.com/facebook/sapling) (Meta) | Stacked commits, smartlog view, undo; EdenFS as prior art for virtual views | Human workflow, no agent metadata. Monorepo scale only with Meta's server and virtual filesystem. |
| Pijul | Patch theory where independent changes commute | Small ecosystem; git import only, no export. |

Capabilities checked Nov 25, 2026; the GitButler, jj and Lit rows were corrected from v1. container-use and AgentFS added and the baseline refreshed to what is shipped on Nov 28, 2026 (#114). GitHub stacked PRs, Graphite 1.8.4, GitButler 0.21-0.22, Cursor 3, Claude Code and Conductor added Nov 30, 2026; some Claude Code and Conductor details come from third-party reviews.

## Core data model

A space holds projects; work is organized as tasks whose attempts form a tree of automatic snapshots, and humans review changes promoted out of that tree.

![Attempt tree for one task: 4 attempts, 1 promoted](img/attempt-tree.png)

Failed, abandoned and passing attempts all stay in history; only the promoted attempt becomes the changes a human reviews.

| Entity | What it is | Key fields |
| --- | --- | --- |
| Space | One project that humans and agents work on together ([spaces.md](spaces.md)); holds workspaces on any number of machines | Id (from its key), name, key (remote URL or `agentvc.space`) |
| Workspace | An isolated place in a space (a worktree or clone folder on one machine) where one agent or person works without getting in the others' way | Id, name, machine, folder, stack, agent settings |
| Attempt history | One folder's content-addressed store (`.agentvc/`; `Space` in the code) | Views, snapshots, operation log |
| Project | A path-scoped history inside the space that evolves independently | Root path, history, release refs, git remote |
| Task | A unit of intent | Goal, acceptance criteria, owner, budget |
| Attempt | One line of exploration; can fork from any snapshot of any attempt | Parent snapshot, actor (agent, subagent or human), model, prompt ref, outcome |
| Snapshot | Immutable tree state, captured on save, tool call or test run | Tree hash, trigger, timestamp, test results |
| Change | A logical unit with a stable ID that survives rewrites; what humans review | Change ID, summary, rationale, current revision |
| Review | A human decision on one or more attempts or changes | Reviewer, verdict, comments, chosen attempt |
| Operation | Any action on the store, reversible | Actor, op type, before/after state |

**Attempt outcomes:** exploring, passed, failed, abandoned(reason), promoted. Failed and abandoned attempts are kept with their reasons and folded away by default. They are negative knowledge for humans and for the next agent on the task.

**Metadata on every attempt and snapshot:** agent identity, model, transcript link, token and compute cost, tests run and their results, eval scores. Stored as structured, queryable fields, not commit-message conventions.

**Cross-project changes:** a change may span several projects and lands atomically; each project's history records its part. Deferred past the MVP.

**Storage choice for the MVP:** objects (blobs and trees) in a git-compatible object store, so export is a ref update rather than a rewrite. The attempt, snapshot, review and operation records live in SQLite next to it. This keeps git interop cheap and lets the UI run rich queries.

## Versioned filesystem and views

*State, Nov 30:* views and seeding below ship for attempt views (`agentvc fork`) and new workspace folders (`agentvc workspace new --seed`). Agents started from the control center run in plain git worktrees without seeding, so this section is still a plan for them.

Every attempt works in its own copy-on-write view, so forking is instant and parallel agents share one host, one store and one set of build and dependency caches. This is the main technical bet and the clearest gap versus jj workspaces and GitButler.

- **Views.** A view is a base snapshot plus a private writable layer. Forking a view, or forking from any snapshot, is O(1).
- **Mechanisms, in order of preference.** (1) Reflink clones (`FICLONE`) on btrfs, XFS and APFS: the view is a real directory, tools see normal files, and copying a 2 GB `node_modules` or `target/` is near-free. (2) overlayfs on Linux when reflinks are missing: lower layer = the snapshot, upper layer = the attempt's writes. (3) Plain copy as a correctness fallback. FUSE only if all else fails, since it slows builds.
- **Shared build and dependency state.** Ignored directories (`node_modules`, `target/`, `.venv`, build outputs) are cloned along with the source when a view forks, so a child starts warm (with reflinks or a copy; overlayfs layers leave them out, since a frozen copy per fork costs disk that a rebuild does not). Content-hashed caches (sccache, the package manager's store) are shared across views by default.
- **Automatic snapshots.** A watcher (or the agent hook) captures the view's state on tool call, test run or idle; writes are deduplicated by content hash. Ignored directories are not snapshotted.
- **Leases and intents.** Agents may lease paths or declare intent ("editing loader/\*.py"). When two live views touch the same path, both are warned at write time, not at merge time.
- **Conflicts as data.** A conflict is a stored object that can be committed and resolved later; a merge never blocks work.

**Subagent protocol**

1. Parent forks a child view from its current snapshot and hands over a task.
2. Child works and produces an attempt with its metadata.
3. Parent (or a human) accepts, rejects or cherry-picks the result into its own view.

**Make-or-break benchmark (milestone 1):** fork time, disk added per fork, and the first incremental build in a forked view, versus `git worktree add` plus a fresh install and build, on two real repos (a Rust workspace and a Node monorepo).

## Agent interface

Agents use an MCP server, a CLI with `--json` output, or hooks; every call returns structured data, errors carry codes, and nothing prompts for input.

| Operation | Purpose |
| --- | --- |
| `task.create(goal, criteria)` | Open a task |
| `attempt.fork(from_snapshot)` | Start an attempt in a new view; returns its path |
| `attempt.snapshot(trigger)` | Record the current state (usually automatic) |
| `attempt.annotate(notes, metadata)` | Record reasoning, model, cost, test results |
| `attempt.abandon(reason)` | Close an attempt, keeping it for history |
| `attempt.promote()` | Turn the attempt into reviewable changes |
| `compare(a, b, ...)` | Diff, test results and cost of several attempts |
| `lease(paths)` / `release(paths)` | Declare intent on paths |
| `query(...)` | Search history and metadata |
| `undo(op_id)` | Reverse any operation |
| `inbox.wait()` | Block until a human steers, approves or rejects |

Example query: "attempts on this task that touched x.py and passed the integration tests."

**Integrations.** Claude Code hooks (PreToolUse, PostToolUse, Stop) snapshot automatically and tag each snapshot with session, model and cost, the way GitButler's hooks create branches. A generic wrapper (`agentvc run -- <agent command>`) forks a view, runs any agent inside it, and records the outcome.

## Human control and review UI

The UI is half the product: a local web app where one person can run a fleet of agents, review what they did, send them back with comments, and ship clean stacks, without opening GitHub until the PR already looks right.

**What ships (Nov 30).** One UI in the browser, the VS Code / Cursor side bar and panel, and a Claude Code pane, all served by `agentvcd`:

- **Sidebar:** the space, then each workspace with its stack drawn like `gt log` (newest on top, main at the bottom), PR and check status per branch, agents under the branch they started from, idle workspaces folded. Drag a branch to move it.
- **Needs you:** agents asking a question, waiting for approval, failed, with failing tests, or ready, in that order.
- **Branch page:** a stepper that offers the next step (Commit, Submit for review, Push update, Merge) and tabs for Conversation (the agent's turns, streamed, with a box to steer it), Changes (the diff, with line comments that go to the agent or the PR) and Checks.
- **Start agent:** a composer with chips for model (with effort), permissions and result (new branch on top, or revise this branch); per-workspace agent settings.
- **Clashes:** restack, sync, move and land conflicts go to a resolve agent; you review its resolution and accept it, or settle the clash by hand in place.

The design principles below still hold. The screen list after them is v2's plan: Inbox became Needs you, the task view and compare were cut (#138), the live board became the agent lines in the sidebar, and story mode lives on in `agentvc story` for attempt exports.

**Why GitHub falls short.** A PR is one line of work shown as a flat diff. It has no notion of competing attempts, no record of what was tried and rejected, no per-agent provenance, and no way to steer a running agent. Graphite fixes stacking and adds a fast inbox, but the unit is still one PR. We make the unit a *task with its attempts*.

**Design principles**

- **Decide, don't read.** Every screen ends in a decision: pick, steer, retry, abandon, approve. The default view shows what differs and what it costs, not every line.
- **Summary first, diff on demand.** Agent-written summaries, test status and risk flags come first; the full diff is one keypress away.
- **Provenance everywhere.** Every hunk can be traced to the attempt, agent, model, prompt and transcript turn that produced it.
- **Keyboard-first and fast.** j/k to move, enter to open, `p` to pick, `x` to abandon. Pages render in under 100 ms on a 5,000-line diff.
- **Local-first.** The UI is served by the daemon on localhost and works offline; GitHub is a publish target.

**Screens**

1. **Inbox.** Everything waiting on a human, ranked: attempts ready to compare, agents blocked on a question, conflicts and lease clashes, failed runs. Each row shows task, attempt count, best test result and total cost.
2. **Task view with the attempt tree.** Attempts as a branching tree, colored by outcome, dead ends folded, the promoted path highlighted. Selecting any node opens its diff, test results and transcript.
3. **Compare.** Two to four attempts in columns: per-file diffs aligned across attempts, tests passed and failed, lines changed, cost, time, and the agent's own summary. Files where the attempts agree collapse; files where they differ expand. One action picks the winner, and you can also cherry-pick hunks from a loser into the winner.
4. **Story mode.** The winning attempt compressed into a stack of logical changes, Graphite-style, each with what changed, why, and which alternatives were rejected and why. This is what gets exported as PRs.
5. **Live board.** Every running agent across projects: its view, current step, files touched, lease warnings and spend so far. Actions: pause, stop, send a hint, fork a sibling with a different prompt or model.
6. **Timeline and undo.** The operation log as a timeline; any operation can be reversed from the UI.

**Review actions and what they do to the model**

| Action | Effect |
| --- | --- |
| Pick winner | Winner becomes `promoted`; siblings become `abandoned(lost to <id>)` with the reviewer's note |
| Cherry-pick hunk | Creates a new snapshot on the winner, provenance points at the source attempt |
| Steer | Sends a message to the running agent through `inbox.wait()` and records it on the attempt |
| Retry with a variant | Forks a sibling attempt from the same parent with a new prompt or model |
| Approve stack | Exports the story-mode stack as GitHub PRs, or merges locally |
| Comment on a line | Stored as review data, visible to the next agent as context |

**Per-agent provenance.** Blame works at the attempt level: hover a line to see agent, model, prompt, transcript turn, and the reviewer who accepted it. Filters answer questions such as "everything model X wrote this week that I later reverted".

**Beyond GitHub, round-trip.** Exported PRs carry a link back to the attempt tree, and review comments made on GitHub sync back into the change's history, so teammates who stay on GitHub lose nothing.

## Git interop

Git is an import and export format, not the core model.

- **Import** an existing repo as a project; its `HEAD` becomes the root snapshot.
- **Export** a promoted stack as clean git commits on a branch, then as GitHub PRs (one per change, stacked), with a link back to the attempt tree in each PR body.
- **Round-trip** review comments and new commits from GitHub back into the change's history.
- **Adoption path:** one developer uses it locally while the team keeps using GitHub, as jj users do today.

**Build integration (later):** snapshots are content-addressed, so a result such as "tree X passed suite Y" can be cached and reused by any attempt that reaches the same tree, and tests can be selected by what changed between sibling attempts.

## Architecture and tech stack

One local daemon written in Rust owns the store and the views; agents, the CLI and the web UI are thin clients of its API.

```mermaid
flowchart TB
  agents["Coding agents<br/>Claude Code hooks, agentvc run"] --> api
  cli["agentvc CLI<br/>humans and scripts, --json"] --> api
  ui["Review web UI<br/>React + TypeScript, localhost"] --> api
  subgraph daemon["agentvcd daemon (Rust)"]
    api["HTTP + WebSocket API, MCP server"]
    api --> model["Attempt model<br/>tasks, attempts, snapshots, op log"]
    api --> views["View manager<br/>reflink, overlayfs or copy"]
    api --> git["Git interop<br/>import, export as PRs"]
  end
  model --> store[("Store<br/>git objects + SQLite")]
  views --> disk[("Views on disk<br/>one directory per attempt")]
  git --> gh["GitHub"]
```

The view manager is the main technical bet; the attempt model and git interop reuse proven pieces.

| Layer | Choice | Why |
| --- | --- | --- |
| Core, daemon, CLI | Rust, cargo workspace (`agentvc-core`, `agentvc-cli`, later `agentvcd`) | Filesystem and storage performance; reuse `gix` and possibly `jj-lib`; the ecosystem jj, GitButler and Lit already use |
| Metadata | SQLite via `rusqlite` | Rich queries for the UI, single file, no server |
| Objects | git object format via `gix` | Export to GitHub is a ref update, not a rewrite |
| Views | `FICLONE` reflinks, overlayfs, copy fallback | Fastest available mechanism per filesystem |
| API | HTTP + WebSocket (`axum`), MCP server | UI live updates; agent tool calls |
| Review UI | React + TypeScript (Vite), Monaco-based diff view | Rich diff and compare views; served by the daemon on localhost |

## Phased plan and MVP

**Where the plan went (Nov 30).** M1 to M6 below shipped except the M1 benchmark (#7). Use on Yury's own projects then pulled the plan toward stacks per workspace and the agent review loop, and the milestones were redrawn (Nov 27): usable daily, then a **one-week Graphite-free trial** on Yury's monorepo (checklist: [graphite-free-week.md](graphite-free-week.md)), then agents first-class, then monorepo teams, then going public. Next, from the Nov 30 competitor check: run the trial week with a feature freeze; submit through GitHub's native stacked PRs where a repo has them; seed agent worktrees copy-on-write and serialize builds that can't run twice, then run #7 and only then claim shared builds; bring the editor's own agent (Cursor, Claude Code) into the same review loop. The rest of this section is v2's plan, kept for history.

The MVP is "many agents on one machine, one repo, reviewed in our UI, shipped as GitHub PRs". It proves the two bets (cheap views, attempt-centric review) before anything distributed or multi-project.

**MVP definition.** One developer imports a git repo, launches 3 to 10 agents on a task, each in its own copy-on-write view, compares their attempts side by side in the web UI, picks a winner, and exports it as a GitHub PR.

**MVP success criteria**

- Fork a view of a repo with 1 GB of dependencies and build output in under 100 ms, adding under 10 MB of disk.
- First incremental build in a forked view within 10% of a warm build in the parent.
- Review three competing attempts and ship the winner in under 5 minutes, versus a baseline on GitHub.

**Milestones**

1. **M1 Core and views.** Rust workspace, store (git objects plus SQLite metadata), task/attempt/snapshot model, view forking with reflink, overlay and copy backends, CLI (`init`, `task`, `fork`, `snapshot`, `abandon`, `log`), benchmark harness against `git worktree`.
2. **M2 Agent capture.** Claude Code hooks and `agentvc run -- <cmd>` wrapper; automatic snapshots with model, cost and test metadata; operation log with undo.
3. **M3 Review UI v1.** Daemon with HTTP API; web app with Inbox, Task view with attempt tree, Compare for 2 to 4 attempts, and Pick winner.
4. **M4 Ship to GitHub.** Export the winner as clean commits and a PR, with a link back to the attempt tree.
5. **M5 Dogfood.** Build agentvc with agentvc for two weeks; measure fork time, disk, review time; fix what hurts.
6. **M6 Editor and agent integrations** (first post-MVP milestone). An MCP server (`agentvc mcp`, #33) that every integration builds on; a Claude Code plugin bundling hooks, MCP and slash commands, with Claude Desktop through MCP (#34); Cursor setup with MCP, rules and snapshot capture (#35); and a VS Code extension, which also runs in Cursor, with the attempt tree, native diff compare and pick winner (#36).

**After the MVP**

- **Phase 2, steer and explain:** Story mode stacks, Live board with pause, hint and fork-a-variant, leases and write-time conflict warnings, per-agent blame, GitHub comment round-trip.
- **Phase 3, scale out:** multi-project spaces with atomic cross-project changes, cached test results per tree, team mode with a shared review server, then multi-machine sync.

**Deferred:** semantic merge, multi-tenant hosting, our own build system.

## Risks and open questions

| Risk | Mitigation |
| --- | --- |
| GitButler or jj adds CoW views and an attempt tree | Move fast on the review UI, which is the hardest part to copy; stay git-compatible so switching costs stay low |
| GitHub native stacks and Graphite per-worktree mode make stacking a commodity | Build on GitHub's stacks rather than against them; compete on many checkouts in one space and the agent loop, not on restack |
| Positioning promises shared builds before agents get them | Claim only what ships: workspace seeding yes, agent worktrees after they are seeded and #7 has numbers |
| Filesystem overhead slows builds | Reflinks first, overlayfs second; benchmark in M1 before building on top |
| Reflinks missing on common setups (ext4, Docker overlay) | overlayfs backend; document a btrfs/XFS loop-mount setup |
| Storage growth from automatic snapshots | Content dedup; garbage-collect abandoned attempts' trees after a retention period, keeping their metadata |
| Teams won't adopt a new VCS | Flawless git export; works for one developer without team buy-in |
| Concurrent edits to the same file | Isolated views by default; leases and write-time warnings in phase 2 |
| Security of agents sharing a host | Per-view sandboxing; leases scoped by path |

**Open questions**

- [ ] How are projects defined: path prefix only, or arbitrary path sets?
- [ ] Which triggers create snapshots, and how fine-grained should they be?
- [ ] Where do transcripts live: inside the store or linked externally?
- [ ] Open source core plus hosted UI, or something else?
- [ ] Desktop app (Tauri) wrapper for the UI, or browser only?
- [ ] Name: "agentvc" is a working name.
