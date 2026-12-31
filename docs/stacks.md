# Stacks per window: `agentvc stack` (#107)

Graphite keeps one stack tree per repository, in the git directory that every
worktree shares. With a Cursor or VS Code window per worktree, every window
sees every other window's branches, `gt sync` in one window moves trunk and
deletes branches under the others, and anything crossing windows stops with an
error. `agentvc stack` gives each worktree its own stack instead, while all
windows share one repository and push ordinary branches.

It works in any git worktree; no `agentvc init` needed.

```sh
git worktree add ../feature-x origin/main        # one worktree per window
cd ../feature-x
agentvc stack create parser -a -m "Parse the new format"   # branch + commit
agentvc stack create cli -a -m "Expose it in the CLI"      # stacked on parser
agentvc stack log                                # this window only
agentvc stack bottom && edit && agentvc stack modify -a    # amend, restack above
agentvc stack sync                               # fetch main, drop merged, restack
agentvc stack create parser --reset              # parser merged: restart it on the new main
```

## Rules that keep windows independent

- **State lives in the worktree's own git directory**,
  `$(git rev-parse --absolute-git-dir)/agentvc/stack.json`. Another window
  never reads or writes it (except `log --all`, which only reads).
- **A branch belongs to one window.** Commands rewrite, check out or delete
  only branches this window tracks. `adopt` refuses a branch another window
  tracks (`owned_by_other_window`).
- **The base is the remote trunk** (`origin/main`), never your local `main`,
  which may be checked out in another worktree. `sync` fetches only that ref (and prunes tracking refs of
  branches deleted on the remote).
- **Building on another window's branch is allowed, read-only.**
  `agentvc stack adopt mine --parent theirs` (or `create` while on it): restack
  follows `theirs` when that window amends or restacks it, and never moves it.

## Long chains

Each branch records its parent and the parent commit it sits on. Restack
replays exactly that branch's own commits onto the parent's new tip, so chains
of 10+ branches restack correctly after a parent is amended, rebased or
squash-merged. Replay happens in memory (`git merge-tree` plus agentvc's
conflict auto-resolution) and all refs move in one transaction; the checked
out branch moves with `git reset --keep`, so local edits stay. 15 branches
restack in well under a second.

`sync` removes branches merged into the trunk from the bottom up (merge,
squash or rebase merges: a branch whose commits add nothing to the trunk is
merged), deletes them (`--keep-merged` to keep), puts their children on the
trunk, and restacks.

## Conflicts

A conflict changes nothing: the command fails with code `conflict` and
`error.branch`, `error.commit`, `error.paths`. To resolve it in the editor:

```sh
agentvc stack restack --keep-conflicts   # restacks what it can, then git rebase on the conflicting branch
# resolve in Cursor, git add, then
agentvc stack continue                   # finishes the rebase, restacks the branches above
# or give up: agentvc stack abort
```

### An agent resolves it (the default in the review UI)

Sync, move, delete and landing an agent in the review UI, and
`agentvc stack restack|sync --resolve` on the command line, hand each
conflicting branch to an agent instead of stopping. The other branches restack
as usual; the conflicting one and the branches above it stay where they were
until you accept.

- The agent runs with the workspace's agent settings (runner, model, check
  command, permissions) in its own worktree, never in yours. Its worktree holds
  the branch's commits replayed so far plus the conflicting commit merged with
  diff3 markers, after agentvc's own auto-resolution; the prompt names the
  files, the commit and how to see both sides.
- When it stops, the check command runs. Markers left in a file fail the agent
  (`markers_left`), and it lands nowhere.
- Review it on its agent page: **Accept resolution** (`agentvc agent land agN`)
  commits it with the original message and author, replays the branch's later
  commits, moves the branch and restacks the ones above it (a later clash gets
  an agent of its own). **Redo** is a reply to the agent. **Resolve myself**
  discards it and stops the restack in your worktree, as `--keep-conflicts`.
  A branch that moved since is refused with `branch_moved`.
- Per workspace: `agentvc workspace agents --conflicts manual` (or Conflicts in
  Agent settings, or `git config agentvc.agent-conflicts manual` for the repo)
  makes these stop in the worktree for you instead; `agent` is the default.

Without `--resolve` or `--keep-conflicts` the command line still fails with
`conflict` and changes nothing, so scripts never start an agent by surprise.

