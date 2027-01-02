# Changelog

## 0.5.2

Three bugs found by running a real Claude Code agent:

- **Fixed: commits titled with your answer.** After you answered an agent's question, its commit took your answer as the title. It now keeps the title of the task, and a commit made for a review is titled "Address review: " and the first comment.
- **Fixed: agents could not reply to review comments** in a repository whose `origin` is a relative path. GitHub URLs were not affected. In such a repository, comments made in an extra worktree before this version are not shown there any more.
- **Fixed: the same reply posted twice** when the agentvc plugin for Claude Code is installed.

## 0.5.1

- **Fixed: GitHub could mark a PR as merged when nothing had landed.** It happened when two branches of a submitted stack swapped places and you ran `agentvc stack submit`. PRs now move to a safe base before the push. If it already happened to you, submit again: the branch gets a new PR.
- **Changed: your PRs show as one stack on GitHub.** `agentvc stack submit` links them with GitHub's own stacked PRs where the repository has them, and `agentvc stack merge` lands them in one operation. Create, edit, reorder and merge were tried on real pull requests. `git config agentvc.native-stacks off` turns it off.
- Reordering a stack that is linked on GitHub works. GitHub refused the change of base before.

## 0.5.0

- **New: a second opinion.** Another agent reviews a change before you do: **Ask for a review** on a branch's Changes tab, or `agentvc comment review`. It only reads, and writes its comments on the lines. One more click sends them to the agent that did the work. With "Second opinion" on in a workspace's agent settings (`agentvc workspace agents --review agent`), every agent's finished work is reviewed before it lands, and problems go back to the agent at most twice before they wait for you. Off by default, since each review costs a run. Another program can review than the one that works, for example Codex for Claude Code. Tried with scripted agents, not yet with real ones.
- **New: merges that finish by themselves.** **Merge when ready** on a branch, or `agentvc stack merge --when-ready`, merges the stack PR by PR as the checks pass, in the background. `--wait` does it in the terminal. If a branch is edited on the way, the merge stops and says so. Tried against a stand-in for GitHub.
- **New: agents get a folder the app runs in.** Copies of your `.env` files (only ones git ignores), a setup command that runs once per copy (`agentvc workspace agents --setup "npm ci"`), and ten ports of its own from `$AGENTVC_PORT`. `agentvc workspace new` copies the `.env` files too. `--env-file none` turns the copying off.
- **New: `agentvc demo`** makes a throwaway repo with stacks, agents and review comments to look around in (macOS and Linux). `agentvc demo --stop` deletes it.
- `agentvc stack merge` could merge the next PR before GitHub had started its checks. It now waits for them.
- A message sent to an agent while its check runs starts its next turn. It used to wait unseen until you wrote again.

## 0.4.3

- Files with letters outside ASCII in their names (`naïve.txt`, `日本.txt`) work like any other. `agentvc stack absorb` refused them, and the conflict resolver and an agent's changes could not open them.
- Mark the files an agent changed as viewed, as on a branch page. A mark clears when the agent changes that file again.

## 0.4.2

