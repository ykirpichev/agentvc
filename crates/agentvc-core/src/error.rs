use std::path::PathBuf;

/// Errors returned by agentvc-core. Every variant has a stable machine-readable
/// [`Error::code`] so agents can branch on it without parsing messages.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no agentvc space found at or above {0}; run it in a git repository (`agentvc init` sets one up)")]
    NoSpace(PathBuf),
    #[error("an agentvc space already exists at {0}")]
    SpaceExists(PathBuf),
    #[error("{kind} {id} not found")]
    NotFound { kind: &'static str, id: String },
    #[error("invalid reference {0:?}: expected aN (attempt) or sN (snapshot)")]
    BadRef(String),
    #[error("attempt a{id} is {status}; this needs an open attempt")]
    AttemptClosed { id: i64, status: String },
    #[error("object {0} is corrupt or has an unexpected type")]
    BadObject(String),
    #[error("path {0} is not inside any attempt view")]
    NotInView(PathBuf),
    #[error("{0} is not inside a git repository")]
    NotGitRepo(PathBuf),
    #[error("the space at {workdir} is in subdirectory {prefix:?} of its git repository; export needs the space at the repository root")]
    NotRepoRoot { workdir: PathBuf, prefix: String },
    #[error("invalid branch name {0:?}")]
    BadBranch(String),
    #[error("branch {0} already exists; pass --force to move it")]
    BranchExists(String),
    /// The branch has work the export would drop: its head is not an
    /// ancestor of the new commit and has not landed in the export's base
    /// (#213). Same code as [`Error::BranchExists`].
    #[error("branch {branch} already exists at {head} with work that is not in the export's base: {reason}; pass --force to move it anyway")]
    BranchNotLanded {
        branch: String,
        head: String,
        reason: String,
    },
    #[error("branch {0} is checked out in the host repository; export to another branch")]
    BranchCheckedOut(String),
    #[error("branch {branch} is checked out and its working tree has changes that the export would overwrite; commit or stash them first: {stderr}")]
    CheckoutDirty { branch: String, stderr: String },
    #[error("the remote {remote} refused the push of branch {branch}: this branch is not allowed for these credentials (push to the branch you may write to, e.g. with --branch or `agentvc config pr.branch`): {stderr}")]
    PushNotAllowed {
        remote: String,
        branch: String,
        stderr: String,
    },
    /// `agentvc stack` errors (#107), each with its own stable code.
    #[error("{message}")]
    Stack {
        code: &'static str,
        message: String,
        details: Option<serde_json::Value>,
    },
    #[error("git {cmd} failed: {stderr}")]
    Git { cmd: String, stderr: String },
    #[error(
        "a{attempt} has unresolved conflicts in {}; resolve them first (`agentvc conflicts list a{attempt}`, `agentvc resolve`, or edit the markers away and snapshot)",
        paths.join(", ")
    )]
    UnresolvedConflicts { attempt: i64, paths: Vec<String> },
    #[error("bad merge rule: {0}")]
    BadMergeRule(String),
    #[error("unknown config key {0:?}; known keys: {keys}", keys = crate::config::KEYS.iter().map(|k| k.name).collect::<Vec<_>>().join(", "))]
    BadConfigKey(String),
    #[error("cannot tell the GitHub repository from remote URL {0:?}; pass --repo owner/name")]
    BadRemote(String),
    #[error("no GitHub token: set GITHUB_TOKEN or GH_TOKEN, or sign in with `gh auth login`")]
    NoToken,
    #[error("GitHub API returned {status}: {message}")]
    GitHub { status: u16, message: String },
    #[error("the {backend} view backend is not available here: {reason}")]
    BackendUnavailable {
        backend: &'static str,
        reason: String,
    },
    #[error("the overlay view of attempt a{id} is not mounted and could not be mounted: {reason}")]
    ViewUnmounted { id: i64, reason: String },
    #[error(
        "rebasing a{attempt} onto {onto} conflicts in {}: {}; nothing was changed \
         (pass --keep-conflicts to write conflict markers into the view)",
        if paths.len() == 1 { "1 file".to_string() } else { format!("{} files", paths.len()) },
        paths.join(", ")
    )]
    Conflict {
        attempt: i64,
        onto: String,
        paths: Vec<String>,
    },
    #[error("the root attempt a1 is the host checkout; update it with git, not agentvc rebase")]
    RootAttempt,
    #[error(
        "taking from a{source_attempt} into a{attempt} conflicts in {}: {}; nothing was changed \
         (pass --keep-conflicts to write conflict markers into the view)",
        if paths.len() == 1 { "1 file".to_string() } else { format!("{} files", paths.len()) },
        paths.join(", ")
    )]
    TakeConflict {
        attempt: i64,
        source_attempt: i64,
        paths: Vec<String>,
    },
    #[error("nothing to take from a{source_attempt}: {reason}")]
    NothingToTake { source_attempt: i64, reason: String },
    #[error("invalid query: {0}")]
    BadQuery(String),
    #[error("bad annotation: {0}")]
    BadAnnotation(String),
    #[error("invalid --hunks {spec:?}: {reason}")]
    BadHunk { spec: String, reason: String },
    #[error(
        "{refname} on {remote} moved to {tip} while this space was syncing (another machine \
         synced at the same time); run `agentvc sync` again to merge it"
    )]
    SyncConflict {
        refname: String,
        remote: String,
        tip: String,
    },
    #[error(
        "this machine and the remote ({tip}) both changed {}: {}; pass --prefer ours or \
         --prefer theirs to settle it (everything else merges either way)",
        if conflicts.len() == 1 { "one value".to_string() } else { format!("{} values", conflicts.len()) },
        conflicts.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("; ")
    )]
    SyncDiverged {
        tip: String,
        conflicts: Vec<crate::syncmerge::FieldConflict>,
    },
    #[error("several spaces match on the remote: {}; pass --space <id>", ids.join(", "))]
    AmbiguousSpace { ids: Vec<String> },
    #[error("the tree of snapshot s{0} was pruned by `agentvc gc`; its metadata is kept, its files are gone")]
    TreePruned(i64),
    #[error("another `agentvc gc` is running in this space")]
    GcBusy,
    #[error("the space doesn't fit in a PR comment even without file contents ({0} characters)")]
    BundleTooLarge(usize),
    #[error("the space was not saved: push: {git}; PR comment: {pr}")]
    NotSaved { git: String, pr: String },
    #[error("the repository's {hook} hook failed{}; nothing was committed: {output}", exit_code.map(|c| format!(" (exit {c})")).unwrap_or_default())]
    HookFailed {
        hook: String,
        exit_code: Option<i32>,
        output: String,
    },
    #[error("the host checkout is on a detached HEAD; pass --onto <branch>")]
    DetachedHead,
    #[error("cannot run git hooks in the view of a{id}: {reason}")]
    NoViewGit { id: i64, reason: String },
    #[error("GitHub's API rate limit is used up{}", reset_at.map(|t| format!("; it resets at unix time {t}")).unwrap_or_default())]
    RateLimited { reset_at: Option<i64> },
    #[error("attempt a{0} has no pull request; open one with `agentvc pr a{0}`")]
    NoPr(i64),
    #[error("nothing to undo")]
    NothingToUndo,
    #[error("operation {op} ({kind}) cannot be undone")]
    NotUndoable { op: i64, kind: String },
    #[error("operation {op} was already undone by operation {by}; `agentvc undo {by}` redoes it")]
    AlreadyUndone { op: i64, by: i64 },
    #[error("cannot undo operation {op}: {reason}; nothing was changed")]
    UndoConflict { op: i64, reason: String },
    #[error(
        "applying would overwrite local changes in {}: {}; commit or stash them, \
         limit it with --paths, or pass --force",
        if paths.len() == 1 { "1 file".to_string() } else { format!("{} files", paths.len()) },
        paths.join(", ")
    )]
    DirtyWorktree { paths: Vec<String> },
    #[error("invalid tag name {name:?}: {reason}")]
    BadTagName { name: String, reason: &'static str },
    #[error("tag {0:?} already exists; delete it first with `agentvc tag -d {0}`")]
    TagExists(String),
    #[error("bad story boundary: {0}")]
    StoryBoundary(String),
    #[error("restacking change {change} conflicts in {}", paths.join(", "))]
    StoryConflict { change: String, paths: Vec<String> },
    #[error(
        "a{attempt} has work after its story in {}; run `agentvc story a{attempt} --absorb` \
         or `--append TITLE`, or export with --squash",
        paths.join(", ")
    )]
    StoryStale { attempt: i64, paths: Vec<String> },
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not start {program:?}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("walk error: {0}")]
    Walk(#[from] ignore::Error),
}

