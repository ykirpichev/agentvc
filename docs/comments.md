# Review comments

Comment on any line of a diff, collect the comments into a review, and send it to
the agent working on that branch (#165) or its GitHub PR. Threads follow their
lines as the branch moves on.

## In the review UI

On a branch page or an agent page, open a changed file and click a line number
(drag over several for a range). Write the comment and press **Add to review**
(Cmd/Ctrl+Enter), or **Comment now** to post it on its own. Removed lines take
comments too; they are on the old side.

Drafts collect in the bar at the top of the page: "3 comments not sent".

- **Send to agN**: shown when an agent works on the branch (the agent itself, or
  one revising the branch). An agent that has stopped starts its next turn with
  the review as its prompt; one that is working gets it at its next tool call.
- **Post comments** (or **Just post**): publish them without sending them to an
  agent. An agent that later works on the branch still sees them.
- **Discard**: delete your drafts.

Threads show under their line with their replies, **Reply** and **Resolve**. The
**Comments** list on the page lists every thread, open first; click one to jump to
it, or press `n` / `p`. A comment on the whole change (not on a line) goes through
**+ Comment** there. Sidebar rows show how many open comments a branch has.

To read code around a comment, **View file** on a diff opens the file in your editor
(VS Code or Cursor) at that line; **Browse code** on a branch or agent page opens the
light Code tab ([ui/README.md](../ui/README.md#code-tab-171-172)) when you are not in
an editor.

To try it, `integrations/vscode/scripts/demo-workspaces.sh DIR BINDIR` then
`demo-agents.sh DIR BINDIR`: branch `csv-docs` (workspace *export*) has an open, an
addressed (answered by its agent), an outdated and a draft thread, and agent `ag1` a
comment on its whole change.

## A second opinion

**Ask for a review** on a branch's Changes tab (or `agentvc comment review
[BRANCH]`) has another agent read the change before you do. It gets what was
asked, the diff and the commits, can read the files but not change them, and
writes a comment on each problem it finds; small ones start with "Minor:".
Resolve the ones you don't agree with, then **Have ag1 fix 2 comments** (or
`agentvc comment fix [BRANCH]`) sends the rest to the agent working on the
branch. **Review again** looks at the change as it is then, closes the comments
that are dealt with and keeps the others open.

The reviewer is the program that runs the workspace's agents, or the one in
the `reviewer` setting: a different one catches different mistakes. Its
comments stay here; they are not posted on GitHub. To have every agent's work
reviewed before it lands, see [agents.md](agents.md#a-second-agent-reviews).

## Where a thread sits

A thread keeps the path, the side, the lines it was written on and three lines of
context. Each time it is read, its lines are looked up in the file as it is now:
new commits, a restack onto a moved main and an agent's edits don't lose it. When
the lines are gone (deleted or changed), the thread is **outdated**: still listed,
shown above the file with the lines it was written on.

## States

`draft` (yours, not sent), `open`, `addressed` (the agent says it is done) and
`resolved` (a person closed it). Agents reply and mark threads addressed; only a
person resolves. Replying to an addressed thread opens it again.

## Agents

Agents started from the control center are told to address review comments and to
check `review_comments` before they finish. Three MCP tools work for any agent,
including ones started by hand in a workspace:

- `review_comments`: the threads on the agent's own work (it, and the branch
  checked out where it runs), with file, line, the quoted lines and replies.
- `reply_comment {id, text}`: reply as the agent.
- `resolve_comment {id}`: mark it addressed.

A review sent while an agent works reaches it at its next tool call: the
`agentvc hook post-tool-use` hook (and, for control-center agents, `agentvc comment
inbox`) hands it over as context, once. If the agent stops before that, the review
starts its next turn.

### The agent open in your editor

When you send a review on a branch that a Claude Code session in your VS Code
or Cursor window is working on (its folder is the workspace, with the branch
checked out), the review goes to that session instead of to a new agent, unless
a control-center agent is working on the branch right now (`delivery: editor`).
The session's hooks (`agentvc hooks`, or the Claude Code plugin) hand it over:

- while it works: at its next tool call, or before it stops (its `Stop` hook
  keeps it going with the review);
- while it is idle: `agentvc hook watch`, an `asyncRewake` hook that waits in
  the background from `SessionStart` and after each turn, wakes it with the
  review as its next message (Claude Code 2.1 or later);
- otherwise with your next message to it (`UserPromptSubmit`), or when it calls
  the MCP tool `inbox`.

Failing PR checks of the branch go the same way (see
[agents.md](agents.md#the-flow)). `agentvc agent editors` lists the
sessions agentvc knows of and whether feedback can wake them; `agentvc agent
inbox [--peek]` shows what waits for the session working here. An idle session
whose watcher is not running (an older Claude Code, or hooks from an older
agentvc: run `agentvc hooks` again) can't be woken, so reviews wait for its next
message, and failing checks go to a new agent.

## GitHub

A branch with a PR (from `agentvc pr` or `agentvc stack submit`) has its review
threads on GitHub too:

- **Also on PR #N** in the review bar (or `comment send --github`) posts the drafts
  as one PR review: a line comment where the lines are in the PR's diff, the rest
  (and comments on the whole change) in the review's text with the quoted lines.
  It goes to GitHub first; when that fails nothing is sent. It is on by default
  whenever the branch has a PR (the choice is remembered).
- Comments sent here only (before the PR existed, or with the box unticked) get
  **Post on PR #N** in the review bar (or `agentvc comment publish BRANCH`): your
  ones that are not on GitHub yet go there as one review.
- A branch page with an open PR syncs when it opens and every two minutes (or
  `agentvc comment sync [BRANCH]`): review threads written on GitHub come in
  (author `github:LOGIN`, pinned to their lines), and so do replies and
  resolutions on threads that are there.
- Replies, resolves and reopens made here go to the GitHub thread right away. An
  agent's reply carries "_Posted by agentvc for agent agN._". When a push fails
  (offline, no token) the thread says "not on GitHub yet" and the next sync tries
  again. `addressed` stays open on GitHub: only a person resolves.

The token is the one `agentvc pr` uses (`GITHUB_TOKEN`, `GH_TOKEN` or
`gh auth token`).

## CLI

```sh
agentvc comment review my-branch --fix       # a second agent reviews; its agent fixes
agentvc comment add my-branch --path src/x.rs --line 10-12 --draft "Use a const"
agentvc comment add ag3 "Also add a test"          # on an agent; aN for a try
agentvc comment ls [my-branch|ag3] [--open] [--no-drafts] [--here]   # drafts show as `draft`
agentvc comment reply c4 "Done in the last commit"
agentvc comment resolve c4                         # agents: --as-agent marks it addressed
agentvc comment send my-branch --agent             # your drafts, as one review
agentvc comment send my-branch --github            # ...posted on the branch's PR too
agentvc comment publish my-branch                  # yours not on its PR yet, as one review
agentvc comment sync my-branch                     # pull from / push to its PR
```

Every command takes `--json`. The API is `GET/POST /api/comments`,
`POST /api/comments/{id}/reply|resolve|reopen`, `DELETE /api/comments/{id}` (a
draft), `POST /api/reviews/submit {target, to: "agent"|"github"|"both"|"none"}` and
`POST /api/comments/sync {target}`.

Comments live with the space (`$AGENTVC_HOME/spaces/<id>/comments.json`), so every
checkout of the repo on this machine sees the same threads.
