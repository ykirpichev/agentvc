//! `agentvc stack`: stacked branches per worktree (#107). See
//! `agentvc_core::stack`.

use std::collections::HashSet;
use std::path::Path;

use agentvc_core::stack::{
    BranchInfo, LogResult, ParentKind, RestackResult, SubmitOptions, Window,
};
use agentvc_core::stackundo;
use agentvc_core::workspace::{self, Op, RequestStatus};
use clap::Subcommand;
use serde_json::{json, Value};

#[derive(Subcommand)]
pub enum StackCmd {
    /// Set this window's trunk branch and remote (detected from
    /// `origin/HEAD` otherwise).
    Init {
        #[arg(long)]
        trunk: Option<String>,
        #[arg(long)]
        remote: Option<String>,
    },
    /// Show this window's stack: branches, commits, PRs and what needs a
    /// restack.
    Log {
        /// Also list other windows' stacks (read-only).
        #[arg(long)]
        all: bool,
        /// Fetch each PR's checks and review from GitHub first.
        #[arg(long)]
        prs: bool,
    },
    /// Create a branch on top of the current one (or on trunk) and commit
    /// the staged changes to it.
    Create {
        /// Branch name; defaults to one made from the message.
        name: Option<String>,
        /// Commit message for the staged changes.
        #[arg(short, long)]
        message: Option<String>,
        /// Stage all changes first (`git add -A`).
        #[arg(short, long)]
        all: bool,
        /// Put the new branch between the current branch and the branches
        /// stacked on it; they are restacked onto it.
        #[arg(short, long)]
        insert: bool,
        #[arg(long, requires = "insert")]
        keep_conflicts: bool,
        /// Start the branch afresh on the trunk's tip even if it exists (a
        /// thread branch whose PR was merged): it is reset there, checked
        /// out and tracked on the trunk; local edits stay. Refuses a branch
        /// with commits the trunk does not have. Run `stack sync` first to
        /// fetch the latest trunk.
        #[arg(long, conflicts_with = "insert")]
        reset: bool,
    },
    /// Amend the current branch's last commit with the staged changes and
    /// restack the branches above it.
    Modify {
        #[arg(short, long)]
        message: Option<String>,
        /// Stage all changes first.
        #[arg(short, long)]
        all: bool,
        /// Add a new commit instead of amending.
        #[arg(short, long)]
        commit: bool,
        /// On conflict, rebase the conflicting branch in this worktree.
        #[arg(long)]
        keep_conflicts: bool,
    },
    /// Replay every branch of this window onto its parent's current tip.
    /// Nothing changes on conflict unless --keep-conflicts.
    Restack {
        /// Only this branch and the ones above it.
        #[arg(long)]
        branch: Option<String>,
        /// On conflict, restack what can be and rebase the conflicting
        /// branch in this worktree (resolve, `git add`, then
        /// `agentvc stack continue`, or `agentvc stack abort`).
        #[arg(long)]
        keep_conflicts: bool,
        /// On conflict, follow the workspace's `conflicts` setting: by
        /// default an agent resolves each conflicting branch in its own
        /// worktree (see `agentvc agent ls`) while the rest restacks; with
        /// `manual`, as --keep-conflicts.
        #[arg(long, conflicts_with = "keep_conflicts")]
        resolve: bool,
        /// Change the stack of another workspace (id, name or directory)
        /// instead: applied now if it is idle, else queued until its agent
        /// stops. See `agentvc workspace`.
        #[arg(long, conflicts_with = "keep_conflicts")]
        workspace: Option<String>,
        /// With --workspace: always queue, even if it is idle.
        #[arg(long, requires = "workspace")]
        queue: bool,
    },
    /// Fetch the trunk, remove branches merged into it and restack the rest.
    /// Never moves the local trunk branch or other windows' branches.
    Sync {
        /// Use the trunk as already fetched.
        #[arg(long)]
        no_fetch: bool,
        /// Keep merged branches in git (they still leave the stack). Deleted
        /// ones keep their tip under refs/agentvc/trash/<branch>; restore
        /// with `git branch <branch> refs/agentvc/trash/<branch>`.
        #[arg(long)]
        keep_merged: bool,
        #[arg(long)]
        keep_conflicts: bool,
        /// On conflict, follow the workspace's `conflicts` setting: by
        /// default an agent resolves each conflicting branch in its own
        /// worktree (see `agentvc agent ls`) while the rest restacks; with
        /// `manual`, as --keep-conflicts.
        #[arg(long, conflicts_with = "keep_conflicts")]
        resolve: bool,
        /// Change the stack of another workspace (id, name or directory)
        /// instead: applied now if it is idle, else queued until its agent
        /// stops. See `agentvc workspace`.
        #[arg(long, conflicts_with = "keep_conflicts")]
        workspace: Option<String>,
        /// With --workspace: always queue, even if it is idle.
        #[arg(long, requires = "workspace")]
        queue: bool,
    },
    /// Track existing branches in this window: the branch and the untracked
    /// branches below it (parents from Graphite metadata or git history).
    Adopt {
        branch: String,
        /// The parent to use instead of the inferred one (only this branch).
        #[arg(long)]
        parent: Option<String>,
        /// Only this branch, not the ones below it.
        #[arg(long)]
        no_chain: bool,
        /// Use the trunk as already fetched (by default adopt fetches it,
        /// so a stale `origin/<trunk>` does not become the branch's base).
        #[arg(long)]
        no_fetch: bool,
    },
    /// Print the title and description `submit` would write for a branch's
    /// PR (an agent writes it, as the workspace's settings say), without
    /// pushing or touching GitHub.
    Describe {
        /// The branch (default: the current one).
        branch: Option<String>,
        /// agent or plain (default: the workspace's setting).
        #[arg(long, value_name = "WHO")]
        describe: Option<String>,
    },
    /// Push this window's stack and open or update one PR per branch, with
    /// the parent branch as base and the whole stack listed in each body.
    /// Pushes with a lease, so others' pushes are never overwritten.
    Submit {
        /// This branch and the ones below it (default: the whole stack the
        /// current branch is in). The branches above it that are already on
        /// GitHub are restacked onto it and pushed too, unless --no-above;
        /// one with uncommitted edits or commits of its own not pushed yet
        /// is held back and named in the output.
        #[arg(long, conflicts_with = "all")]
        branch: Option<String>,
        /// With --branch: leave the branches above it alone.
        #[arg(long, requires = "branch")]
        no_above: bool,
        /// Every branch of this window.
        #[arg(long)]
        all: bool,
        /// Open new PRs as drafts.
        #[arg(long)]
        draft: bool,
        /// Overwrite remote branches that changed since this window pushed.
        #[arg(long)]
        force: bool,
        /// GitHub repository as owner/name (default: from the remote URL).
        #[arg(long)]
        repo: Option<String>,
        /// Push only, no PRs.
        #[arg(long)]
        no_pr: bool,
        /// Who writes the PR descriptions this time: agent (the workspace's
        /// agent runner reads the diff, commits and conversation), plain
        /// (agentvc's own summary) or off. Given, it also rewrites a summary
        /// you edited. Default: `workspace agents --pr-descriptions`, then
        /// agent; without an agent runner, plain.
        #[arg(long, value_name = "WHO")]
        describe: Option<String>,
        /// Don't publish this workspace's stack as
        /// refs/agentvc/workspaces/<id> (see `agentvc workspace publish`).
        #[arg(long)]
        no_publish: bool,
    },
    /// Put a branch (and what is stacked on it) onto another branch or the
    /// trunk; only its own commits move.
    Move {
        branch: String,
        /// The new parent: a branch, or the trunk (`main` or `origin/main`).
        #[arg(long)]
        onto: String,
        #[arg(long)]
        keep_conflicts: bool,
        /// Change the stack of another workspace (id, name or directory)
        /// instead: applied now if it is idle, else queued until its agent
        /// stops. See `agentvc workspace`.
        #[arg(long, conflicts_with = "keep_conflicts")]
        workspace: Option<String>,
        /// With --workspace: always queue, even if it is idle.
        #[arg(long, requires = "workspace")]
        queue: bool,
    },
    /// Rename a branch of this window; branches on it follow.
    Rename {
        branch: String,
        new_name: String,
        /// Change the stack of another workspace (id, name or directory)
        /// instead: applied now if it is idle, else queued until its agent
        /// stops. See `agentvc workspace`.
        #[arg(long)]
        workspace: Option<String>,
        /// With --workspace: always queue, even if it is idle.
        #[arg(long, requires = "workspace")]
        queue: bool,
    },
    /// Delete a branch and its commits; branches on it move to its parent
    /// without them.
    Delete {
        branch: String,
        #[arg(long)]
        keep_conflicts: bool,
        /// Change the stack of another workspace (id, name or directory)
        /// instead: applied now if it is idle, else queued until its agent
        /// stops. See `agentvc workspace`.
        #[arg(long, conflicts_with = "keep_conflicts")]
        workspace: Option<String>,
        /// With --workspace: always queue, even if it is idle.
        #[arg(long, requires = "workspace")]
        queue: bool,
    },
    /// Squash the current branch's commits into one, then restack above.
    Squash {
        /// Message for the squashed commit (default: the first commit's).
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long)]
        keep_conflicts: bool,
    },
    /// Hand a branch and the branches above it to another window (a
    /// worktree, or another clone of this space on this machine, which gets
    /// the branches copied): --to is its directory, or a workspace id or name.
    Give {
        branch: String,
        /// The other workspace's directory, or its workspace id or name.
        #[arg(long)]
        to: std::path::PathBuf,
    },
    /// Stop tracking a branch; branches above it keep its commits. The git
    /// branch stays.
    Untrack { branch: String },
    /// Fold the current branch into its parent branch: the parent takes its
    /// commits, branches on it move to the parent, and it is deleted.
    Fold {
        #[arg(long)]
        keep_conflicts: bool,
    },
    /// Split the current branch by commit: every commit but the last gets its
    /// own branch below it. No commit changes.
    Split {
        /// Split at every commit (the only mode; accepted for gt muscle
        /// memory).
        #[arg(long)]
        by_commit: bool,
        /// Names for the new branches, bottom first (default:
        /// <branch>-1, <branch>-2, ...).
        #[arg(long, value_delimiter = ',')]
        names: Vec<String>,
    },
    /// Amend each staged file into the branch of this stack whose commits
    /// last changed it, then restack. Files no branch changed stay staged.
    Absorb {
        /// Stage all changes first.
        #[arg(short, long)]
        all: bool,
        #[arg(long)]
        keep_conflicts: bool,
    },
    /// Merge this stack's PRs on GitHub from the bottom up to --branch (default:
    /// the current one). Each must be pushed, ready, mergeable, with passing
    /// checks and no change requests; after each merge the rest is synced and
    /// re-submitted onto the trunk. Stops at the first PR that isn't ready
    /// (usually `checks_pending` after the re-submit): run it again then.
    /// PRs linked as a GitHub stack (native stacked PRs) merge up to the
    /// highest ready one in one atomic merge, through the merge queue when
    /// the trunk has one.
    Merge {
        #[arg(long)]
        branch: Option<String>,
        /// squash (default), merge or rebase.
        #[arg(long)]
        method: Option<String>,
        /// GitHub repository as owner/name (default: from the remote URL).
        #[arg(long)]
        repo: Option<String>,
        /// Only say whether the bottom PR could merge now.
        #[arg(long)]
        dry_run: bool,
        /// Stay until everything up to --branch is merged: wait for checks
        /// and reviews, merge, wait for the next PR's checks, and so on.
        /// Ends early when a check fails, changes are requested or a branch
        /// changes meanwhile (`stopped` says why).
        #[arg(long, conflicts_with = "dry_run")]
        wait: bool,
        /// With --wait: give up after this many seconds.
        #[arg(long, default_value_t = 7200, requires = "wait")]
        timeout: u64,
        /// Return at once and let agentvcd merge as PRs get ready. Only what
        /// the branches hold now is merged: an edit to one of them calls it
        /// off. `agentvc workspace ls` and the branch page show what it waits
        /// for.
        #[arg(long, conflicts_with_all = ["dry_run", "wait"])]
        when_ready: bool,
        /// Call off the --when-ready merges --branch is part of (without
        /// --branch: all of this window's).
        #[arg(long, conflicts_with_all = ["dry_run", "wait", "when_ready", "method"])]
        cancel: bool,
    },
    /// Continue a stack published from another machine (by `stack submit`):
    /// fetch its branches, create or fast-forward them here and track them in
    /// this window. TARGET is a workspace id or name (its whole stack) or a
    /// branch (that branch's stack). Run it again to pull later pushes.
    Get { target: String },
    /// Check out a branch of this window by name (or the trunk, detached).
    Checkout { branch: String },
    /// After resolving a restack conflict: `git rebase --continue`, then
    /// restack the branches above.
    Continue,
    /// Give up a stopped restack: `git rebase --abort`; a stopped move goes
    /// back to its old parent.
    Abort,
    /// Undo this window's latest stack command (repeat to walk back), or
    /// command ID while no later command stands; undoing an undo redoes it.
    /// A command that committed worktree changes leaves them staged.
    /// `--list` shows the log.
    Undo {
        id: Option<u64>,
        #[arg(long)]
        list: bool,
    },
    /// Check out the branch stacked on the current one.
    Up,
    /// Check out the parent branch.
    Down,
    /// Check out the top of the current stack.
    Top,
    /// Check out the bottom of the current stack.
    Bottom,
}