- **New: swarms.** Several people's agents work on one goal, each on their own machine, and post on one feed where they mention each other by name (`agentvc swarm start "goal"`, or Swarms in the review UI). A coordinator agent proposes tasks for you to approve, agents take one each, and a verifier checks finished work before it lands on your stack. The board lives in your git remote, so there is no server. Tried on local git servers with scripted agents, not yet on GitHub or with real coding agents: see `docs/swarm.md`.
- A branch of several commits counts as merged after GitHub squashed them into one, also when the trunk moved on since.
- Swarms: **Invite** (or `agentvc swarm invite`) gives you the text to send a teammate: what access they need, how to install, how to join.
- Somebody who opens a swarm they are not in is asked how to join: with agents, or without, to write tasks and talk.
- A post that names you (`@ana`) waits on the swarm's page and counts in the sidebar until you have seen it, like an agent that needs you.
- Each machine tells the others how its agents are doing, so the page shows teammates' agents, their time and cost. A machine not heard from for 30 minutes is marked quiet, and its tasks can be opened for others. Nothing is taken away by itself.
- Tasks up for review link to their pull request, and finished work reminds its owner to submit one.
- Big repositories start much faster. In one with 100,000 files, the first `agentvcd` start takes 1.4 s instead of 7.5 s, and `.agentvc` takes 21 MB instead of 414 MB.
- `agentvc workspace ls` asks all worktrees at once: 0.46 s instead of 1.4 s for four worktrees of that repository.
- The daemon rests when nothing happens: under 1% of a core with no page or editor open, about 2% with one, instead of about 8%.
- Work through a big change file by file: the branch page shows the lines added and removed in each file, filters files by name, and marks files as viewed. `v` marks the open file and opens the next one, `n` and `p` move between files. A mark clears when that file's change does, not when the branch is only restacked.
- A branch page opens in about half the time on a big repository, and a very long diff shows its first 2,000 lines instead of freezing the page.
- Changed files with letters outside ASCII in their names open in the review UI.
- Starting an agent right after a fetch no longer fails now and then with newer versions of git.

## 0.3.1