### Git LFS files

Repositories that keep files in Git LFS work as usual (#79): workspaces, agent
worktrees and `workspace new` check out the real content, commits store LFS
pointers and push their objects through git's own `pre-push` hook, and the
review UI shows and diffs the content, not the pointer.

Restacks merge an LFS file by its content, not its pointer lines. A text file
(up to 16 MiB) gets the same auto-resolution as any other file, and a real clash
gets markers around its content, both with `--keep-conflicts` and in a resolve
agent's worktree; `git add` stores the resolution as a pointer again. A binary
LFS file can't be merged: `--keep-conflicts` leaves the trunk's side in the
file, as git does for binary files, and a resolve agent is told to keep one side
with `git checkout <commit> -- <path>`. Content not in the local LFS store is
fetched with `git lfs smudge`; if that fails the file stays a conflict.

## Commands

| Command | Does |
| --- | --- |
| `stack init [--trunk B] [--remote R]` | Set the trunk (detected from `origin/HEAD`) |
| `stack log [--all] [--prs]` | This window's branches with commits, PRs, `needs restack`; `--all` adds other windows read-only; `--prs` fetches each PR's checks and review first |
| `stack create [name] [-m msg] [-a] [-i] [--reset]` | Branch on the current one (or the trunk), commit staged work; name from the message if omitted. `--insert` puts it between the current branch and its children. `--reset` starts the branch afresh on the trunk's tip even if it exists (a thread branch whose PR merged), keeping local edits; refuses with `unmerged_commits` if it has commits the trunk lacks |
| `stack modify [-a] [-m msg] [-c]` | Amend (or `-c` add a commit), restack the branches above |
| `stack restack [--branch B] [--keep-conflicts \| --resolve]` | Replay branches onto their parents' tips. A commit already in the parent is dropped; one that would turn empty only because conflict resolution took the parent's side (say an indentation-only change) stops with `conflict` instead |
| `stack sync [--no-fetch] [--keep-merged]` | Fetch trunk, prune tracking refs of branches deleted on the remote (`pruned`), drop merged branches, restack. A branch counts as merged only if its tip is in the trunk and it had commits of its own (an empty branch fast-forwarded to trunk is kept), its commits replay onto the trunk as no change without any conflict, or its PR is merged. Before deleting one, its tip is kept as `refs/agentvc/trash/<branch>`: `git branch <branch> refs/agentvc/trash/<branch>` brings it back |
| `stack adopt B [--parent P] [--no-chain] [--no-fetch]` | Track existing branches: B and the untracked branches below it; parents from Graphite's `refs/branch-metadata` or git history. Fetches the trunk first (best effort), so a branch with no commits of its own is tracked with 0 commits |
| `stack submit [--branch B [--no-above] \| --all] [--draft] [--force] [--no-pr]` | Push with a lease; one PR per branch with its parent as base; the stack listed in every PR body; new PRs get the `agentvc:no-restack` label. `--branch B` also restacks and pushes the branches above B that are on GitHub (see below) |
| `stack merge [--branch B] [--method squash\|merge\|rebase] [--dry-run]` | Merge the PRs on GitHub from the bottom up to B (default: current); stops at the first that isn't ready |
| `stack merge --wait [--timeout SECS]` | The same, but stay and carry on until all of it is merged: waits for checks and reviews |
| `stack merge --when-ready`, `stack merge --cancel` | Leave that to `agentvcd` in the background, or call it off |
| `stack move B --onto P` | Re-parent B (and its upstack) onto P or the trunk; only B's own commits move |
| `stack rename B NEW` | Rename B; branches on it follow (its PR is forgotten, submit opens a new one) |
| `stack delete B` | Delete B and its commits; branches on it move to its parent without them |
| `stack squash [-m msg]` | Squash the current branch into one commit, restack above |
| `stack get TARGET` | Continue a stack published from another machine: TARGET is its workspace id or name, or a branch in it |
| `stack give B --to DIR` | Hand B and the branches above it to the window at DIR (a worktree, or another clone of this space on this machine: the branches are copied there) |
| `stack untrack B` | Stop tracking B; branches above keep its commits |
| `stack fold` | Fold the current branch into its parent; branches on it move to the parent |
| `stack split [--by-commit] [--names a,b]` | Give every commit of the current branch but the last its own branch below it (`<branch>-1`, ... by default) |
| `stack absorb [-a]` | Amend each staged file into the branch of this stack whose commits last changed it, restack; other files stay staged |
| `stack checkout B` | Check out a branch of this window (the trunk: detached at `origin/main`) |
| `stack continue` / `stack abort` | After `--keep-conflicts`: finish the rebase and restack the rest, or give up |
| `stack undo [ID] [--list]` | Reverse the latest stack command (repeat to walk back); undoing an undo redoes it |
| `stack up / down / top / bottom` | Move along this window's stack |

Every command takes `--json`. Error codes: `needs_restack`, `push_rejected`, `pr_merged`,
`remote_branch_exists`, `parent_not_pushed`, `no_remote`, `not_github`, `same_window`, `other_repository`, `branch_exists`, `not_in_stack`,
`owned_by_other_window`, `checked_out_elsewhere`, `conflict`,
`rebase_in_progress`, `merge_commit`, `at_top`, `at_bottom`, `ambiguous`,
`no_trunk`, `parent_missing`, `branch_missing`, `message_required`,
`nothing_to_split`, `bad_names`, `nothing_staged`, `nothing_to_absorb`,
`dirty_worktree`, `unmerged_commits`, `no_conflicts`, `unresolved_conflicts`, `no_undo`,
`already_undone`, `undo_conflict`, `undo_not_newest`, `undo_owned_elsewhere`. Workspace codes are listed under
[Workspaces](#workspaces-every-window-from-anywhere).

## Coming from Graphite

In each worktree, `agentvc stack adopt <top branch of your stack>` tracks the
chain (parents read from gt's metadata where present, else inferred from
history). Stop running `gt` in that worktree: it would still write the shared
tree. `agentvc stack submit` then finds the existing PRs by branch and keeps
them (bases and the stack list in the body), so Graphite's web review keeps
showing them as a stack.

### `gt` to `agentvc stack`

| Graphite | agentvc |
| --- | --- |
| `gt create -am msg` | `agentvc stack create -am msg` |
| `gt create --insert` | `agentvc stack create -i` |
| `gt modify -a` / `-c` | `agentvc stack modify -a` / `-c` |
| `gt absorb` | `agentvc stack absorb` (by file, not hunk) |
| `gt fold` | `agentvc stack fold` |
| `gt split --by-commit` | `agentvc stack split` |
| `gt squash` | `agentvc stack squash` |
| `gt move --onto B` | `agentvc stack move <branch> --onto B` |
| `gt rename` / `gt delete` | `agentvc stack rename` / `delete` |
| `gt restack` | `agentvc stack restack` |
| `gt continue` / `gt abort` | `agentvc stack continue` / `abort` |
| `gt sync` | `agentvc stack sync` (never moves local `main`) |
| `gt submit --stack` | `agentvc stack submit` |
| `gt merge` (merge the stack) | `agentvc stack merge` |
| `gt log` / `gt ls` | `agentvc stack log` (`--all` for every window) |
| `gt checkout B` | `agentvc stack checkout B` |
| `gt up` / `down` / `top` / `bottom` | same names |
| `gt track` / `untrack` | `agentvc stack adopt` / `untrack` |
| `gt undo` | `agentvc stack undo` |
| `gt get` | `agentvc stack get` |

`stack undo` keeps the last 50 changing commands per worktree
(`<git-dir>/agentvc/stack-undo.json`), including edits made from the review
UI or another window (`--workspace`); the UI's toasts offer Undo for them.
Undo changes nothing and refuses with a stable code when:

- `undo_not_newest`: `undo ID` names an older command while a later one
  still stands (undoing it would throw the later ones away too); the error
  lists the later commands to undo first.
- `undo_conflict`: a branch the command touched has moved since, or left
  this window's stack outside the log.
- `undo_owned_elsewhere`: a branch the undo would change now belongs to
  another window, or is checked out in another worktree.

`give` is recorded: undoing it takes the branches back, only while the
other window still has them, has nothing of its own stacked on them and has
none checked out. `continue` and `abort` fold into the command that stopped
on the conflict, so one undo reverses the whole restack. A command run with
uncommitted changes (such as `create -a -m` or `modify`) is undone like
`git reset --soft`: HEAD moves back and the changes stay staged. Undo keeps
PR numbers (a push cannot be taken back). Checkouts and `submit` are not
recorded.

## Pull requests

Each PR body has two parts `submit` rewrites every time, each between HTML
comment markers so text you write outside them stays:

- **Stack**: every PR of the stack, bottom first, this one marked. PRs of the
  stack that already merged stay at the top, marked merged, so an upper PR
  still links back to them after `stack merge` (which re-submits the rest).
  Submitting one branch (`--branch`, or a fix an agent pushes) still lists
  the whole stack, the PRs above it included.
- **Summary**: the description, written by an agent. The workspace's agent
  runner (Claude Code headless by default, or Codex, Cursor or your
  `command`; see `agentvc workspace agents`) gets the diff, the commits, what
  the agent that did the work was asked and reported (commits carrying
  `Agent: agN`), and its check result. It may read the repository with
  read-only tools, and answers with a title and a description: Summary, Why,
  Changes grouped by area, Testing, and Risks and review notes. agentvc adds
  the changed files (a table) and the commits, folded, under it. Several PRs
  of a stack are written at once (up to 4 in parallel; each may take up to
  `AGENTVC_PR_WRITER_TIMEOUT` seconds, default 300).

  The section remembers what it was written from. The agent runs again only
  when the diff, commits or conversation change. If you edit the text, it
  is kept from then on; `stack submit --describe agent` (or `plain`) writes
  it again. The title is replaced only while it is still the one agentvc
  gave (the first commit's subject, or the agent's last title). With no
  runner, or one that fails or times out, the summary is agentvc's own:
  the agent's last report, what it was asked, files, checks and commit
  subjects. The next submit tries the agent again.

  GitHub shows every newline in a PR body as a line break, so text taken
  from commit messages and reports is unwrapped: the lines of one paragraph
  or list item are joined (code, tables, quotes and lists stay as they are).
  A new layout version rewrites summaries agentvc wrote, not edited ones,
  on the next submit.

  `agentvc workspace agents --pr-descriptions agent|plain|off` (or the
  agent settings page, or `git config agentvc.agent-pr-descriptions`) picks
  per workspace; `off` leaves descriptions alone. With no setting,
  `AGENTVC_PR_DESCRIPTIONS` picks (default `agent`). `agentvc stack describe
  [BRANCH]` prints what `submit` would write, without pushing. A body without summary
  markers that someone wrote by hand is left alone; one older versions
  generated gets a summary.

Agent commits say what each turn did: the subject is that turn's ask (the
first prompt, then each follow-up; for a review, its first comment) and the
body the agent's report. Your answers to an agent's questions and approvals
do not change the subject.

`submit --branch B` (the review UI's *Push update* and *Submit for review*)
pushes B and the branches below it, and also the branches above B that are
already on GitHub (an open PR, or pushed), like Graphite's `gt submit
--stack`: they are restacked onto B first, so their PRs stay current, and
their PR bases and stack lists are updated with B's. A branch above is held
back, with the reason in `held` (and the output), when it is checked out
here with uncommitted edits (`uncommitted`), has commits of its own its PR
does not have yet (`unpushed_commits`; a restacked commit keeps its author,
date and subject, so only new work counts), its restack conflicts
(`conflict`, or `resolving` when the daemon handed it to the resolve agent),
or it sits on a held branch (`parent_held`). `--no-above` (MCP `no_above`)
leaves the branches above alone.

`submit` pushes the branches that changed, all at once (`--atomic`), with a
lease on what this window last pushed: if anyone else pushed to one of them
(a teammate, or the restack Action), nothing is pushed and the command fails
with `push_rejected`. The lease is the commit recorded in the window's stack
(`pushed`), never the shared `origin/<branch>` tracking ref, which a plain
`git fetch` moves to anyone's push. A branch this window never pushed is
pushed only if the remote has no branch of that name, or one the local branch
contains, or one whose every change the trunk already has (its PR was
squash-merged and the name is reused); otherwise another checkout owns the name and `submit` fails with
`remote_branch_exists` (rename yours with `stack rename`, take theirs over
with `stack get`, or overwrite with `--force`). `stack get` and `stack track`
record the remote copy they take over; stacks from before this field that
have a PR recorded lease against the tracking ref once. A branch deleted on
the remote (its PR merged) is pushed again against an empty lease, and its
stale `origin/<branch>` is dropped (`git ls-remote` says what the remote
has). It opens a PR for each branch that has none (title and
body from its commits; base = the parent branch, or the trunk), retargets
existing ones whose parent changed, and keeps a list of the stack between
`<!-- agentvc:stack:begin -->` markers in every body; the rest of the body is
left alone.

A branch whose recorded PR was merged on GitHub (say from the web UI) with no
`stack sync` since is never proposed again: with nothing beyond the merged
PR's head, `submit` refuses with `pr_merged` (run `agentvc stack sync`);
with new commits on top of it, it moves just those onto the freshly fetched
trunk and opens a new PR for them (#274). `stack create --reset` fetches the
trunk before it decides the branch has `unmerged_commits`, so a squash merge
done on GitHub counts.

New PRs get the `agentvc:no-restack` label, so the restack Action
(`.github/workflows/restack.yml`) leaves them to `stack sync` in their window.

### GitHub stacks (native stacked PRs)

On by default since 0.5.1. Turn it off per repository with `git config
agentvc.native-stacks off`, or everywhere with `AGENTVC_NATIVE_STACKS=off`; PRs
are then only chained by base branch, which every GitHub repository supports.
PRs that are already in a GitHub stack merge as described below either way, but
GitHub does not let their base change, so a `submit` that needs it stops with
`github_stack`.

GitHub has had native stacked pull requests since October 2026. When the
repository has the Stacks API, `submit` links each linear chain of this
window's open PRs (two or more, on the trunk) as one GitHub stack: GitHub then
shows the stack map on every PR, runs the trunk's rules, required reviews and
CI on every layer, and merges a chain bottom-up as one operation. Nothing else
changes: each window still owns its stack, decides which branch sits on which,
restacks locally and pushes with its lease. GitHub only mirrors it.

- A new chain is created (`POST /repos/{repo}/stacks`), PRs added on top extend
  it (`/stacks/{n}/add`), and a chain whose order or shape changed (a `move`,
  a reorder, a fold) is unstacked and linked again. Merged PRs stay in their
  stack, so the rest of a partly merged chain stays linked.
- GitHub stacks are linear. A branch with several children ends its chain;
  the branches above that fork stay plain base-chained PRs (`native.unlinked`,
  reason `fork`). So does a branch on another window's branch.
- A repository without the Stacks API (GitHub Enterprise Server, an API proxy
  that does not know it) gets plain base-chained PRs, as before
  (`native.mode` `unsupported`). Linking never fails a submit: a refusal is a
  warning with `action: failed` and the PRs stay plain.

`submit --json` reports it under `native`: `mode` (`on`, `unsupported`,
`off`), `stacks` (`number`, `prs` bottom first, `action` `created`,
`extended`, `unchanged`, `recreated` or `failed`) and `unlinked`.

`stack merge` on PRs in a GitHub stack checks each PR as below, then merges up
to the highest ready one in one asynchronous merge (`PUT
/pulls/{n}/merge-async`, which GitHub requires for stacked PRs): all of them
land, or none. With a merge queue on the trunk they go into the queue
together (`queued` in the result; `stack sync` drops them once they land).
Otherwise it waits for the result (`AGENTVC_MERGE_TIMEOUT` seconds, default
300; past that it stops with `merge_pending`). GitHub then retargets and
rebases the rest of the stack on its side; agentvc syncs and re-submits the
rest as usual, and a branch GitHub rebased to the same files as the window's
restack is overwritten without `push_rejected`. If the GitHub stack lists the
PRs in another order than the window, it stops with `stack_mismatch`: submit
to relink (with native stacks on), then merge.

### Checks, review and merging

`agentvc stack log --prs` fetches each open PR's checks, review decision,
open review threads and mergeability, records them in the stack and shows
them on each row (`#12  checks pass, approved`). The daemon refreshes them
for every workspace every 5 minutes, and the review UI's branch tree shows
the same as a badge (`#12 · checks fail`).

`agentvc stack merge` merges the PRs on GitHub from the bottom of the stack
up to `--branch` (default: the current branch), squash by default. Each PR
must be pushed (local tip = PR head), out of draft, mergeable, with passing
checks and no change requests. After each merge it runs `sync` (the merged
branch leaves the stack, the rest restacks onto the trunk), re-submits the
rest so the next PR targets the trunk, then deletes the merged branch on the
remote. The re-submit usually restarts the next PR's checks, so the command
stops there with `stopped.code` `checks_pending`; run it again when they
pass, or let agentvc wait (below). When nothing could merge it fails with the reason as
the error code: `checks_pending`, `checks_failed`, `changes_requested`,
`pr_draft`, `not_mergeable`, `blocked` (branch protection), `not_pushed`,
`no_pr`, `pr_closed`, `merge_failed`, and for GitHub stacks `stack_mismatch` and
`merge_pending`; `--dry-run` only says whether the
bottom PR is ready. The branch page in the review UI has a Merge button that
does the same (`{"op": "merge", "branch": "..."}` on
`POST /api/workspaces/{id}/stack`).

#### Merging without waiting for it yourself

`agentvc stack merge --wait` does the whole stack in one go: it merges the
bottom PR, waits for the next one's checks, merges that, and so on. Progress
goes to stderr, the result to stdout. It ends early, with the reason in
`stopped`, when a check fails, changes are requested, a PR is a draft, or after
`--timeout` seconds (default 7200, code `timeout`).

`agentvc stack merge --when-ready` (*Merge when ready* on the branch page) asks
for the same and returns; `agentvcd` looks every 30 seconds while it runs. It
keeps waiting through a failing check or requested changes, since a re-run or a
second review can clear them. `--cancel` calls it off. `workspace ls --json`
lists these merges as `auto_merge`, with what each is `waiting` for or why it
`stopped`.

Only what you asked for is merged. Each branch's own change is remembered when
you ask: a restack keeps it, but if you or an agent edit a branch on the way,
the merge stops with `changed` and you ask again. An agent that fixes a failing
check changes the branch, so its fix waits for your look too.

A PR that was just pushed and shows no checks yet counts as still waiting, for
two minutes. After that agentvc takes it that the repository has none for it.

`sync` also drops branches whose PR GitHub reports merged (when a token is
available and the local branch is what was pushed), so a PR that was edited on
GitHub before merging is still recognized.

## Workspaces: every window from anywhere

Each worktree is a *workspace* with an id (`w1a2b3c4d`) and a name (its
directory name until `agentvc workspace name review`). Any window, agent or
the review UI can see all of them and change any one's stack; the change is
made by and in the workspace that owns the branch, so stacks stay
independent.

```sh
agentvc workspace ls                     # every workspace: stack, PRs, behind, agent running?
agentvc stack move s3 --onto main --workspace feature    # from any window
agentvc stack restack --workspace feature
agentvc workspace requests               # queued and recent edits
agentvc workspace cancel r1a2b3c4d       # cancel a queued one
```

An edit asked from elsewhere (`move`, `restack`, `rename`, `delete`, `sync`
with `--workspace`) is applied at once when that workspace is idle. While an
agent works there, or a rebase is in progress, it is queued in that
workspace's git dir and applied when the agent stops (the agent hooks mark
the workspace busy from the prompt until `Stop`; Claude Code and Cursor) or at
the workspace's next changing stack command. `stack log` never applies them,
so an editor polling it does not move branches under a working agent. A
queued edit that cannot apply (a conflict, a branch gone) is recorded as
failed with its code. Other agents can say they are working with
`agentvc workspace state agent-running` / `idle`. Changing stack commands take
a per-workspace lock (`stack_locked` after 10 s, naming the holder's pid and
command), so edits never interleave. It is an OS file lock on
`agentvc/stack.lock`: however long a `sync` or `merge` runs it keeps the lock,
and a killed command's lock is released by the OS at once.

Every save of `stack.json` is fsynced and keeps the previous state as
`stack.json.bak`. If `stack.json` is ever cut short, stack commands use the
backup with a warning and `agentvc doctor --repair` puts it back
(`bad_stack_state`).

`give --to` accepts a workspace name as well as a directory.

`stack submit` also publishes the workspace (record and stack) as
`refs/agentvc/workspaces/<id>`; `agentvc workspace ls --remote` on another
machine fetches those and lists them read-only (`remote_workspace` on edits).
`--no-publish` skips it; a remote that refuses `refs/agentvc/*` only warns.

To keep working on such a stack on the laptop, run `agentvc stack get
<workspace or branch>` in a worktree there: it fetches the branches, creates
them (or moves them to the remote tips) and tracks them in that window with
the published parents and PRs. A branch name brings that branch's whole
stack. Run it again to pick up later pushes; a local branch is replaced only
while it has no commits of its own (else `branch_diverged`, nothing changes).
Then `stack submit` from the laptop pushes with the usual lease. Codes:
`same_machine` (use `give`), `no_workspace`, `ambiguous`, `branch_diverged`.

`ls --json` gives, per branch: `workspace`, `parent`, `parent_kind`
(`trunk|stack|other_window|branch`), `parent_workspace`, `parent_rev`, `tip`,
`commits`, `needs_restack`, `behind` (commits on the base it lacks),
`conflicts` (unmerged files while it is being rebased), `pr {number, state}`,
and with an agentvc space `attempt`, `task`, `status` (`running` or the
attempt's status) for branches exported from attempts.

The daemon serves the same: `GET /api/workspaces[?remote=1]`,
`POST /api/workspaces/{id}/stack` with `{"op": "move", "branch", "onto"}`
(or `restack`, `rename` + `new_name`, `delete`, `sync`, `submit` (the whole
stack, like `stack submit --all`; not undoable); `"queue": true` to
always queue) answering `{"outcome": "applied"|"queued", "request_id"}`, and
`POST /api/requests/{id}/cancel`. `/api/events` adds `stack_changed
{workspace}`, `workspaces_changed`, and `request_queued`, `request_applied`,
`request_failed {reason}`, `request_cancelled`, each with `request_id` and
`workspace`.

Workspace error codes: `no_workspace`, `remote_workspace`, `name_taken`,
`bad_name`, `stack_locked`, `no_request`, `request_not_queued`.

## One space across checkout folders (monorepos)

A monorepo's build often can't run twice in one checkout, so you clone it
into several folders, each with one workspace and its own PR stack. These
folders join one *space*: any of them (`agentvc workspace ls`, its daemon,
the web UI, the VS Code/Cursor panel, the Claude Code pane) lists the
workspaces and stacks of every checkout in the space on this machine, and
can change them. Sync, restack, move, rename, delete, submit, merge,
conflict resolution and agents all run in the checkout that owns the
workspace, honoring its lock and queue.

- By default the space is the checkout's remote URL, normalized
  (`git@github.com:o/r.git` and `https://github.com/o/r` are both
  `github.com/o/r`), so clones of one repo find each other on their own.
- `agentvc space` shows the space and where each workspace lives;
  `agentvc space join KEY` joins another space (git config
  `agentvc.space`); `agentvc space join none` joins none;
  `--reset` goes back to the remote's URL. See [spaces.md](spaces.md).
- `agentvc workspace new DIR [--clone] [--name N]` makes a workspace (a
  worktree, or with `--clone` a separate clone) and says which space it
  joined.
- A checkout joins when it is first listed (any `workspace ls`, or its
  daemon starting). The registry is `~/.agentvc/checkouts.json`
  (`$AGENTVC_HOME` overrides `~/.agentvc`); folders that are gone drop out.
- `stack give B --to W` works across clones of the space on this machine:
  B and the branches above it are fetched from this folder into W's (with
  their upstreams), then W's stack tracks them; this folder keeps its git
  branches but no longer stacks them. It fails with `branch_exists` when W
  has a branch of that name at another commit, and with `other_repository`
  for a checkout of another space (push the branch and `stack get` it
  there).
- Agent ids are unique across the space, so `agentvc agent show agN` works
  from any of its checkouts.

Other machines aren't part of this yet; `workspace publish` and
`ls --remote` still show their stacks read-only.

## Agents on a stack

Any branch of any workspace's stack (or main) can be the starting point of a
coding agent: `agentvc agent start --workspace <name> --from <branch> "..."`
or **Start agent** on the branch page. It works in its own worktree and
branch; landing it adds that branch to the stack on top of its start branch,
or with `--revise` makes it the start branch's new version and restacks the
branches above. Landing goes through the same edit queue as the commands
above, so it waits while an agent works in that workspace's checkout. See
[agents.md](agents.md).