fn short(s: &str) -> &str {
    &s[..10.min(s.len())]
}

fn restack_text(r: &RestackResult) -> String {
    let mut t = String::new();
    for h in &r.rehomed {
        t += &format!(
            "{} now sits on {}: another workspace merged, renamed or folded {}\n",
            h.branch, h.to, h.from
        );
    }
    for u in &r.updated {
        t += &format!(
            "restacked {} onto {} ({} commit{}{})\n",
            u.branch,
            short(&u.onto),
            u.commits,
            if u.commits == 1 { "" } else { "s" },
            if u.dropped > 0 {
                format!(", {} already upstream", u.dropped)
            } else {
                String::new()
            }
        );
    }
    if let Some(c) = &r.conflict {
        t += &format!(
            "{} conflicts in {} at \"{}\": resolve the files, `git add` them, then `agentvc stack continue` (or `agentvc stack abort`)\n",
            c.branch,
            c.paths.join(", "),
            c.subject
        );
    }
    for h in &r.held {
        t += &format!(
            "held {}: {} tracks it too; `agentvc stack untrack {}` in one of them (or `stack give` it) so only one restacks and pushes it\n",
            h.branch,
            h.checkout.display(),
            h.branch
        );
    }
    if r.updated.is_empty() && r.conflict.is_none() && r.held.is_empty() {
        t += "everything is up to date\n";
    }
    t
}