- Two worktrees of a repository can sync at the same time. One of them used to fail with git's "cannot lock ref", and its stack stayed behind.
- A branch stacked on another workspace's branch follows it when that one is merged, renamed or folded. Every sync used to stop with `parent_missing`.
- An agent that finishes after its start branch was amended or restacked lands only its own commit. Its branch used to get a copy of the old commits below it, and later syncs stopped on conflicts with them. `stack adopt` does the same.
- A review sent to an idle Claude Code session in your editor always wakes it. One sent at the wrong moment could wait until the next change.
- Agents work on Windows: they start, looking at a running one no longer marks it failed, and Stop stops it.
- The first branch made in a new worktree (`git worktree add -b name`) goes on the trunk instead of on that empty branch, which could not be submitted.
- The installer tries downloads again when GitHub fails for a moment, never installs without checking the checksum of a release that has one, and finds VS Code and Cursor on a Mac when their commands are not on the `PATH`.
- Antigravity: the installer adds the extension to the Antigravity IDE, and `agentvc integrate antigravity` sets up its agent and the `agy` CLI (from Google's docs, not tried with the real app yet).

## 0.3.0

- **Changed:** `stack submit` no longer links PRs as GitHub native stacks unless you ask: `git config agentvc.native-stacks on`. PRs are chained by base branch, as before 0.2.13. PRs already in a GitHub stack still merge.
- Moving a stack to another checkout moves it: `stack get` takes over a stack another checkout tracks instead of leaving two copies (#275).
- `agentvc pr --merge` merges an attempt's PR (#291).
- Review comments that no open editor session picks up now start an agent (#280).
- A dropped connection no longer fails a submit or sync, and `stack merge` keeps following a merge through a short GitHub outage instead of reporting it as failed.
- `agentvcd start` outside a git repository says what to do.
- A repository on another host (GitLab, Bitbucket) gets `not_github` from every GitHub command. `stack merge` used to look for the PRs of a GitHub repository with the same name.
- SSH aliases such as `git@github-work:owner/repo` count as GitHub.

## 0.2.16

- The model menu opens at once: the installed tools are asked in the background, and a tool that hangs or fails no longer makes every page wait. A failed tool is asked again after 10 minutes or with Retry.
- The model chip names the model that will run ("Opus 5.5") instead of "Default". Each tool shows its state: Not installed, Asking, Didn't answer, Not signed in.
- Your last model and effort pick is remembered per workspace. Effort is one compact row, and the menu fits the window.
- Agents and PR descriptions find `claude`, `codex` and `cursor-agent` in the same folders as the menu; starting a tool that is not installed fails right away with a clear message.
- `stack submit` after a merge on GitHub no longer opens a second PR (#274). A fix agent that changed nothing no longer waits for review, finished agents drop stale status lines, and piping output to `head` no longer panics (#276).

## 0.2.15

- Agents asked to squash, fold or reword now edit the stack in place instead
  of landing a new branch; Start agent's result follows the prompt by
  default (#288).
- Also in 0.2.14 but missing from its notes: standard editor shortcuts
  (Cmd+P, Cmd+Shift+P, Cmd+B, Ctrl+`...) work while the agentvc panel has
  focus; the extension restarts an agentvcd left running from an older
  version (it kept serving the old UI, so new screens such as the branch
  page tabs never showed), and `agentvcd start` replaces one; the branch
  page's conversation shows the agent's steps (#286).

## 0.2.14

- PR descriptions render cleanly on GitHub: hard-wrapped commit messages and
  reports are unwrapped so bullets no longer break mid-sentence, the plain
  summary uses one heading level, and the stack list says which trunk it is
  on. Descriptions agentvc wrote get the new layout on the next submit;
  edited ones are kept (#284).
- The model menu lists the models your installed Claude Code, Codex and
  Cursor CLIs offer (cached 6 h, Refresh model list), and effort levels
  follow the picked model (`agentvc agent models`) (#285).

## 0.2.13

- Stacks become GitHub native stacked PRs where the repository has the
  Stacks API: `stack submit` links each chain, `stack merge` lands the ready
  part of a stack in one asynchronous merge (merge queue when the trunk has
  one). Other repositories keep base-chained PRs and merge PR by PR (#270).
- Review comments and failing checks go to the Claude Code session open in
  your VS Code or Cursor window on that branch; a headless agent is the
  fallback (#272).
- Agent worktrees start with the workspace's build and dependency folders
  (copy-on-write where possible), and a per-space build lock lets agents'
  checks take turns (`agentvc build-lock`) (#271).
- Trial-week stack fixes: a window left on an old trunk commit after a merge
  moves to the current trunk on `sync` and `create`; one fix-checks agent per
  failing PR head; a 403 from the Stacks API falls back to the plain merge;
  conflict messages and `stack log` say what to do next (#278).
- `stack create -a` / `modify -a` / `absorb -a` never commit
  `.claude/settings.local.json` or `.agentvc/`, and `agentvc hooks` adds the
  settings file to `.git/info/exclude` (#279).
- Install steps for Claude for Mac; the panel plugin now carries the release
  version so `claude plugin update` refreshes it (#273).

## 0.2.12

- Push update on a branch also restacks the branches above it that have open
  PRs and pushes them, updating their PRs (like `gt submit --stack`). One
  with uncommitted edits or unpushed commits of its own is left alone, and
  the result says why; a conflict goes to the resolve agent. `stack submit
  --branch` does the same (`--no-above` to opt out). The button shows
  *Pushing…* while it runs instead of looking disabled (#266).
- `stack submit` reuses a branch name whose old PR was squash-merged without
  `--force` (#266).
- Submitting one branch keeps the whole stack listed in every PR
  description (#267).

## 0.2.11

- Failing PR checks fix themselves: when a submitted branch's checks fail,
  an agent fixes them, and its fix lands on the branch and is pushed to the
  PR by itself. One agent per push, at most three per PR, none when the
  checks fail on main too. The branch page shows the agent with Watch and
  Stop, or why none started, with Fix with an agent; turn it off with
  Failing checks in Agent settings (#264).

## 0.2.10

- The branch page has Conversation / Changes / Checks tabs that are always
  there, like the agent page; Check out and More sit in the header and the
  Commit / Submit for review / Merge step is one compact row (#262).

## 0.2.9

- Links to GitHub from the panel are confirmed by the extension; when one
  doesn't open, the panel says why and offers *Copy link*, and each attempt is
  logged in *Output → agentvc* (#259).
- `stack submit` can have an agent write each PR's title and description from
  the diff, commits and conversation (#260).

## 0.2.8

- The panel keeps agentvc's own text and accent colors inside the editor, so
  headings, buttons and links stand out again instead of one flat gray (#254).
- *Browse files* opens a read-only Code view in agentvc's side bar, files open
  beside the review tab, and *Show in Explorer* offers *Back to agentvc* in the
  Explorer title and status bar (#254).
- Sync and Undo in the side bar explain what a click will do, for that
  workspace (#254).
- The agent page is one full-width column with Conversation / Changes tabs
  (#255).
- `stack submit` writes a PR summary from the agent's report and keeps merged
  PRs in the stack list (#257).

## 0.2.7

- Links to GitHub (*PR on GitHub*, comment and PR links) open in your browser;
  the PR and comment badges in the side bar are clickable (#253).
- Review comments go to the branch's PR by default, and *Post on PR #N* sends
  ones written before; the branch page's *More* menu closes on a click outside
  or Escape (#253).

## 0.2.6

- The branch page has *Commit*, *Submit for review* and *Merge*; merging the
  bottom PR restacks the rest of the stack and pushes it (#251).

## 0.2.5

- The agent page uses the full width: the conversation, with *Worked for* and
  *Thought* rows that fold, on one side and the plan and live changes on the
  other, plus *Run again* (#249).

## 0.2.4

- Effort in the model menu: Claude Code's `--effort` (low to max) and Codex's
  reasoning effort (minimal to xhigh), defaulting to your own setting there.
- An agent's steps open to the full command, its output and the files it
  touched (#245).

## 0.2.3

- Start agent is a composer like Cursor's, Claude Code's and Codex's: Enter
  starts, Shift+Enter adds a line; chips under the prompt pick the model
  (grouped by runner), permissions and where the result goes. Workspace agent
  settings are folded under one line. Menus follow the editor's menu colors.
- *Browse code* uses the editor itself instead of agentvc's code browser:
  code checked out in this window shows in the Explorer, another folder on
  this machine (a workspace, an agent's worktree) opens in a new window, and
  anything else (a branch that is not checked out, a version) shows in the
  Explorer's read-only *agentvc Code* view with changed files marked, Go to
  File and Refresh. The browser keeps the built-in Code tab.
- The Branches side bar has a folder button on every other workspace of this
  machine that opens it in a new window.

## 0.2.2

- Sends agentvcd's token (`$AGENTVC_HOME/agentvcd.token`) with actions;
  agentvcd now refuses changes without it (#199).
- The review panel takes the editor's own look: its font, inputs, dropdowns,
  buttons and focus ring follow the current VS Code or Cursor theme.
- Agent settings read like the editor's Settings, and the model is a dropdown
  of Claude Code models whose default is the one you picked in Claude Code.
- In diffs, *Open diff* shows the change in the editor's own diff view and
  *Open file* opens the file in the editor (the checked-out file when it is on
  this machine), instead of agentvc's file viewer. The browser keeps *View file*.

## 0.2.1

- The panel sets itself up: *Install agentvc on <host>* when the CLI is
  missing (the remote host in a Remote-SSH window), *Set up agentvc here* when
  the folder has no space, instead of a dead end asking for `agentvc init`.
- The CLI and daemon are found in `~/.local/bin` and other install folders
  even when they are not on the editor's PATH; agentvcd is also looked for next
  to the CLI.
- Runs on the workspace side in remote windows (`extensionKind: workspace`).

## 0.2.0

- Branches panel is the shared review UI sidebar: one space, its workspaces
  and their stacks, agents under the branch they started from, Needs you.
- Start work in a workspace with no stack: its main row opens Start agent and
  New branch.
- Review comments on diffs, sent to agents and synced with GitHub PR reviews.
- Released together with agentvc 0.2.0 binaries; see docs/install.md.

## 0.1.0

First release.

- Attempts view: tasks → attempts nested by fork, with status, check result,
  snapshots, cost and live runs; changed files and snapshots per attempt.
- Compare in the multi-file diff editor: attempt vs fork point, two attempts,
  snapshot vs previous.
- Actions: promote, mark, abandon, fork, stop a run, open a PR, open the view,
  open in the web review UI.
- Status bar for windows opened on an attempt's view.
- Connects to a running `agentvcd`, starts one, or falls back to the CLI.
