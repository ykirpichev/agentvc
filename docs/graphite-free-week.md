# Graphite-free week: checklist for the monorepo trial

One week on the monorepo with agentvc only, no `gt`. The setup steps and the
`gt` to `agentvc stack` table are in [switch-from-graphite.md](switch-from-graphite.md);
this page is what to do around them, and how to tell at the end whether it
worked.

The question the week answers: **can several folders of one monorepo, each
with its own stack of PRs and its own agents, run for a week without the
windows fighting over a shared tree?** That was the reason to build agentvc,
so it is the bar. Faster restacks or nicer screens don't count if that fails.

## Before day one

- [ ] Freeze agentvc for the week: install one release on every machine
      (`get.sh --vscode`) and upgrade only for a fix to something that broke
      the trial. Write the version here: `____`
- [ ] Every machine that holds a checkout has it, including remote ones you
      reach over Cursor SSH (install on the remote host, not only the Mac).
- [ ] `GITHUB_TOKEN` set, or `gh auth token` works, on each machine.
- [ ] Each folder with a Graphite stack: `agentvc stack adopt <top branch>`,
      `agentvc stack log --prs` matches `gt log`, `agentvc stack submit` finds
      the existing PRs instead of opening new ones.
- [ ] `gt` removed from those folders (alias it to `echo "trial week: use agentvc"`).
- [ ] `agentvcd start` on each machine; `agentvcd status` is OK, and every
      folder shows as a workspace of **one** space in the browser and in Cursor.
      Give them short names: `agentvc workspace name mono-1`.
- [ ] Per-folder agent settings set once (model, check command, how many
      agents at once): the workspace's agent settings, or `agentvc workspace agents`.
      The check command must be the build or test the folder can run alone.
- [ ] A `dogfood` label exists on the agentvc repo for friction issues.

## Every day

- [ ] Morning, in each folder: `agentvc stack sync --resolve` (or Sync in the
      side bar). It fetches, drops merged branches and restacks; clashes go to a
      resolve agent you accept in the UI (without `--resolve` the CLI stops and
      changes nothing on a clash).
- [ ] New work: `agentvc stack create -am "..."` or Commit in the UI, never
      plain `git checkout -b`.
- [ ] Submit and push only with `agentvc stack submit` (Submit for review,
      Push update). Merge with `agentvc stack merge` or Merge on the branch page;
      re-run it when the next PR's checks pass.
- [ ] At least one agent a day: Start agent on a branch, review its diff,
      send line comments back once, let it land.
- [ ] Note anything that made you reach for `gt`, raw git or the GitHub web
      UI for stack work: one `dogfood` issue each, with the folder and the
      command. Same for a wrong PR base, a lost commit or a surprise restack.
- [ ] Evening: Needs you is empty or holds only what you chose to leave;
      `agentvc workspace prune` lists worktrees tools left behind.

## Escape hatch

If a stack gets into a state you can't fix in five minutes: `agentvc stack
undo` first. If that doesn't do it, the branches are plain git branches and
the PRs plain GitHub PRs, so `gt track` can take the folder back for the rest
of the week. File the issue before you do, with `agentvc stack log --prs --json`
attached. Going back for one folder is a data point, not the end of the trial.

## End of the week

Score each line yes or no, with the issue numbers behind every no.

- [ ] The windows never fought: no folder's sync, restack or merge changed
      another folder's stack or checkout.
- [ ] No `gt` and no raw git for stack work after day one (escape-hatch
      uses counted separately).
- [ ] Every merged PR went through `agentvc stack merge`, and the branches
      above it were retargeted and pushed without a hand fix.
- [ ] No lost work: no commit that had to be recovered from the reflog.
- [ ] Agents: how many started, landed, discarded; how often a review
      comment round fixed what you asked.
- [ ] Time to start an agent in a cold worktree on the monorepo (until its
      first build finishes). This is the number warm agent worktrees should cut.
- [ ] Would you keep it for week two? If not, the top three reasons.

The answers go into the next plan: what to fix before going public, and
whether the agent loop or the stacks are what you came back for.