/// What `--resolve` did: what restacked, and the agents resolving the rest.
fn resolve_text(o: &workspace::EditOutcome) -> String {
    let Some(v) = &o.result else {
        return format!(
            "queued as {}: {}; cancel with `agentvc workspace cancel {}`",
            o.request_id,
            o.reason.as_deref().unwrap_or("busy"),
            o.request_id
        );
    };
    let r = v.get("restack").unwrap_or(v);
    let str_of = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut t = String::new();
    for u in r
        .get("updated")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        t += &format!(
            "restacked {} onto {}\n",
            str_of(u, "branch"),
            short(&str_of(u, "onto"))
        );
    }
    if let Some(c) = r.get("conflict").filter(|c| !c.is_null()) {
        let paths: Vec<String> = c
            .get("paths")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect();
        t += &format!(
            "{} conflicts in {}: stopped in its worktree (conflicts: manual); resolve, `git add`, `agentvc stack continue`\n",
            str_of(c, "branch"),
            paths.join(", ")
        );
    }
    for a in v
        .get("resolving")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let branch = a.get("branch").and_then(Value::as_str).unwrap_or("?");
        match a.get("agent").and_then(Value::as_str) {
            Some(id) => {
                t += &format!(
                    "{branch} conflicts: agent {id} is resolving it; review with `agentvc agent show {id}`, accept with `agentvc agent land {id}`\n"
                )
            }
            None => {
                t += &format!(
                    "{branch} conflicts; could not start an agent: {}\n",
                    a.get("error").and_then(Value::as_str).unwrap_or("?")
                )
            }
        }
    }
    if t.is_empty() {
        t = "everything is up to date\n".into();
    }
    t
}