impl Error {
    /// Stable error code, safe to match on from scripts and agents.
    pub fn code(&self) -> &'static str {
        if self.is_disk_full() {
            return "disk_full";
        }
        match self {
            Error::NoSpace(_) => "no_space",
            Error::Stack { code, .. } => code,
            Error::SpaceExists(_) => "space_exists",
            Error::NotFound { .. } => "not_found",
            Error::BadRef(_) => "bad_ref",
            Error::AttemptClosed { .. } => "attempt_closed",
            Error::BadObject(_) => "bad_object",
            Error::NotInView(_) => "not_in_view",
            Error::NotGitRepo(_) => "not_git_repo",
            Error::NotRepoRoot { .. } => "not_repo_root",
            Error::BadBranch(_) => "bad_branch",
            Error::BranchExists(_) | Error::BranchNotLanded { .. } => "branch_exists",
            Error::BranchCheckedOut(_) => "branch_checked_out",
            Error::CheckoutDirty { .. } => "checkout_dirty",
            Error::PushNotAllowed { .. } => "push_not_allowed",
            Error::Git { .. } => "git",
            Error::BadConfigKey(_) => "bad_config_key",
            Error::BadMergeRule(_) => "bad_merge_rule",
            Error::UnresolvedConflicts { .. } => "unresolved_conflicts",
            Error::BadRemote(_) => "bad_remote",
            Error::NoToken => "no_token",
            Error::GitHub { .. } => "github",
            Error::BackendUnavailable { .. } => "backend_unavailable",
            Error::ViewUnmounted { .. } => "view_unmounted",
            Error::Conflict { .. } | Error::TakeConflict { .. } => "conflict",
            Error::SyncDiverged { .. } => "sync_conflict",
            Error::NothingToTake { .. } => "nothing_to_take",
            Error::BadHunk { .. } => "bad_hunk",
            Error::BadQuery(_) => "bad_query",
            Error::BadAnnotation(_) => "bad_annotation",
            Error::RootAttempt => "root_attempt",
            Error::SyncConflict { .. } => "sync_conflict",
            Error::AmbiguousSpace { .. } => "ambiguous_space",
            Error::TreePruned(_) => "tree_pruned",
            Error::GcBusy => "gc_busy",
            Error::BundleTooLarge(_) => "bundle_too_large",
            Error::NotSaved { .. } => "not_saved",
            Error::HookFailed { .. } => "hook_failed",
            Error::DetachedHead => "detached_head",
            Error::NoViewGit { .. } => "no_view_git",
            Error::RateLimited { .. } => "rate_limited",
            Error::NoPr(_) => "no_pr",
            Error::NothingToUndo => "nothing_to_undo",
            Error::NotUndoable { .. } => "not_undoable",
            Error::AlreadyUndone { .. } => "already_undone",
            Error::UndoConflict { .. } => "undo_conflict",
            Error::DirtyWorktree { .. } => "dirty_worktree",
            Error::BadTagName { .. } => "bad_tag_name",
            Error::TagExists(_) => "exists",
            Error::StoryBoundary(_) => "bad_boundary",
            Error::StoryConflict { .. } => "story_conflict",
            Error::StoryStale { .. } => "story_stale",
            Error::Io { .. } => "io",
            Error::Spawn { .. } => "spawn_failed",
            Error::Db(_) => "db",
            Error::Walk(_) => "walk",
        }
    }

    /// Structured details for errors that carry more than a message, merged
    /// into the `error` object of `--json` output.
    pub fn details(&self) -> Option<serde_json::Value> {
        match self {
            Error::Conflict {
                attempt,
                onto,
                paths,
            } => Some(serde_json::json!({
                "attempt": format!("a{attempt}"),
                "onto": onto,
                "paths": paths,
            })),
            Error::HookFailed {
                hook,
                exit_code,
                output,
            } => {
                Some(serde_json::json!({ "hook": hook, "exit_code": exit_code, "output": output }))
            }
            Error::AlreadyUndone { op, by } => Some(serde_json::json!({ "op": op, "by": by })),
            Error::UndoConflict { op, .. } => Some(serde_json::json!({ "op": op })),
            Error::DirtyWorktree { paths } => Some(serde_json::json!({ "paths": paths })),
            Error::UnresolvedConflicts { attempt, paths } => Some(serde_json::json!({
                "attempt": format!("a{attempt}"),
                "paths": paths,
            })),
            Error::StoryConflict { change, paths } => {
                Some(serde_json::json!({ "change": change, "paths": paths }))
            }
            Error::StoryStale { attempt, paths } => Some(serde_json::json!({
                "attempt": format!("a{attempt}"),
                "paths": paths,
            })),
            Error::TakeConflict {
                attempt,
                source_attempt,
                paths,
            } => Some(serde_json::json!({
                "attempt": format!("a{attempt}"),
                "source": format!("a{source_attempt}"),
                "paths": paths,
            })),
            Error::SyncDiverged { tip, conflicts } => {
                Some(serde_json::json!({ "tip": tip, "conflicts": conflicts }))
            }
            Error::Stack { details, .. } => details.clone(),
            Error::RateLimited { reset_at } => Some(serde_json::json!({ "reset_at": reset_at })),
            Error::AmbiguousSpace { ids } => Some(serde_json::json!({ "spaces": ids })),
            Error::SyncConflict { refname, tip, .. } => {
                Some(serde_json::json!({ "ref": refname, "tip": tip }))
            }
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What to do about `disk_full` (#100).
pub const DISK_FULL_HINT: &str = "the disk is full. Closed attempts' views (each with its own build dirs) and overlay layers are usually what fills it: `agentvc gc --keep-views-days 0` deletes the views of every closed attempt (their history stays)";

impl Error {
    /// The disk (or this session's disk allowance) ran out: ENOSPC from a
    /// file operation, or from a git or child command.
    pub fn is_disk_full(&self) -> bool {
        let full = |e: &std::io::Error| {
            matches!(e.raw_os_error(), Some(28) | Some(112))
                || e.kind() == std::io::ErrorKind::StorageFull
        };
        match self {
            Error::Io { source, .. } | Error::Spawn { source, .. } => full(source),
            Error::Git { stderr, .. } => {
                let s = stderr.to_ascii_lowercase();
                s.contains("no space left on device") || s.contains("disk quota exceeded")
            }
            _ => false,
        }
    }
}

/// Attach a path to an `std::io::Error`.
pub(crate) trait IoContext<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        self.map_err(|source| Error::Io {
            path: path.into(),
            source,
        })
    }
}

#[cfg(test)]
mod disk_full_tests {
    use super::*;

    #[test]
    fn enospc_is_disk_full() {
        let e = Error::Io {
            path: "x".into(),
            source: std::io::Error::from_raw_os_error(28),
        };
        assert_eq!(e.code(), "disk_full");
        let g = Error::Git {
            cmd: "commit".into(),
            stderr: "fatal: unable to write: No space left on device".into(),
        };
        assert_eq!(g.code(), "disk_full");
        let other = Error::Io {
            path: "x".into(),
            source: std::io::Error::from_raw_os_error(2),
        };
        assert_eq!(other.code(), "io");
    }
}