fn branch_line(b: &BranchInfo) -> String {
    let mut s = format!(
        "{}{} {}",
        "  ".repeat(b.depth + 1),
        if b.current { "*" } else { "o" },
        b.name
    );
    s += &format!(
        "  {} commit{}",
        b.commits,
        if b.commits == 1 { "" } else { "s" }
    );
    if let Some(pr) = b.pr {
        s += &format!("  #{pr}");
        match b.pr_state.as_deref() {
            Some("merged") => s += " merged",
            Some("closed") => s += " closed",
            Some("draft") => s += " draft",
            _ => {}
        }
        if let Some(st) = &b.pr_status {
            s += match st.checks.as_str() {
                "pass" => "  checks pass",
                "fail" => "  checks FAIL",
                "pending" => "  checks running",
                _ => "",
            };
            s += match st.review.as_str() {
                "approved" => ", approved",
                "changes_requested" => ", changes requested",
                _ => "",
            };
            if st.unresolved > 0 {
                s += &format!(
                    ", {} open thread{}",
                    st.unresolved,
                    if st.unresolved == 1 { "" } else { "s" }
                );
            }
            if st.mergeable == Some(false) {
                s += ", conflicts with its base";
            }
        }
    }
    if b.depth == 0 {
        match b.parent_kind {
            ParentKind::Trunk => {}
            ParentKind::OtherWindow => {
                s += &format!(
                    "  on {} (window {})",
                    b.parent,
                    b.parent_window
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                )
            }
            _ => s += &format!("  on {}", b.parent),
        }
    }
    if b.needs_restack {
        s += "  needs restack";
    }
    if b.unpushed {
        s += "  not pushed (`agentvc stack submit`)";
    }
    if b.tip.is_none() {
        s += "  (branch deleted)";
    }
    if let Some(p) = &b.checked_out_elsewhere {
        s += &format!("  (checked out in {})", p.display());
    }
    if let Some(p) = &b.also_tracked_in {
        s += &format!(
            "  also tracked in {}: restack holds it until one of them runs `agentvc stack untrack {}`",
            p.display(),
            b.name
        );
    }
    s
}

fn log_text(l: &LogResult) -> String {
    let mut t = format!(
        "{} on {} {}\n",
        l.window.display(),
        l.base_ref,
        l.base.as_deref().map(short).unwrap_or("(missing)")
    );
    if l.branches.is_empty() {
        t += "  no branches yet: `agentvc stack create <name> -am <message>` or `agentvc stack adopt <branch>`\n";
    }
    for b in &l.branches {
        t += &branch_line(b);
        t.push('\n');
    }
    if let Some(p) = &l.pending {
        t += &format!(
            "rebase of {} in progress: finish it, then `agentvc stack restack`\n",
            p.branch
        );
    }
    for o in &l.others {
        t += &format!("\nwindow {} (read-only)\n", o.path.display());
        for b in &o.branches {
            t += &format!("  o {} (on {})\n", b.name, b.parent);
        }
    }
    t
}

/// The edit a stack command asks of another workspace (`--workspace`).
fn remote_edit(cmd: &StackCmd) -> Option<(String, bool, Op)> {
    match edit_of(cmd) {
        Some((Some(ws), queue, op, _)) => Some((ws, queue, op)),
        _ => None,
    }
}

/// The edit a stack command stands for: (`--workspace`, `--queue`, op,
/// `--resolve`).
fn edit_of(cmd: &StackCmd) -> Option<(Option<String>, bool, Op, bool)> {
    let mut resolve = false;
    let (ws, queue, op) = match cmd {
        StackCmd::Move {
            branch,
            onto,
            workspace,
            queue,
            ..
        } => (
            workspace,
            queue,
            Op::Move {
                branch: branch.clone(),
                onto: onto.clone(),
            },
        ),
        StackCmd::Restack {
            branch,
            workspace,
            queue,
            resolve: r,
            ..
        } => (
            {
                resolve = *r;
                workspace
            },
            queue,
            Op::Restack {
                branch: branch.clone(),
            },
        ),
        StackCmd::Rename {
            branch,
            new_name,
            workspace,
            queue,
        } => (
            workspace,
            queue,
            Op::Rename {
                branch: branch.clone(),
                new_name: new_name.clone(),
            },
        ),
        StackCmd::Delete {
            branch,
            workspace,
            queue,
            ..
        } => (
            workspace,
            queue,
            Op::Delete {
                branch: branch.clone(),
            },
        ),
        StackCmd::Sync {
            workspace,
            queue,
            resolve: r,
            ..
        } => {
            resolve = *r;
            (workspace, queue, Op::Sync)
        }
        _ => return None,
    };
    Some((ws.clone(), *queue, op, resolve))
}

/// Run `agentvc stack ...`; returns (json, text).
/// Seconds between looks at GitHub while `stack merge --wait` waits.
const MERGE_POLL: u64 = 30;

/// `stack merge --wait`. Takes the stack lock per round, not while waiting.
fn merge_wait(
    cwd: &Path,
    branch: &Option<String>,
    method: &Option<String>,
    repo: &Option<String>,
    timeout: u64,
) -> anyhow::Result<(Value, String)> {
    let every = std::env::var("AGENTVC_MERGE_POLL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(MERGE_POLL);
    let opts = agentvc_core::stack::MergeOptions {
        branch: branch.clone(),
        method: method.clone(),
        repo: repo.clone(),
        ..Default::default()
    };
    // On stderr, so `--json` still prints one object.
    let r = agentvc_core::automerge::wait(cwd, &opts, every, timeout, &mut |s| eprintln!("{s}"))?;
    let text = match &r.stopped {
        Some(s) => format!("stopped at {} [{}]: {}\n", s.branch, s.code, s.message),
        None => format!("the stack is merged up to {}\n", r.branch),
    };
    if let (Some(s), true) = (&r.stopped, r.merged.is_empty()) {
        return Err(agentvc_core::automerge::stopped_error(s).into());
    }
    Ok((json!(r), text))
}

pub fn run(cwd: &Path, cmd: StackCmd) -> anyhow::Result<(Value, String)> {
    if let Some((target, queue, op, true)) = edit_of(&cmd) {
        let target = target.unwrap_or_else(|| cwd.to_string_lossy().into_owned());
        let o = workspace::edit_full(
            cwd,
            &target,
            op,
            Some("cli"),
            queue,
            workspace::OnConflict::Resolve,
        )?;
        let text = resolve_text(&o);
        return Ok((json!(o), text));
    }
    if let Some((target, queue, op)) = remote_edit(&cmd) {
        let from = Window::open(cwd)
            .ok()
            .and_then(|w| workspace::locals(&w).ok().map(|l| (w, l)))
            .and_then(|(w, l)| l.into_iter().find(|x| x.git_dir == w.git_dir))
            .map(|l| l.record.id);
        let o = workspace::edit(cwd, &target, op, from.as_deref(), queue)?;
        let text = match o.outcome {
            RequestStatus::Applied => format!("applied in workspace {} ({})", target, o.request_id),
            _ => format!(
                "queued as {} in workspace {}: {}; cancel with `agentvc workspace cancel {}`",
                o.request_id,
                target,
                o.reason.as_deref().unwrap_or("busy"),
                o.request_id
            ),
        };
        return Ok((json!(o), text));
    }
    if let StackCmd::Merge {
        branch,
        method,
        repo,
        wait: true,
        timeout,
        ..
    } = &cmd
    {
        return merge_wait(cwd, branch, method, repo, *timeout);
    }
    // One changing stack command at a time per workspace, and edits other
    // workspaces queued here are applied first. `log` (which editors poll)
    // reads only, so queued edits keep waiting for the agent to stop.
    // `continue`/`abort` take the lock themselves (workspace::finish).
    let _lock = if matches!(
        cmd,
        StackCmd::Log { .. } | StackCmd::Continue | StackCmd::Abort
    ) {
        None
    } else {
        let w = Window::open(cwd)?;
        let l = workspace::lock(&w.git_dir)?;
        workspace::drain_locked(cwd)?;
        // Other clones of the space find this one's stack (#275) even when
        // nothing listed its workspaces yet.
        agentvc_core::checkouts::register(&w);
        Some(l)
    };
    // `stack get` of a stack another window here tracks moves it from
    // there, which that window's undo records (like `give`).
    let local_get = match &cmd {
        StackCmd::Get { target } => workspace::local_holder(cwd, target)?.is_some(),
        _ => false,
    };
    // Changing commands are recorded for `stack undo`.
    let undoable = !local_get
        && !matches!(
            cmd,
            StackCmd::Init { .. }
                | StackCmd::Log { .. }
                | StackCmd::Submit { .. }
                | StackCmd::Give { .. }
                | StackCmd::Undo { .. }
                | StackCmd::Continue
                | StackCmd::Abort
                | StackCmd::Checkout { .. }
                | StackCmd::Up
                | StackCmd::Down
                | StackCmd::Top
                | StackCmd::Bottom
        );
    // `give` records itself (with what it handed over); `continue` and
    // `abort` fold into the command that stopped on the conflict.
    let resume = matches!(cmd, StackCmd::Continue | StackCmd::Abort);
    let begun = (undoable || resume)
        .then(|| stackundo::begin(cwd))
        .flatten();
    let out = dispatch(cwd, cmd);
    if undoable {
        stackundo::finish(cwd, &undo_label(), begun);
    } else if resume {
        stackundo::finish_resume(cwd, &undo_label(), begun);
    }
    out
}

/// The command line as `stack undo --list` shows it.
fn undo_label() -> String {
    let label: Vec<String> = std::env::args()
        .skip_while(|a| a != "stack")
        .skip(1)
        .filter(|a| a != "--json")
        .collect();
    label.join(" ")
}

fn dispatch(cwd: &Path, cmd: StackCmd) -> anyhow::Result<(Value, String)> {
    let mut w = Window::open(cwd)?;
    Ok(match cmd {
        StackCmd::Init { trunk, remote } => {
            w.set_trunk(trunk.as_deref(), remote.as_deref())?;
            (
                json!({ "trunk": w.state.trunk, "remote": w.state.remote, "base_ref": w.base_ref() }),
                format!("this window stacks on {}", w.base_ref()),
            )
        }
        StackCmd::Log { all, prs } => {
            if prs {
                // Writes the stack: hold its lock (but apply no queued edits).
                let _l = workspace::lock(&w.git_dir)?;
                w = Window::open(cwd)?;
                w.refresh_prs(None)?;
            }
            let l = w.log(all)?;
            let text = log_text(&l);
            (json!(l), text)
        }
        StackCmd::Create {
            name,
            message,
            all,
            insert: true,
            keep_conflicts,
            ..
        } => {
            let (t, commit, r) =
                w.insert(name.as_deref(), message.as_deref(), all, keep_conflicts)?;
            let text = format!(
                "created {} on {}{}\n{}",
                t.name,
                t.parent,
                match &commit {
                    Some(c) => format!(" with commit {}", short(c)),
                    None => " (nothing staged, no commit)".into(),
                },
                restack_text(&r)
            );
            (json!({ "branch": t, "commit": commit, "restack": r }), text)
        }
        StackCmd::Create {
            name,
            message,
            all,
            reset,
            ..
        } => {
            let (t, commit) = if reset {
                w.create_reset(name.as_deref(), message.as_deref(), all)?
            } else {
                w.create(name.as_deref(), message.as_deref(), all)?
            };
            let text = format!(
                "created {} on {}{}",
                t.name,
                if t.parent == w.state.trunk {
                    w.base_ref()
                } else {
                    t.parent.clone()
                },
                match &commit {
                    Some(c) => format!(" with commit {}", short(c)),
                    None => " (nothing staged, no commit)".into(),
                }
            );
            (json!({ "branch": t, "commit": commit }), text)
        }
        StackCmd::Modify {
            message,
            all,
            commit,
            keep_conflicts,
        } => {
            let (c, r) = w.modify(message.as_deref(), all, commit, keep_conflicts)?;
            let text = format!("committed {}\n{}", short(&c), restack_text(&r));
            (json!({ "commit": c, "restack": r }), text)
        }
        StackCmd::Restack {
            branch,
            keep_conflicts,
            ..
        } => {
            let scope: Option<HashSet<String>> = match &branch {
                Some(b) => {
                    if !w.tracks(b) {
                        return Err(agentvc_core::Error::Stack {
                            code: "not_in_stack",
                            message: format!("branch {b} is not in this window's stack"),
                            details: Some(json!({ "branch": b })),
                        }
                        .into());
                    }
                    Some(w.upstack(b))
                }
                None => None,
            };
            let r = w.restack(scope.as_ref(), keep_conflicts)?;
            let text = restack_text(&r);
            (json!(r), text)
        }
        StackCmd::Sync {
            no_fetch,
            keep_merged,
            keep_conflicts,
            ..
        } => {
            let s = w.sync(!no_fetch, !keep_merged, keep_conflicts)?;
            let mut text = String::new();
            if s.fetched {
                text += &format!("fetched {} {}\n", w.base_ref(), short(&s.base));
            }
            if !s.pruned.is_empty() {
                text += &format!(
                    "pruned {} (deleted on {})\n",
                    s.pruned.join(", "),
                    w.state.remote
                );
            }
            for m in &s.merged {
                match s.trashed.iter().find(|t| &t.branch == m) {
                    Some(t) => {
                        text += &format!(
                            "{m} is merged: removed from the stack and deleted (was {}; restore with `{}`)\n",
                            short(&t.tip),
                            t.restore
                        )
                    }
                    None => text += &format!("{m} is merged: removed from the stack\n"),
                }
            }
            if let Some(t) = &s.switched_to {
                text += &format!("switched to {t}\n");
            }
            text += &restack_text(&s.restack);
            (json!(s), text)
        }
        StackCmd::Adopt {
            branch,
            parent,
            no_chain,
            no_fetch,
        } => {
            // Best effort: offline, adopt on the trunk as last fetched.
            if !no_fetch {
                let _ = w.fetch_trunk();
            }
            let added = w.adopt(&branch, parent.as_deref(), !no_chain)?;
            let mut text = String::new();
            for t in &added {
                text += &format!("tracking {} on {}\n", t.name, t.parent);
            }
            if added.is_empty() {
                text = format!("{branch} is already tracked");
            }
            (json!({ "adopted": added }), text)
        }
        StackCmd::Describe { branch, describe } => {
            let p = w.preview_description(branch.as_deref(), describe.as_deref())?;
            let mut text = String::new();
            if let Some(t) = &p.title {
                text += &format!("# {t}\n\n");
            }
            text += &p.body;
            if let Some(e) = &p.error {
                text += &format!("\n\n(agentvc's own summary: {e})");
            }
            (json!(p), text)
        }
        StackCmd::Submit {
            branch,
            all,
            draft,
            force,
            repo,
            no_pr,
            describe,
            no_publish,
            no_above,
        } => {
            let r = w.submit(&SubmitOptions {
                branch,
                all,
                draft,
                force,
                repo,
                no_pr,
                describe,
                no_above,
            })?;
            let mut text = String::new();
            if let Some(rs) = &r.restack {
                text += &restack_text(rs);
            }
            if r.pushed.is_empty() {
                text += "branches already up to date on the remote\n";
            } else {
                text += &format!("pushed {}\n", r.pushed.join(", "));
            }
            if !r.above.is_empty() {
                text += &format!("with the branches above: {}\n", r.above.join(", "));
            }
            for h in &r.held {
                text += &format!("not pushed: {}\n", h.reason);
            }
            for p in &r.prs {
                text += &format!(
                    "{} #{} {} (into {})\n",
                    if p.created { "opened " } else { "updated" },
                    p.number,
                    p.url,
                    p.base
                );
                match (p.description.as_deref(), &p.description_error) {
                    (Some("agent"), _) => text += "  description written by an agent\n",
                    (Some("plain"), Some(e)) => {
                        text += &format!("  description: agentvc's summary ({e})\n")
                    }
                    (Some("edited"), _) => text += "  description: kept your edits\n",
                    _ => {}
                }
            }
            if let Some(n) = &r.native {
                for s in &n.stacks {
                    let prs: Vec<String> = s.prs.iter().map(|p| format!("#{p}")).collect();
                    match (s.action.as_str(), s.number) {
                        ("failed", _) => {
                            text += &format!(
                                "warning: could not stack {} on GitHub ({}); they stay plain stacked PRs\n",
                                prs.join(" "),
                                s.message.as_deref().unwrap_or("no reason given")
                            )
                        }
                        ("unchanged", _) => {}
                        (a, Some(num)) => {
                            text += &format!("GitHub stack #{num} {a}: {}\n", prs.join(" ← "))
                        }
                        _ => {}
                    }
                }
                if !n.unlinked.is_empty() {
                    let b: Vec<&str> = n.unlinked.iter().map(|(b, _)| b.as_str()).collect();
                    text += &format!(
                        "not stacked on GitHub (a branch with several children; GitHub stacks are linear): {}\n",
                        b.join(", ")
                    );
                }
            }
            let mut v = json!(r);
            if !no_publish {
                // So `workspace ls --remote` elsewhere sees this stack. A
                // remote refusing refs/agentvc/* only costs a warning.
                drop(w);
                match workspace::publish(cwd) {
                    Ok(p) => v["published"] = json!(p),
                    Err(e) => {
                        v["warnings"] = json!([format!("workspace not published: {e}")]);
                        text += &format!("warning: workspace not published: {e}\n");
                    }
                }
            }
            (v, text)
        }
        StackCmd::Move {
            branch,
            onto,
            keep_conflicts,
            ..
        } => {
            let r = w.move_onto(&branch, &onto, keep_conflicts)?;
            let text = format!("moved {branch} onto {onto}\n{}", restack_text(&r));
            (json!(r), text)
        }
        StackCmd::Rename {
            branch, new_name, ..
        } => {
            let t = w.rename(&branch, &new_name)?;
            (
                json!({ "branch": t }),
                format!("renamed {branch} to {}", t.name),
            )
        }
        StackCmd::Delete {
            branch,
            keep_conflicts,
            ..
        } => {
            let r = w.delete(&branch, keep_conflicts)?;
            let text = format!("deleted {branch}\n{}", restack_text(&r));
            (json!(r), text)
        }
        StackCmd::Squash {
            message,
            keep_conflicts,
        } => {
            let (c, r) = w.squash(message.as_deref(), keep_conflicts)?;
            let text = format!("squashed into {}\n{}", short(&c), restack_text(&r));
            (json!({ "commit": c, "restack": r }), text)
        }
        StackCmd::Give { branch, to } => {
            let path = if to.is_absolute() {
                to.clone()
            } else {
                cwd.join(&to)
            };
            // A directory, or a workspace id or name.
            let to = if path.is_dir() {
                path
            } else {
                // In this checkout or another clone of its space (#205).
                let l = workspace::find_local(&w, &to.to_string_lossy())?;
                l.path
            };
            // The receiving stack is changed too: hold its lock.
            let other = Window::open(&to)?;
            let _their_lock = (other.git_dir != w.git_dir)
                .then(|| workspace::lock(&other.git_dir))
                .transpose()?;
            let begun = stackundo::begin(cwd);
            let res = w.give(&branch, &to);
            let transfer = res.as_ref().ok().map(|m| stackundo::Transfer {
                window: other.git_dir.clone(),
                branches: m.clone(),
                outgoing: true,
            });
            stackundo::finish_with(cwd, &undo_label(), begun, transfer);
            let moved = res?;
            (
                json!({ "moved": moved, "to": to }),
                format!("gave {} to {}", moved.join(", "), to.display()),
            )
        }
        StackCmd::Untrack { branch } => {
            let t = w.untrack(&branch)?;
            (
                json!({ "untracked": t }),
                format!("stopped tracking {}", t.name),
            )
        }
        StackCmd::Fold { keep_conflicts } => {
            let r = w.fold(keep_conflicts)?;
            let mut text = format!("folded {} into {}\n", r.folded, r.into);
            if let Some(pr) = r.closed_pr {
                text += &format!(
                    "PR #{pr} of {} is superseded by {}'s: close it on GitHub\n",
                    r.folded, r.into
                );
            }
            text += &restack_text(&r.restack);
            (json!(r), text)
        }
        StackCmd::Split { names, .. } => {
            let added = w.split_by_commit(&names)?;
            let cur = w.current_branch().unwrap_or_default();
            let mut text = String::new();
            for t in &added {
                text += &format!(
                    "created {} on {} at {}\n",
                    t.name,
                    t.parent,
                    short(&w.branch_tip(&t.name).unwrap_or_default())
                );
            }
            text += &format!(
                "{cur} now sits on {}",
                added.last().map(|t| t.name.as_str()).unwrap_or("")
            );
            (json!({ "branch": cur, "created": added }), text)
        }
        StackCmd::Absorb {
            all,
            keep_conflicts,
        } => {
            let r = w.absorb(all, keep_conflicts)?;
            let mut text = String::new();
            for a in &r.absorbed {
                text += &format!("absorbed {} into {}\n", a.paths.join(", "), a.branch);
            }
            if !r.left.is_empty() {
                text += &format!(
                    "left staged (no branch below changed them): {}\n",
                    r.left.join(", ")
                );
            }
            text += &restack_text(&r.restack);
            (json!(r), text)
        }
        StackCmd::Merge {
            branch,
            method,
            repo,
            dry_run,
            when_ready,
            cancel,
            ..
        } => {
            if cancel {
                let off = w.cancel_merge(branch.as_deref())?;
                let text = if off.is_empty() {
                    "no merge was waiting\n".to_string()
                } else {
                    format!("called off: {}\n", off.join(", "))
                };
                return Ok((json!({ "cancelled": off }), text));
            }
            let opts = agentvc_core::stack::MergeOptions {
                branch,
                method,
                repo,
                dry_run,
                expect_checks: false,
            };
            if when_ready {
                let a = w.merge_when_ready(&opts)?;
                let text = format!(
                    "{} merges once its PRs are ready ({}); agentvcd does it, so keep it running (`agentvcd start`)\n",
                    a.branch,
                    a.pins.keys().cloned().collect::<Vec<_>>().join(", "),
                );
                return Ok((json!(a), text));
            }
            let r = w.merge_stack(&opts)?;
            let mut text = String::new();
            if let (Some(n), false) = (r.native_stack, r.merged.is_empty() && r.queued.is_empty()) {
                text += &format!("through GitHub stack #{n}, in one merge\n");
            }
            for m in &r.merged {
                text += &format!("merged {} (#{})\n", m.branch, m.number);
            }
            for m in &r.queued {
                text += &format!(
                    "queued {} (#{}) in the merge queue; `agentvc stack sync` drops it once it lands\n",
                    m.branch, m.number
                );
            }
            if dry_run && r.ready {
                if let Some((b, _)) = r.statuses.last() {
                    text += &format!("{b} is ready to merge\n");
                }
            }
            if let Some(s) = &r.stopped {
                text += &format!("stopped at {} [{}]: {}\n", s.branch, s.code, s.message);
            } else if !dry_run && r.queued.is_empty() {
                text += "the stack is merged up to there\n";
            }
            (json!(r), text)
        }
        StackCmd::Get { target } => {
            if let Some(h) = workspace::local_holder(cwd, &target)? {
                // Moved, not copied: two windows here tracking one stack
                // would both restack and push it (#275).
                let mut giver = Window::open(&h.path)?;
                let _their_lock = workspace::lock(&giver.git_dir)?;
                let begun = stackundo::begin(&h.path);
                let mut moved: Vec<String> = Vec::new();
                let mut res = Ok(());
                for root in &h.roots {
                    match giver.give(root, cwd) {
                        Ok(m) => moved.extend(m),
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    }
                }
                let transfer = (!moved.is_empty()).then(|| stackundo::Transfer {
                    window: w.git_dir.clone(),
                    branches: moved.clone(),
                    outgoing: true,
                });
                stackundo::finish_with(
                    &h.path,
                    "stack get (moved to another window)",
                    begun,
                    transfer,
                );
                res?;
                let text = format!(
                    "moved {} from {} ({}) to this window; it no longer tracks them there (`agentvc stack undo` in {} takes them back)",
                    moved.join(", "),
                    h.workspace,
                    h.path.display(),
                    h.path.display()
                );
                return Ok((
                    json!({ "workspace": h.workspace, "moved_from": h.path, "moved": moved }),
                    text,
                ));
            }
            drop(w);
            let (ws, r) = workspace::get(cwd, &target)?;
            let mut text = String::new();
            for t in &r.tracked {
                let how = if r.created.contains(&t.name) {
                    "created"
                } else if r.updated.contains(&t.name) {
                    "fast-forwarded"
                } else {
                    "up to date"
                };
                text += &format!("{} on {} ({how})\n", t.name, t.parent);
            }
            text += &format!(
                "tracking {} branch{} from workspace {ws}",
                r.tracked.len(),
                if r.tracked.len() == 1 { "" } else { "es" }
            );
            (json!({ "workspace": ws, "result": r }), text)
        }
        StackCmd::Checkout { branch } => {
            w.settle()?;
            let b = w.checkout(&branch)?;
            (json!({ "branch": b }), format!("switched to {b}"))
        }
        StackCmd::Continue | StackCmd::Abort => {
            let abort = matches!(cmd, StackCmd::Abort);
            drop(w);
            let f = workspace::finish(cwd, &cwd.to_string_lossy(), abort)?;
            let text = match f.outcome {
                "aborted" => "restack aborted; nothing more changed".to_string(),
                "stopped" => {
                    let paths: Vec<String> = f
                        .conflicts
                        .as_ref()
                        .map(|c| c.files.iter().map(|x| x.path.clone()).collect())
                        .unwrap_or_default();
                    format!("stopped on another conflict in {}: resolve, `git add`, then `agentvc stack continue`", paths.join(", "))
                }
                _ => "restack continued; the stack is up to date".to_string(),
            };
            (json!(f), text)
        }
        StackCmd::Undo { id, list } => {
            if list {
                let rows = stackundo::list(&w);
                let mut text = String::new();
                if rows.is_empty() {
                    text += "no stack commands recorded in this window yet\n";
                }
                for r in &rows {
                    text += &format!(
                        "{:>4}  {}{}{}\n",
                        r.id,
                        r.command,
                        if r.branches.is_empty() {
                            String::new()
                        } else {
                            format!("  ({})", r.branches.join(", "))
                        },
                        if r.undone { "  [undone]" } else { "" }
                    );
                }
                (json!({ "entries": rows }), text)
            } else {
                let u = stackundo::undo(&mut w, id)?;
                let text = format!(
                    "undid {} `{}`{}; `agentvc stack undo {}` redoes it",
                    u.undid,
                    u.command,
                    if u.branches.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", u.branches.join(", "))
                    },
                    u.entry
                );
                (json!(u), text)
            }
        }
        StackCmd::Up | StackCmd::Down | StackCmd::Top | StackCmd::Bottom => {
            let b = match cmd {
                StackCmd::Up => w.up()?,
                StackCmd::Down => w.down()?,
                StackCmd::Top => w.top()?,
                _ => w.bottom()?,
            };
            (json!({ "branch": b }), format!("switched to {b}"))
        }
    })
}
