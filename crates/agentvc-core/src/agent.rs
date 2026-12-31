//! Agents: a coding agent started from one point on one workspace's stack.
//!
//! The flow is workspace, then a branch of its stack (or main), then a
//! prompt. Each agent works in its own git worktree on its own branch, so
//! several agents can start from the same branch and none of them touches
//! the workspace's checkout. When it stops, its work is committed, the
//! repo's check command runs, and the result waits for review. Landing puts
//! it on the workspace's stack:
//!
//! - [`Mode::New`]: the agent's branch joins the stack as a child of the
//!   start branch (like `stack create`).
//! - [`Mode::Revise`]: the start branch moves to the agent's commit and the
//!   branches above it restack (like `stack modify`).
//!
//! An agent asked for several reviews commits each one on its own branch
//! with [`commit_review`] (`agentvc agent commit`, the MCP tool
//! `commit_review`), each stacked on the one before. Branches it made with
//! plain git in its worktree count the same way ([`Agent::stack`]); landing
//! puts the whole chain on the workspace's stack, in order.
//!
//! With auto-land (a workspace setting, on by default, overridable per
//! agent) a turn that ends with its checks passing lands by itself, so the
//! person goes straight to reviewing the branch. A landed agent still takes
//! replies and review comments: it gets a fresh worktree at the branch its
//! work landed on, and its next result lands as a new version of it.
//!
//! Everything lives in files under `<git-common-dir>/agentvc/agents/agN/`,
//! so the CLI, the daemon, the MCP server inside the agent and the worker
//! process that supervises it all read and write the same state:
//!
//! - `agent.json`: the [`Agent`] record (written under `agent.lock`).
//! - `steps.jsonl`: what the agent did, one [`Step`] per line.
//! - `output.log`: the runner's raw output; `worker.log`: the worker's.
//! - `answers/<question>.json`: answers to [`ask`] and [`approve`].
//!
//! The agent's worktree lives outside `.git` (Claude Code refuses to edit
//! files under a `.git` directory): in `git config agentvc.agent-worktrees`,
//! else `~/.agentvc/worktrees/<repo>-<hash>/agN`. Its git directory carries
//! an `agentvc-agent` marker that hides it from the workspace list.
//!
//! Runners: Claude Code headless (`claude -p --output-format stream-json`)
//! with agentvc's MCP server attached, so `ask_human` and the permission
//! prompt tool `approve` reach the person in the UI; or any shell command
//! (`AGENTVC_AGENT_PROMPT` holds the prompt, and `"$AGENTVC_BIN" agent
//! ask` asks the person a question).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, IoContext, Result};
use crate::export::HostRepo;
use crate::run::pid_alive;
use crate::space::now;
use crate::stack::{canon, slug, Window};
use crate::workspace::{self, EditOutcome, Op, RequestStatus};

/// Agents that may work at once on one machine, unless
/// `git config agentvc.agents-max` says otherwise. A safety cap across all
/// workspaces; each workspace can set a lower `max` of its own.
pub const DEFAULT_LIMIT: usize = 8;

/// A running agent with no runner output for this long is marked
/// `stalled` (it needs a look), unless `git config agentvc.agents-stall-after`
/// says otherwise (`30s`, `15m`, `2h`; `0` turns it off).
pub const DEFAULT_STALL_AFTER: i64 = 15 * 60;
/// A turn that runs this long (time spent waiting on a person not counted)
/// is stopped and the agent fails, unless `agentvc.agents-turn-timeout`
/// says otherwise (`0` turns it off).
pub const DEFAULT_TURN_TIMEOUT: i64 = 4 * 3600;
/// Landed and discarded agents move to the archive this long after they
/// finished, unless `agentvc.agents-archive-after` says otherwise (`0`
/// keeps them). `agentvc agent show agN` still finds them.
pub const DEFAULT_ARCHIVE_AFTER: i64 = 14 * 86400;

/// Runners an agent can use.
pub const RUNNERS: &[&str] = &["claude", "codex", "cursor", "command"];
/// Permission levels for Claude Code agents, the default first.
pub const PERMISSIONS: &[&str] = &["auto", "edits", "ask", "bypass"];
/// The permission level when nothing sets one.
pub const DEFAULT_PERMISSIONS: &str = "auto";
/// Whether agents land by themselves when nothing says.
pub const DEFAULT_AUTO_LAND: bool = true;
/// What conflicts do, the default first.
pub const CONFLICTS: &[&str] = &["agent", "manual"];
/// Who writes the summary of a PR on `stack submit`, the default first:
/// an agent (the workspace's runner) from the diff, commits and
/// conversation; agentvc's own `plain` summary; or `off` (left alone).
pub const PR_DESCRIPTIONS: &[&str] = &["agent", "plain", "off"];
/// What failing PR checks do; the first is the default.
pub const REVIEWS: &[&str] = &["off", "agent"];
pub const FIX_CHECKS: &[&str] = &["agent", "manual"];
/// Fix agents a PR gets by itself, over all its heads, before failing
/// checks wait for a person (`git config agentvc.agent-fix-checks-tries`).
pub const DEFAULT_FIX_TRIES: usize = 3;
/// Effort levels: Claude Code's (low..max) and Codex's (minimal..xhigh).
pub const EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// Claude Code's `--permission-mode` for an agentvc permission level.
pub fn claude_permission_mode(level: Option<&str>) -> &'static str {
    match level.unwrap_or(DEFAULT_PERMISSIONS) {
        "edits" => "acceptEdits",
        "ask" => "default",
        "bypass" => "bypassPermissions",
        _ => "auto",
    }
}

/// How agents started in one workspace run. Kept in the workspace's
/// `stack.json` (so it is published with the workspace); every field is
/// optional and falls back to repo `git config agentvc.agent-*`, then to
/// the defaults.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSettings {
    /// `claude` (Claude Code, default), `codex`, `cursor` or `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// The shell command of the `command` runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model thinks: Claude Code's `--effort` (low, medium,
    /// high, xhigh, max), Codex's `model_reasoning_effort` (minimal, low,
    /// medium, high, xhigh). Unset: the tool's own setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Check command run when an agent stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Claude Code: `auto` (Claude Code's auto mode: a safety check
    /// approves routine steps, risky ones come to you; default), `edits`
    /// (edit files, ask before commands), `ask` (ask before edits too) or
    /// `bypass` (never ask, no checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// Claude Code: run commands in its sandbox, which lets them write only
    /// inside the agent's worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// Agents working at once in this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<usize>,
    /// Land an agent's work by itself when it finishes with its checks
    /// passing (default on): no Land click, the result is on the stack to
    /// review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_land: Option<bool>,
    /// What a restack that conflicts does when you asked agentvc to resolve
    /// it: `agent` (an agent resolves each conflicting branch in its own
    /// worktree and you review the result; default) or `manual` (it stops
    /// in the workspace for you).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<String>,
    /// Who writes PR descriptions on `stack submit`: `agent` (default; the
    /// runner above reads the diff, commits and the agent's conversation),
    /// `plain` (agentvc's own summary, no agent) or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_descriptions: Option<String>,
    /// What a submitted branch whose PR checks fail does: `agent` (an agent
    /// fixes it in its own worktree, and the fix lands and is pushed by
    /// itself when its checks pass; default) or `manual` (it waits for you).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_checks: Option<String>,
    /// How an agent's worktree gets the workspace's build and dependency
    /// folders (`target`, `node_modules`, ...), so its first build is warm:
    /// `auto` (copy-on-write clones where the filesystem can, else none;
    /// default), `copy` (else copy them), `hardlink` (else hard-link the
    /// files) or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// The folders to seed, relative to the workspace (`*` matches one
    /// folder level). Unset: git config `agentvc.seed`, else the usual
    /// build and dependency folders that git ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_paths: Option<Vec<String>>,
    /// One build at a time in this space on this machine: agents' check
    /// commands and their build tools ([`build_commands`](Self::build_commands))
    /// wait for each other (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_lock: Option<bool>,
    /// The build tools that take the build lock inside an agent's worktree.
    /// Unset: [`crate::buildlock::DEFAULT_COMMANDS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_commands: Option<Vec<String>>,
    /// Files git ignores that an agent's worktree gets a copy of, relative
    /// to the workspace (`*` works within one folder or file name). Unset:
    /// git config `agentvc.env-file`, else
    /// [`crate::workspace::DEFAULT_ENV_FILES`]; `none` copies nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_files: Option<Vec<String>>,
    /// Shell command run once in each fresh agent worktree, before the agent
    /// starts (`npm ci`). When it fails the agent does not start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// Who looks at an agent's finished work first: `off` (you; default) or
    /// `agent` (a second agent reviews it, and what it finds goes back to
    /// the first one before the work lands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    /// The program that reviews (a `runner`). Unset: the one that runs the
    /// agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// The reviewer's model. Unset: the agents' when it is the same program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_model: Option<String>,
}

impl AgentSettings {
    pub fn is_empty(&self) -> bool {
        *self == AgentSettings::default()
    }
}
/// Environment variable that points the MCP tools at their agent.
pub const ENV_DIR: &str = "AGENTVC_AGENT_DIR";
/// Environment variable naming the Claude Code program (default `claude`).
pub const ENV_CLAUDE: &str = "AGENTVC_CLAUDE";
const RECORD: &str = "agent.json";
/// File in an agent worktree's git directory that marks it as one.
pub const AGENT_MARKER: &str = "agentvc-agent";
const STEPS: &str = "steps.jsonl";
const OUTPUT: &str = "output.log";
/// The reply an agent is writing, as it streams in; empty between replies.
const LIVE: &str = "live.md";
/// How often the streamed reply is written out while it grows.
const LIVE_EVERY: Duration = Duration::from_millis(80);
/// The subdirectory of an agents root that archived agents move to.
const ARCHIVE: &str = "archive";
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Marks an agent whose worktree has had its build folders seeded.
const SEEDED: &str = "seeded";
/// Marks an agent whose fresh worktree still has to run its setup command.
const SETUP_DUE: &str = "setup-due";
/// How the status line starts while the setup command runs.
const SETTING_UP: &str = "Setting up: ";
/// The status line while a second agent reviews its work.
const IN_REVIEW: &str = "Being reviewed";
/// How often a reviewer's comments go back to the agent before a person has
/// to look.
const MAX_REVIEW_ROUNDS: u32 = 2;
/// The first of an agent's own ports, for its app and tests.
pub const ENV_PORT: &str = "AGENTVC_PORT";
/// The checkout an agent's worktree was made from.
pub const ENV_WORKSPACE_DIR: &str = "AGENTVC_WORKSPACE_DIR";
/// How many ports in a row each agent gets.
pub const PORTS: u16 = 10;
/// Agents' ports: below the ranges systems hand out by themselves.
const PORT_RANGE: std::ops::Range<u16> = 20000..30000;
const LOCK_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(300);
const TAIL_LINES: usize = 20;

const SYSTEM_PROMPT: &str = "You are one of several agents a person runs from the agentvc control center. \
You work in your own git worktree, on a branch agentvc made for you. agentvc does the version control here, \
not you: do not run git commit, git checkout -b, git switch -c, git push or gh, and do not open pull requests. \
agentvc commits what you leave in the worktree when you stop; the person reviews it, lands it on their stack \
and opens the PRs from there. \
When the person wants several reviews (several PRs, or a stack of PRs), do them one at a time: finish one \
change, then call the commit_review tool with a short branch name and a commit message. It commits that \
change as its own review and you continue on a new branch stacked on top; the last review is committed for \
you when you stop. This needs no permission and replaces git branches, commits and pushes. \
Follow what the person asks about the history too, whatever the result mode below says: to squash a \
branch, combine commits or PRs, or reword a commit message, call squash_branch (one commit per branch; \
its message rewords) and fold_branch (merge a branch into the one below it, so two PRs become one). They \
change the person's stack right away, in place; don't make a new branch, a new commit or file changes \
for these. If that is all the person asked, stop after them: nothing new lands. \
When you need a decision from the person, call the ask_human tool with one short question instead of guessing; \
they answer in the control center. When the person sends review comments, address each one, reply in its \
thread with reply_comment and mark it done with resolve_comment; before you finish, call review_comments to check \
none is left open. Finish with a short summary of what you changed.";

/// The system prompt for `a`: [`SYSTEM_PROMPT`] and where its work goes.
fn system_prompt(a: &Agent) -> String {
    let at = &a.start.branch;
    let where_ = match a.mode {
        Mode::Revise => format!(
            "You started on branch {at} of the person's stack; what you change becomes the new version of {at} (the branches above it restack)."
        ),
        Mode::Resolve => format!("You resolve a conflict on branch {at}; change nothing else."),
        Mode::New | Mode::Auto => format!(
            "You started on branch {at} of the person's stack; what you change lands as a new branch on top of {at}."
        ),
    };
    let swarm = a
        .swarm
        .as_ref()
        .map(|l| format!(" {}", crate::swarm_run::briefing(l, true)))
        .unwrap_or_default();
    let ports = ports_note(a).map(|n| format!(" {n}")).unwrap_or_default();
    format!("{SYSTEM_PROMPT} {where_}{ports}{swarm}")
}

/// Tells the agent which ports are its own.
fn ports_note(a: &Agent) -> Option<String> {
    let p = a.port?;
    Some(format!(
        "Other agents may run this app on this machine too: when you start a server, use ports {p} to {} ($AGENTVC_PORT is {p}), and stop it when you are done.",
        p + PORTS - 1
    ))
}

fn agent_err(code: &'static str, message: impl Into<String>) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: None,
    }
}

fn agent_err_with(code: &'static str, message: impl Into<String>, details: Value) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: Some(details),
    }
}

// ---- the record --------------------------------------------------------------

/// Where an agent's result goes.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A new branch on top of the start branch.
    New,
    /// A new version of the start branch.
    Revise,
    /// The resolution of the start branch's conflicting restack
    /// ([`Agent::conflict`]); landing finishes that restack.
    Resolve,
    /// Only in a [`StartRequest`]: [`Mode::Revise`] when the prompt asks to
    /// change the start branch itself (squash it, reword it, fix its
    /// review, update its PR; see [`guess_mode`]), else [`Mode::New`]. An
    /// agent's own mode is never `auto`.
    Auto,
}

/// What a prompt asks for, when the person left the result to agentvc:
/// changing the branch it starts from ([`Mode::Revise`]: squash, fold,
/// reword, amend, address its review, update its PR) or new work on top
/// of it ([`Mode::New`]). The trunk is never revised.
pub fn guess_mode(prompt: &str) -> Mode {
    static EDIT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = EDIT.get_or_init(|| {
        regex::Regex::new(
            r"(?ix)
            \b(squash\w*|fold\w*|reword\w*|amend\w*|fixup|rebase\w*|restack\w*)\b
            | \b(commit|pr|pull\ request)\s+(message|description|title|body)s?\b
            | \b(description|title|body)\s+of\s+(the\s+|this\s+|my\s+)?(pr|pull\ request|commit|branch)\b
            | \b(this|the\s+current|current|same)\s+(branch|pr|pull\ request|commit)\b
            | \b(in|into)\s+(place|one\s+(commit|pr|branch))\b
            | \b(combine|merge|collapse|join)\s+(the\s+|these\s+|all\s+)?(\w+\s+)?(commits|branches|prs|changes)\b
            | \b(address|fix|resolve|apply)\s+(the\s+|all\s+)?(review|comments|feedback)\b
            | \brewrite\s+(the\s+)?history\b",
        )
        .expect("valid regex")
    });
    if re.is_match(prompt) {
        Mode::Revise
    } else {
        Mode::New
    }
}

/// Words that say little in a branch name made from a prompt.
const FILLER: &[&str] = &[
    "a", "about", "actually", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be",
    "been", "but", "by", "can", "could", "do", "does", "for", "from", "go", "good", "great", "has",
    "have", "here", "hey", "hi", "how", "i", "i'd", "i'm", "if", "im", "in", "into", "is", "it",
    "it's", "its", "just", "kindly", "let", "lets", "let's", "like", "looks", "look", "make", "me",
    "my", "need", "needs", "now", "of", "ok", "okay", "on", "or", "our", "pls", "please", "plz",
    "really", "seems", "should", "so", "some", "sure", "than", "that", "the", "them", "then",
    "there", "these", "they", "think", "this", "those", "to", "too", "us", "very", "want", "was",
    "we", "well", "what", "when", "which", "will", "with", "would", "you", "your",
];

/// A short branch name for a prompt: its first few words that say
/// something ("I think changes looks small enough, please squash" ->
/// `changes-small-enough-squash`), at most 4 words and about 32 characters.
pub fn branch_name(prompt: &str) -> String {
    let line = prompt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    let words: Vec<String> = line
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '\''))
        .map(|w| w.trim_matches('\'').to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let mut keep: Vec<String> = words
        .iter()
        .filter(|w| !FILLER.contains(&w.as_str()))
        .map(|w| w.replace('\'', ""))
        .collect();
    if keep.is_empty() {
        keep = words.iter().map(|w| w.replace('\'', "")).collect();
    }
    let mut out = String::new();
    for w in keep.iter().take(4) {
        if !out.is_empty() && out.len() + 1 + w.len() > 32 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&w[..w.len().min(32)]);
    }
    slug(&out)
}

/// One state per agent; the UI shows it as one dot.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Waiting for a free slot on its machine.
    Queued,
    Running,
    /// Waiting for an answer to `ask_human`.
    Asking,
    /// Waiting for Approve or Deny on a command.
    NeedsApproval,
    /// Stopped and its checks passed (or there were none): review it.
    Ready,
    TestsFailing,
    /// The runner failed or its worker died.
    Failed,
    /// Stopped by a person.
    Stopped,
    /// Its landing waits in the workspace's edit queue (an agent works in
    /// that workspace's checkout); `landed` or back to how it was once the
    /// queued edit runs.
    Landing,
    Landed,
    Discarded,
}

impl AgentState {
    /// Queued or working: has (or waits for) a worker process.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            AgentState::Queued
                | AgentState::Running
                | AgentState::Asking
                | AgentState::NeedsApproval
        )
    }

    /// Holds one of the machine's slots.
    pub fn is_working(self) -> bool {
        matches!(
            self,
            AgentState::Running | AgentState::Asking | AgentState::NeedsApproval
        )
    }

    /// Landed or discarded: nothing more happens to it.
    pub fn is_closed(self) -> bool {
        matches!(self, AgentState::Landed | AgentState::Discarded)
    }

    /// Stopped with a result a person can review, reply to or land.
    pub fn is_done(self) -> bool {
        matches!(
            self,
            AgentState::Ready | AgentState::TestsFailing | AgentState::Failed | AgentState::Stopped
        )
    }
}

/// What an agent started from.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartPoint {
    /// A branch of the workspace's stack, or its trunk.
    pub branch: String,
    /// The commit the agent's branch was created at.
    pub commit: String,
    /// `branch` is the trunk (main).
    #[serde(default)]
    pub trunk: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// A question from `ask_human`, answered with text.
    Ask,
    /// A tool call waiting for Approve or Deny.
    Approve,
}

/// What an agent is waiting on a person for.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub kind: QuestionKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    pub asked_at: i64,
}

/// The answer file written for a [`Question`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub text: Option<String>,
    /// For approvals.
    #[serde(default)]
    pub allow: Option<bool>,
}

/// The repo's check command, run when the agent stops.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub passed: bool,
    /// The last lines of its output.
    pub tail: Vec<String>,
    pub duration_ms: i64,
}

/// What the agent changed, from its start commit to its branch tip.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentResult {
    pub commit: Option<String>,
    pub files: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub paths: Vec<String>,
    /// Each changed path with `added`, `modified` or `removed`.
    #[serde(default)]
    pub changes: Vec<FileKind>,
}

/// One changed path of an agent's result.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileKind {
    pub path: String,
    pub kind: String,
    /// Lines added and removed in this file (0 for a binary file).
    #[serde(default)]
    pub insertions: usize,
    #[serde(default)]
    pub deletions: usize,
    /// Names this exact change (the blob ids before and after). None while
    /// the agent works: its files have no ids until they are committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

/// How the result went onto the stack.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Landing {
    /// `applied`, or `queued` while an agent works in the workspace itself.
    pub outcome: RequestStatus,
    pub request_id: String,
    /// The stack branch that now holds the work.
    pub branch: String,
    pub at: i64,
    /// Landed by itself when the agent finished (auto-land), not by Land.
    #[serde(default)]
    pub automatic: bool,
    /// The state it goes back to if a queued landing fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<AgentState>,
    /// The branch its worktree had checked out, checked out there again if
    /// a queued landing fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// One message of the conversation with the agent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    /// `you` or `agent`.
    pub from: String,
    pub text: String,
    pub at: i64,
    /// `you` answering the agent's question or approval request: part of the
    /// ask under way, not a new one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer: bool,
}

/// One coding agent started from a stack.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    /// `agN`.
    pub id: String,
    /// A few words, from the prompt's first line.
    pub title: String,
    pub prompt: String,
    /// Workspace id and name.
    pub workspace: String,
    pub workspace_name: String,
    pub start: StartPoint,
    pub mode: Mode,
    /// The agent's own branch, checked out in `worktree`.
    pub branch: String,
    /// The branches holding its work, bottom first, when it made its own
    /// (one review each, with [`commit_review`] or plain git). Empty while
    /// all its work is on `branch`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<String>,
    pub worktree: PathBuf,
    /// `claude`, `codex`, `cursor` or `command`.
    pub runner: String,
    /// Claude Code permission level (`auto`, `edits`, `ask` or `bypass`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// Claude Code commands run in its sandbox.
    #[serde(default)]
    pub sandbox: bool,
    /// The workspace checkout it was started from, whose Claude Code setup
    /// (local settings, local MCP servers) it inherits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_from: Option<PathBuf>,
    /// The permission mode Claude Code reported when it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Effort level passed to the runner; unset uses the tool's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Check command run when it stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// How its worktree gets the workspace's build folders (the `seed`
    /// setting); unset is `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seed_paths: Vec<String>,
    /// Its builds and checks take the space's build lock; these are the
    /// build tools that do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_lock: Option<Vec<String>>,
    /// The ignored files its worktree gets (the `env_files` setting).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<String>,
    /// Command run once in its fresh worktree (the `setup` setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// Who reviews its finished work before it lands (the `review` setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<crate::reviewer::Reviewer>,
    /// How often the reviewer's comments went back to it since a person last
    /// wrote.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub review_rounds: u32,
    /// First of the [`PORTS`] ports that are its own on this machine
    /// (`$AGENTVC_PORT`), given when it first runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub machine: String,
    pub state: AgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// When the turn it is working on began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<i64>,
    /// Seconds spent running, summed over turns (and, on read, the turn
    /// under way).
    #[serde(default)]
    pub seconds: i64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u64,
    /// What it is doing now (or did last).
    #[serde(default)]
    pub last_step: Option<String>,
    #[serde(default)]
    pub question: Option<Question>,
    /// A reply waiting for the next turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reply: Option<String>,
    #[serde(default)]
    pub stop_requested: bool,
    /// A message came in with "send now": its runner is being interrupted,
    /// and the turn goes on with the message, not as a failure.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steer: bool,
    #[serde(default)]
    pub tests: Option<CheckResult>,
    #[serde(default)]
    pub result: Option<AgentResult>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub landed: Option<Landing>,
    /// Lands by itself when a turn ends with its checks passing.
    #[serde(default)]
    pub auto_land: bool,
    /// Why the last automatic landing did not happen; it waits for Land.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_error: Option<String>,
    #[serde(default)]
    pub messages: Vec<Message>,
    /// [`Mode::Resolve`]: the restack it resolves. Its worktree starts at
    /// `partial` with `tree` (conflict markers included) checked out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<crate::stack::HandOff>,
    /// [`Mode::Resolve`]: files that still had conflict markers when it
    /// stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers_left: Vec<String>,
    /// History edits it made right on its workspace's stack with
    /// [`edit_stack`] (`squash cleanup`, `fold docs`), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack_edits: Vec<String>,
    /// Started by itself to fix the failing checks of a PR: which PR head,
    /// and which checks. Its work lands as a new version of the branch and
    /// is pushed to the PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<CheckFix>,
    /// Its place in a swarm: its name there and the task it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<crate::swarm_run::Link>,
    /// Computed on read: the start branch moved since the agent started.
    #[serde(default)]
    pub stale: bool,
    /// Computed on read: running, but its runner has written nothing for
    /// `agentvc.agents-stall-after` (see [`DEFAULT_STALL_AFTER`]).
    #[serde(default)]
    pub stalled: bool,
    /// Computed on read: rank in the "Needs you" list (1 is most urgent),
    /// `None` when it does not need a person.
    #[serde(default)]
    pub urgency: Option<u8>,
    /// Computed on read: since when it has waited on a person.
    #[serde(default)]
    pub waiting_since: Option<i64>,
    /// Computed on read, while it works: the reply it is writing now, as
    /// far as it streamed in (Claude Code only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_text: Option<String>,
}

impl Agent {
    /// The rank in "Needs you": 1 blocked on a question or approval, 2
    /// failed or stalled, 3 tests failing, 4 ready for review, 5 ready but stale.
    pub fn compute_urgency(&self) -> Option<u8> {
        // A swarm's coordinator and verifiers have no work to review, and a
        // worker's is with its verifier first.
        if self.state == AgentState::Ready
            && self
                .swarm
                .as_ref()
                .is_some_and(|l| l.checking || l.role != crate::swarm::Role::Worker)
        {
            return None;
        }
        match self.state {
            AgentState::Asking | AgentState::NeedsApproval => Some(1),
            AgentState::Failed => Some(2),
            AgentState::Running if self.stalled => Some(2),
            AgentState::TestsFailing => Some(3),
            AgentState::Ready | AgentState::Stopped if self.stale => Some(5),
            AgentState::Ready | AgentState::Stopped => Some(4),
            _ => None,
        }
    }

    /// Past its run (done, landing, landed, ...), a status line the worker
    /// set while it set up or checked (making its copy, seeding, waiting for
    /// the build lock, running the check) says nothing true any more: drop
    /// it, for every runner (#276). What the runner itself did last stays.
    fn settle_last_step(&mut self) {
        const PHASES: [&str; 6] = [
            IN_REVIEW,
            SETTING_UP,
            "Making its own copy of the repo",
            "Seeding build folders",
            "Waiting for the build lock",
            "Checking: ",
        ];
        if !self.state.is_active()
            && self
                .last_step
                .as_deref()
                .is_some_and(|s| PHASES.iter().any(|p| s.starts_with(p)))
        {
            self.last_step = None;
        }
    }
}

/// One thing the agent did.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub at: i64,
    /// `text`, `tool`, `output` (a tool's result), `thinking`, `you`,
    /// `question`, `result`, `check` or `line`.
    pub kind: String,
    pub text: String,
    /// `tool` and its `output`: the tool call's id, which pairs them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `tool`: the tool's name (`Bash`, `Read`, `Edit`…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// `tool`: its whole input (the full command, the file written…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// `output`: the tool reported an error (a command that failed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    /// On read: long text or input was shortened here; the whole of it is
    /// in [`tool_call`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// Most of a tool's input or output kept in the steps file.
const STEP_KEEP: usize = 64 * 1024;
/// How much of a long output or input [`show`] sends; the rest on asking.
const STEP_SHOWN: usize = 3000;

/// `s` cut to about `max` bytes: its start and its end (the end of a
/// command's output usually says how it went), with how much was left out.
fn cut_middle(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_string(), false);
    }
    let head_end = floor_char(s, max / 3);
    let tail_start = ceil_char(s, s.len() - (max - max / 3));
    (
        format!(
            "{}\n… {} bytes not shown …\n{}",
            &s[..head_end],
            tail_start - head_end,
            &s[tail_start..]
        ),
        true,
    )
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Every string in `v` cut to `max` bytes; whether any was.
fn cut_strings(v: &mut Value, max: usize) -> bool {
    match v {
        Value::String(s) => {
            let (c, was) = cut_middle(s, max);
            if was {
                *s = c;
            }
            was
        }
        Value::Array(a) => a.iter_mut().fold(false, |acc, x| cut_strings(x, max) | acc),
        Value::Object(o) => o
            .values_mut()
            .fold(false, |acc, x| cut_strings(x, max) | acc),
        _ => false,
    }
}

impl Step {
    /// The step as [`show`] sends it: long output and input shortened.
    fn shortened(mut self) -> Step {
        if self.kind == "output" || self.kind == "tool" {
            let (t, a) = cut_middle(&self.text, STEP_SHOWN);
            self.text = t;
            let b = self
                .input
                .as_mut()
                .is_some_and(|i| cut_strings(i, STEP_SHOWN));
            self.cut = a || b;
        }
        self
    }
}

/// One tool call of an agent in full: the call and what it returned.
#[derive(Clone, Debug, Serialize)]
pub struct ToolCall {
    pub call: Option<Step>,
    pub output: Option<Step>,
}

/// The tool call `tool_id` of agent `id`, with its whole input and output.
pub fn tool_call(cwd: &Path, id: &str, tool_id: &str) -> Result<ToolCall> {
    let dir = agent_dir(cwd, id)?;
    let mut call = None;
    let mut output = None;
    for s in steps(&dir, 0) {
        if s.id.as_deref() == Some(tool_id) {
            if s.kind == "tool" {
                call = Some(s);
            } else if s.kind == "output" {
                output = Some(s);
            }
        }
    }
    if call.is_none() && output.is_none() {
        return Err(agent_err(
            "no_tool_call",
            format!("{id} made no tool call {tool_id}"),
        ));
    }
    Ok(ToolCall { call, output })
}

// ---- files -------------------------------------------------------------------

/// `<git-common-dir>/agentvc/agents` of the repo `w` belongs to.
pub fn agents_root(common_dir: &Path) -> PathBuf {
    common_dir.join("agentvc").join("agents")
}

/// Where this repo's agent worktrees go.
fn worktrees_home(w: &Window) -> Result<PathBuf> {
    if let Some(d) = config(w, "agentvc.agent-worktrees") {
        return Ok(PathBuf::from(d));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            agent_err(
                "no_home",
                "no home directory for agent worktrees; set git config agentvc.agent-worktrees",
            )
        })?;
    let repo = w
        .common_dir
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into());
    use sha1::Digest;
    let hash = hex::encode(sha1::Sha1::digest(
        w.common_dir.to_string_lossy().as_bytes(),
    ));
    Ok(home
        .join(".agentvc")
        .join("worktrees")
        .join(format!("{repo}-{}", &hash[..8])))
}

fn root_of(cwd: &Path) -> Result<PathBuf> {
    Ok(agents_root(&Window::open(cwd)?.common_dir))
}

/// The repo agent `a` works in: its workspace's, which can be another
/// checkout of the space than `cwd`'s (#160).
fn agent_window(cwd: &Path, a: &Agent) -> Result<Window> {
    let here = Window::open(cwd)?;
    match workspace::find_local(&here, &a.workspace) {
        Ok(l) if l.other_checkout => Window::open(&l.path),
        _ => Ok(here),
    }
}

/// The agent stores of every checkout in the space of `w` on this machine
/// (#160): its own first.
fn space_roots(w: &Window) -> Vec<PathBuf> {
    let mut out = vec![agents_root(&w.common_dir)];
    let (_, sib) = crate::checkouts::space_and_siblings(w);
    for p in sib {
        if let Ok(sw) = Window::open(&p) {
            let r = agents_root(&sw.common_dir);
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

fn read_agent(dir: &Path) -> Result<Agent> {
    let path = dir.join(RECORD);
    let text = fs::read_to_string(&path).at(&path)?;
    serde_json::from_str(&text)
        .map_err(|e| agent_err("bad_agent", format!("{}: {e}", path.display())))
}

fn write_agent(dir: &Path, a: &Agent) -> Result<()> {
    let tmp = dir.join(format!("{RECORD}.{}.tmp", std::process::id()));
    let mut stored = a.clone();
    stored.stale = false;
    stored.urgency = None;
    stored.waiting_since = None;
    let text = serde_json::to_string_pretty(&stored).expect("agent serializes");
    fs::write(&tmp, text).at(&tmp)?;
    fs::rename(&tmp, dir.join(RECORD)).at(dir.join(RECORD))
}

/// Held while changing `agent.json`; an OS lock, so a killed command never
/// leaves it behind and a slow one never loses it (#204).
struct RecordLock {
    _held: crate::filelock::FileLock,
}

fn lock_record(dir: &Path) -> Result<RecordLock> {
    let path = dir.join("agent.lock");
    match crate::filelock::acquire(&path, LOCK_WAIT, Duration::from_millis(20))? {
        Ok(l) => Ok(RecordLock { _held: l }),
        Err(holder) => {
            let by = holder
                .map(|h| format!(" ({})", h.describe()))
                .unwrap_or_default();
            Err(agent_err(
                "agent_locked",
                format!(
                    "{} is locked by another command{by}; try again",
                    path.display()
                ),
            ))
        }
    }
}

/// Change the record in `dir` under its lock.
fn update(dir: &Path, f: impl FnOnce(&mut Agent) -> Result<()>) -> Result<Agent> {
    let _lock = lock_record(dir)?;
    let mut a = read_agent(dir)?;
    f(&mut a)?;
    a.settle_last_step();
    a.updated_at = now();
    write_agent(dir, &a)?;
    Ok(a)
}

fn add_step(dir: &Path, kind: &str, text: &str) {
    write_step(
        dir,
        Step {
            at: now(),
            kind: kind.into(),
            text: text.into(),
            id: None,
            tool: None,
            input: None,
            error: false,
            cut: false,
        },
    );
}

fn write_step(dir: &Path, step: Step) {
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(STEPS))
    {
        let _ = writeln!(
            f,
            "{}",
            serde_json::to_string(&step).expect("step serializes")
        );
    }
}

/// The last `n` steps of an agent (all with `n == 0`).
/// The last `bytes` of a file (from a line start), without reading the rest.
fn read_tail(path: &Path, bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(bytes);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    if from == 0 {
        return text;
    }
    // Drop the partial first line.
    match text.find('\n') {
        Some(i) => text[i + 1..].to_string(),
        None => String::new(),
    }
}

/// The last `n` steps (all of them for 0). Reads only the end of the file
/// when that holds enough of them.
pub fn steps(dir: &Path, n: usize) -> Vec<Step> {
    let path = dir.join(STEPS);
    if n > 0 {
        // Steps are short; read more of the end until n of them fit.
        let mut bytes = 64 * 1024;
        loop {
            let text = read_tail(&path, bytes);
            let got: Vec<Step> = text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if got.len() >= n || bytes >= len {
                let from = got.len().saturating_sub(n);
                return got[from..].to_vec();
            }
            bytes *= 4;
        }
    }
    let text = fs::read_to_string(&path).unwrap_or_default();
    let all: Vec<Step> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let from = if n == 0 {
        0
    } else {
        all.len().saturating_sub(n)
    };
    all[from..].to_vec()
}

fn parse_agent_id(id: &str) -> Result<u64> {
    id.trim()
        .strip_prefix("ag")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| agent_err("bad_agent_id", format!("{id:?} is not an agent id (agN)")))
}

/// The directory of agent `id` in the repo containing `cwd`.
/// The directory of agent `id` in the repo containing `cwd`, or in another
/// checkout of its space on this machine (#160).
pub fn agent_dir(cwd: &Path, id: &str) -> Result<PathBuf> {
    let n = parse_agent_id(id)?;
    let own = root_of(cwd)?.join(format!("ag{n}"));
    if own.join(RECORD).exists() {
        return Ok(own);
    }
    let w = Window::open(cwd)?;
    let roots = space_roots(&w);
    // Live agents first, then archived ones.
    roots
        .iter()
        .map(|r| r.join(format!("ag{n}")))
        .chain(roots.iter().map(|r| r.join(ARCHIVE).join(format!("ag{n}"))))
        .find(|d| d.join(RECORD).exists())
        .ok_or_else(|| Error::NotFound {
            kind: "agent",
            id: format!("ag{n}"),
        })
}

/// A new agent directory in `root`, numbered past every agent in `roots`
/// too, so ids stay unique across the checkouts of a space.
fn new_agent_dir(root: &Path, roots: &[PathBuf]) -> Result<(String, PathBuf)> {
    fs::create_dir_all(root).at(root)?;
    let highest = |r: &Path| -> u64 {
        fs::read_dir(r)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        e.file_name()
                            .to_str()?
                            .strip_prefix("ag")?
                            .parse::<u64>()
                            .ok()
                    })
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    };
    // Archived agents keep their ids too.
    let mut n = roots
        .iter()
        .chain([&root.to_path_buf()])
        .flat_map(|r| [highest(r), highest(&r.join(ARCHIVE))])
        .max()
        .unwrap_or(0);
    loop {
        n += 1;
        let dir = root.join(format!("ag{n}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((format!("ag{n}"), dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).at(&dir),
        }
    }
}

fn title_of(prompt: &str) -> String {
    let line = prompt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut t: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        t = t.trim_end().to_string();
        t.push('…');
    }
    t
}

fn tail(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

fn git_in(dir: &Path) -> HostRepo {
    HostRepo {
        workdir: dir.to_path_buf(),
    }
}

/// `git config <key>` in the repo of `w`, if set.
/// `git config KEY` of the repo `w` is in, for settings kept there.
pub fn config_value(w: &Window, key: &str) -> Option<String> {
    config(w, key)
}

fn config(w: &Window, key: &str) -> Option<String> {
    w.ask_config(&["config", "--get", key])
        .filter(|s| !s.is_empty())
}

/// A length of time in seconds: `30s`, `15m`, `4h`, `14d`, or a bare
/// number of minutes. `0` means off.
/// The build tools that take the build lock when a workspace names none.
pub fn default_build_commands() -> Vec<String> {
    crate::buildlock::DEFAULT_COMMANDS
        .iter()
        .map(|c| c.to_string())
        .collect()
}

/// Every value of a multi-valued `git config` key; `None` when unset.
fn config_all(w: &Window, key: &str) -> Option<Vec<String>> {
    let v: Vec<String> = w
        .repo
        .git(&["config", "--get-all", key], None)
        .ok()?
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    (!v.is_empty()).then_some(v)
}

fn parse_duration(v: &str) -> Option<i64> {
    let v = v.trim();
    let (num, unit) = match v.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => (&v[..i], v[i..].trim()),
        None => (v, "m"),
    };
    let n: i64 = num.parse().ok()?;
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return None,
    };
    n.checked_mul(unit)
}

/// The duration setting `key` of the repo of `w`, in seconds.
fn duration_config(w: &Window, key: &str, default: i64) -> i64 {
    config(w, key)
        .and_then(|v| parse_duration(&v))
        .unwrap_or(default)
}

// ---- starting ----------------------------------------------------------------

/// What [`start`] needs.
#[derive(Clone, Debug)]
pub struct StartRequest {
    /// Workspace id, name or directory; defaults to the one containing `cwd`.
    pub workspace: Option<String>,
    /// Branch of its stack (or the trunk); defaults to its checked-out branch.
    pub from: Option<String>,
    /// An older commit of `from` to start at (a previous version).
    pub at: Option<String>,
    pub prompt: String,
    pub mode: Mode,
    pub model: Option<String>,
    /// Effort level; defaults to the workspace's, then the tool's own.
    pub effort: Option<String>,
    /// Check command; defaults to `git config agentvc.agent-check`.
    pub check: Option<String>,
    /// A shell command to run instead of Claude Code.
    pub command: Option<String>,
    /// `claude`, `codex`, `cursor` or `command`; defaults to the workspace's.
    pub runner: Option<String>,
    /// Claude Code permission level; defaults to the workspace's.
    pub permissions: Option<String>,
    /// Land by itself when it finishes; defaults to the workspace's.
    pub auto_land: Option<bool>,
    /// Its place in a swarm ([`crate::swarm_run`]).
    pub swarm: Option<crate::swarm_run::Link>,
    /// The `agentvc` program, for the worker and the MCP server.
    pub exe: PathBuf,
}

fn check_choice(what: &str, v: &str, allowed: &[&str]) -> Result<()> {
    if allowed.contains(&v) {
        Ok(())
    } else {
        Err(agent_err_with(
            "bad_setting",
            format!("{what} must be one of {}, not {v}", allowed.join(", ")),
            json!({ "setting": what, "allowed": allowed }),
        ))
    }
}

impl AgentSettings {
    /// Refuse values no agent could run with.
    pub fn validate(&self) -> Result<()> {
        if let Some(r) = &self.runner {
            check_choice("runner", r, RUNNERS)?;
        }
        if let Some(p) = &self.permissions {
            check_choice("permissions", p, PERMISSIONS)?;
        }
        if let Some(e) = &self.effort {
            check_choice("effort", e, EFFORTS)?;
        }
        if let Some(c) = &self.conflicts {
            check_choice("conflicts", c, CONFLICTS)?;
        }
        if let Some(d) = &self.pr_descriptions {
            check_choice("pr_descriptions", d, PR_DESCRIPTIONS)?;
        }
        if let Some(f) = &self.fix_checks {
            check_choice("fix_checks", f, FIX_CHECKS)?;
        }
        if let Some(r) = &self.review {
            check_choice("review", r, REVIEWS)?;
        }
        if let Some(r) = &self.reviewer {
            check_choice("reviewer", r, RUNNERS)?;
        }
        if let Some(m) = &self.seed {
            check_choice("seed", m, crate::workspace::SEED_MODES)?;
        }
        for p in self.seed_paths.iter().flatten() {
            let p = p.trim();
            if p.starts_with('/') || p.split(['/', '\\']).any(|c| c == "..") {
                return Err(agent_err_with(
                    "bad_setting",
                    format!("seed path {p} must stay inside the workspace"),
                    json!({ "setting": "seed_paths" }),
                ));
            }
        }
        for p in self.env_files.iter().flatten() {
            let p = p.trim();
            if p.starts_with('/') || p.split(['/', '\\']).any(|c| c == "..") {
                return Err(agent_err_with(
                    "bad_setting",
                    format!("env file {p} must stay inside the workspace"),
                    json!({ "setting": "env_files" }),
                ));
            }
        }
        if self.max == Some(0) {
            return Err(agent_err("bad_setting", "max must be at least 1"));
        }
        Ok(())
    }

    /// Fields set here win over `under`'s.
    pub fn over(&self, under: &AgentSettings) -> AgentSettings {
        AgentSettings {
            runner: self.runner.clone().or_else(|| under.runner.clone()),
            command: self.command.clone().or_else(|| under.command.clone()),
            model: self.model.clone().or_else(|| under.model.clone()),
            effort: self.effort.clone().or_else(|| under.effort.clone()),
            check: self.check.clone().or_else(|| under.check.clone()),
            permissions: self
                .permissions
                .clone()
                .or_else(|| under.permissions.clone()),
            sandbox: self.sandbox.or(under.sandbox),
            max: self.max.or(under.max),
            auto_land: self.auto_land.or(under.auto_land),
            conflicts: self.conflicts.clone().or_else(|| under.conflicts.clone()),
            pr_descriptions: self
                .pr_descriptions
                .clone()
                .or_else(|| under.pr_descriptions.clone()),
            fix_checks: self.fix_checks.clone().or_else(|| under.fix_checks.clone()),
            seed: self.seed.clone().or_else(|| under.seed.clone()),
            seed_paths: self.seed_paths.clone().or_else(|| under.seed_paths.clone()),
            build_lock: self.build_lock.or(under.build_lock),
            build_commands: self
                .build_commands
                .clone()
                .or_else(|| under.build_commands.clone()),
            env_files: self.env_files.clone().or_else(|| under.env_files.clone()),
            setup: self.setup.clone().or_else(|| under.setup.clone()),
            review: self.review.clone().or_else(|| under.review.clone()),
            reviewer: self.reviewer.clone().or_else(|| under.reviewer.clone()),
            review_model: self
                .review_model
                .clone()
                .or_else(|| under.review_model.clone()),
        }
    }
}

/// The repo-wide defaults from `git config agentvc.agent-*`.
pub(crate) fn repo_defaults(w: &Window) -> AgentSettings {
    AgentSettings {
        runner: config(w, "agentvc.agent-runner"),
        command: config(w, "agentvc.agent-command"),
        model: config(w, "agentvc.agent-model"),
        effort: config(w, "agentvc.agent-effort"),
        check: config(w, "agentvc.agent-check"),
        permissions: config(w, "agentvc.agent-permissions"),
        sandbox: config(w, "agentvc.agent-sandbox").map(|v| v == "true"),
        max: None,
        auto_land: config(w, "agentvc.agent-auto-land").map(|v| v == "true"),
        conflicts: config(w, "agentvc.agent-conflicts"),
        pr_descriptions: config(w, "agentvc.agent-pr-descriptions"),
        fix_checks: config(w, "agentvc.agent-fix-checks"),
        seed: config(w, "agentvc.agent-seed"),
        // `agentvc.seed` is read where the folders are picked.
        seed_paths: None,
        build_lock: config(w, "agentvc.agent-build-lock").map(|v| v == "true"),
        build_commands: config_all(w, "agentvc.agent-build-command"),
        env_files: config_all(w, "agentvc.env-file"),
        setup: config(w, "agentvc.agent-setup"),
        review: config(w, "agentvc.agent-review"),
        reviewer: config(w, "agentvc.agent-reviewer"),
        review_model: config(w, "agentvc.agent-review-model"),
    }
}

/// One workspace's agent settings, what applies when they are not set, and
/// the machine's cap.
#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceAgentSettings {
    pub workspace: String,
    pub workspace_name: String,
    /// What the workspace sets.
    pub settings: AgentSettings,
    /// Repo defaults (`git config agentvc.agent-*`) under them.
    pub defaults: AgentSettings,
    /// Agents working at once on this machine, across all workspaces.
    pub machine_limit: usize,
    /// The model each runner's own tool picks when no model is set (Claude
    /// Code's `/model`, Codex's `config.toml`), keyed by runner.
    pub tool_models: std::collections::BTreeMap<String, crate::tool_model::ToolModel>,
    /// The effort each runner's own tool uses when none is set (Claude
    /// Code's `effortLevel`, Codex's `model_reasoning_effort`).
    pub tool_efforts: std::collections::BTreeMap<String, crate::tool_model::ToolEffort>,
}

/// The agent settings of `workspace` (id, name or directory; default: the
/// one containing `cwd`).
pub fn settings(cwd: &Path, workspace: Option<&str>) -> Result<WorkspaceAgentSettings> {
    let here = Window::open(cwd)?;
    let target = workspace
        .map(str::to_string)
        .unwrap_or_else(|| here.path().to_string_lossy().into_owned());
    let ws = workspace::find_local(&here, &target)?;
    let w = Window::open(&ws.path)?;
    Ok(WorkspaceAgentSettings {
        workspace: ws.record.id.clone(),
        workspace_name: ws.record.name.clone(),
        settings: w.state.agents.clone(),
        defaults: repo_defaults(&w),
        machine_limit: limit(&w),
        tool_models: crate::tool_model::tool_models(&ws.path),
        tool_efforts: crate::tool_model::tool_efforts(&ws.path),
    })
}

/// Replace the agent settings of `workspace`. Empty strings clear a field.
pub fn set_settings(
    cwd: &Path,
    workspace: Option<&str>,
    new: AgentSettings,
) -> Result<WorkspaceAgentSettings> {
    let blank = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    // An empty list clears the setting back to the defaults.
    let blank_list = |v: Option<Vec<String>>| {
        v.map(|l| {
            l.iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|l| !l.is_empty())
    };
    let new = AgentSettings {
        runner: blank(new.runner),
        command: blank(new.command),
        model: blank(new.model),
        effort: blank(new.effort),
        check: blank(new.check),
        permissions: blank(new.permissions),
        sandbox: new.sandbox,
        max: new.max,
        auto_land: new.auto_land,
        conflicts: blank(new.conflicts),
        pr_descriptions: blank(new.pr_descriptions),
        fix_checks: blank(new.fix_checks),
        seed: blank(new.seed),
        seed_paths: blank_list(new.seed_paths),
        build_lock: new.build_lock,
        build_commands: blank_list(new.build_commands),
        env_files: blank_list(new.env_files),
        setup: blank(new.setup),
        review: blank(new.review),
        reviewer: blank(new.reviewer),
        review_model: blank(new.review_model),
    };
    new.validate()?;
    if new.runner.as_deref() == Some("command") && new.command.is_none() {
        return Err(agent_err(
            "command_required",
            "the command runner needs a command",
        ));
    }
    let here = Window::open(cwd)?;
    let target = workspace
        .map(str::to_string)
        .unwrap_or_else(|| here.path().to_string_lossy().into_owned());
    let ws = workspace::find_local(&here, &target)?;
    {
        let mut w = Window::open(&ws.path)?;
        let _lock = workspace::lock(&w.git_dir)?;
        // Re-read under the lock so a stack edit in between is kept.
        w = Window::open(&ws.path)?;
        w.state.agents = new;
        w.save()?;
    }
    settings(cwd, Some(&ws.record.id))
}

/// What agents started in one workspace may do.
#[derive(Clone, Debug, Serialize)]
pub struct WorkspacePermissions {
    pub workspace: String,
    pub workspace_name: String,
    pub path: PathBuf,
    pub runner: String,
    /// The permission level (`auto`, `edits`, `ask` or `bypass`) and where it
    /// comes from: `workspace`, `repo` (git config) or `default`.
    pub permissions: String,
    pub permissions_from: String,
    /// Claude Code's `--permission-mode` for it.
    pub claude_mode: String,
    pub sandbox: bool,
    /// The person's Claude Code setup agents inherit (Claude Code runner).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<crate::agent_setup::ClaudeSetup>,
}

/// One open agent's permissions.
#[derive(Clone, Debug, Serialize)]
pub struct AgentPermissions {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub workspace_name: String,
    pub state: AgentState,
    pub runner: String,
    pub permissions: Option<String>,
    /// What Claude Code reported when it started.
    pub claude_mode: Option<String>,
    pub sandbox: bool,
    pub worktree: PathBuf,
}

/// `agentvc agent permissions`: what agents may do, per workspace and per
/// open agent, and the guard rails agentvc adds.
#[derive(Clone, Debug, Serialize)]
pub struct PermissionsReport {
    pub guard_rails: Vec<String>,
    pub workspaces: Vec<WorkspacePermissions>,
    pub agents: Vec<AgentPermissions>,
}

/// What agents of every workspace of the space containing `cwd` may do.
pub fn permissions(cwd: &Path) -> Result<PermissionsReport> {
    let here = Window::open(cwd)?;
    let mut workspaces = Vec::new();
    for l in workspace::space_locals(&here)? {
        let Ok(w) = Window::open(&l.path) else {
            continue;
        };
        let own = &w.state.agents;
        let repo = repo_defaults(&w);
        let eff = own.over(&repo);
        let runner = eff.runner.clone().unwrap_or_else(|| "claude".into());
        let (level, from) = match (&own.permissions, &repo.permissions) {
            (Some(p), _) => (p.clone(), "workspace"),
            (None, Some(p)) => (p.clone(), "repo"),
            (None, None) => (DEFAULT_PERMISSIONS.to_string(), "default"),
        };
        workspaces.push(WorkspacePermissions {
            workspace: l.record.id.clone(),
            workspace_name: l.record.name.clone(),
            path: l.path.clone(),
            claude_mode: claude_permission_mode(Some(&level)).into(),
            permissions: level,
            permissions_from: from.into(),
            sandbox: eff.sandbox.unwrap_or(false),
            setup: (runner == "claude").then(|| crate::agent_setup::read(&l.path)),
            runner,
        });
    }
    let agents = list(cwd, false)?
        .agents
        .into_iter()
        .map(|a| AgentPermissions {
            id: a.id,
            title: a.title,
            workspace: a.workspace,
            workspace_name: a.workspace_name,
            state: a.state,
            runner: a.runner,
            permissions: a.permissions,
            claude_mode: a.claude_mode,
            sandbox: a.sandbox,
            worktree: a.worktree,
        })
        .collect();
    Ok(PermissionsReport {
        guard_rails: crate::agent_setup::GUARD_RAILS
            .iter()
            .map(|s| s.to_string())
            .collect(),
        workspaces,
        agents,
    })
}

/// The settings of the workspace `id` of the repo containing `w`, if it is
/// on this machine.
fn workspace_settings(w: &Window, id: &str) -> AgentSettings {
    workspace::find_local(w, id)
        .ok()
        .and_then(|ws| Window::open(&ws.path).ok())
        .map(|ws| ws.state.agents)
        .unwrap_or_default()
}

/// Refuse a runner whose program is not installed, before anything is made.
fn installed(runner: &str) -> Result<()> {
    let Some((key, _)) = crate::tool_path::tool_names(runner) else {
        return Ok(());
    };
    if crate::tool_path::resolve_tool(runner).is_some() {
        return Ok(());
    }
    let program = crate::tool_path::program_name(runner, &|k| std::env::var(k).ok());
    Err(agent_err_with(
        "runner_not_installed",
        format!(
            "the {runner} runner needs `{program}`, which was not found on PATH or in the usual install folders; install it, or set {key} to its path"
        ),
        json!({ "runner": runner, "program": program, "env": key }),
    ))
}

/// Start an agent: make its worktree and branch, record it and launch its
/// worker in the background. Returns at once; the agent is `queued` until
/// its machine has a free slot.
pub fn start(cwd: &Path, req: &StartRequest) -> Result<Agent> {
    if req.mode == Mode::Resolve {
        return Err(agent_err(
            "bad_mode",
            "resolve agents start from a conflicting restack (`agentvc stack restack --resolve`)",
        ));
    }
    start_inner(cwd, req, None, None)
}

fn start_inner(
    cwd: &Path,
    req: &StartRequest,
    conflict: Option<&crate::stack::HandOff>,
    fix: Option<&CheckFix>,
) -> Result<Agent> {
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(agent_err("prompt_required", "tell the agent what to do"));
    }
    let here = Window::open(cwd)?;
    let target = match &req.workspace {
        Some(t) => t.clone(),
        None => here.path().to_string_lossy().into_owned(),
    };
    let ws = workspace::find_local(&here, &target)?;
    let w = Window::open(&ws.path)?;
    let asked = AgentSettings {
        runner: req
            .runner
            .clone()
            .or_else(|| req.command.as_ref().map(|_| "command".to_string())),
        command: req.command.clone(),
        model: req.model.clone(),
        effort: req.effort.clone(),
        check: req.check.clone(),
        permissions: req.permissions.clone(),
        sandbox: None,
        max: None,
        auto_land: req.auto_land,
        ..AgentSettings::default()
    };
    asked.validate()?;
    let eff = asked.over(&w.state.agents).over(&repo_defaults(&w));
    let runner = eff.runner.clone().unwrap_or_else(|| "claude".into());
    if runner == "command" && eff.command.is_none() {
        return Err(agent_err(
            "command_required",
            "the command runner needs a command (--command, or the workspace's settings)",
        ));
    }
    // A resolve agent is started by a restack, which reports its failure.
    if conflict.is_none() {
        installed(&runner)?;
    }
    let trunk = w.state.trunk.clone();
    let from = match conflict {
        Some(h) => h.branch.clone(),
        None => req
            .from
            .clone()
            .or_else(|| w.current_branch())
            .unwrap_or_else(|| trunk.clone()),
    };
    let is_trunk = from == trunk && conflict.is_none();
    let mode = match req.mode {
        Mode::Auto if is_trunk || !w.tracks(&from) => Mode::New,
        Mode::Auto => guess_mode(&req.prompt),
        m => m,
    };
    let tip = if is_trunk {
        w.base()
    } else {
        w.branch_tip(&from)
    }
    .ok_or_else(|| {
        agent_err_with(
            "no_branch",
            format!("no branch {from} in workspace {}", ws.record.name),
            json!({ "branch": from, "workspace": ws.record.id }),
        )
    })?;
    let commit = match (&req.at, conflict) {
        (_, Some(h)) => h.partial.clone(),
        (Some(at), None) => {
            let c = w
                .repo
                .rev(at)
                .ok_or_else(|| agent_err("bad_ref", format!("no commit {at}")))?;
            if !w.repo.is_ancestor(&c, &tip) {
                return Err(agent_err(
                    "bad_ref",
                    format!("{at} is not a version of {from}"),
                ));
            }
            c
        }
        (None, None) => tip,
    };
    if mode == Mode::Revise && is_trunk {
        return Err(agent_err(
            "bad_mode",
            format!("{trunk} cannot be revised; start a new branch on it instead"),
        ));
    }
    if mode == Mode::Revise && !w.tracks(&from) {
        return Err(agent_err_with(
            "not_in_stack",
            format!(
                "branch {from} is not in workspace {}'s stack",
                ws.record.name
            ),
            json!({ "branch": from }),
        ));
    }

    let root = agents_root(&w.common_dir);
    let (id, dir) = new_agent_dir(&root, &space_roots(&here))?;
    let title = title_of(prompt);
    let branch = match mode {
        Mode::Revise | Mode::Resolve | Mode::Auto => format!("agentvc/{id}"),
        Mode::New => {
            let base = match branch_name(prompt) {
                s if s.is_empty() => id.clone(),
                s => s,
            };
            let mut name = base.clone();
            let mut k = 2;
            while w.branch_tip(&name).is_some() {
                name = format!("{base}-{k}");
                k += 1;
            }
            name
        }
    };
    let wt = worktrees_home(&w)?.join(&id);
    if wt.exists() {
        // Left over from an agent of an older record store; never reuse it.
        return Err(agent_err(
            "worktree_exists",
            format!(
                "{} already exists; remove it or set agentvc.agent-worktrees",
                wt.display()
            ),
        ));
    }
    let wt_s = wt.to_string_lossy().into_owned();
    // Only the branch now; its worker checks out the worktree, which takes
    // seconds in a big repo, so the start returns at once (#conversation).
    // A resolve agent's worktree is made here: it needs the clash's tree.
    let made = match conflict {
        Some(_) => add_worktree(&w, &wt_s, &["-b", &branch], &commit),
        None => w
            .repo
            .git(&["branch", "--no-track", &branch, &commit], None)
            .map(|_| ()),
    };
    if let Err(e) = made {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    if conflict.is_some() {
        mark_worktree(&wt, &id);
    }
    if let Some(h) = conflict {
        // The merge with its conflict markers, uncommitted: the agent's
        // commit then holds the whole resolved change.
        if let Err(e) = git_in(&wt).git(&["read-tree", "--reset", "-u", &h.tree], None) {
            let _ = w.repo.git(&["worktree", "remove", "--force", &wt_s], None);
            let _ = w.repo.git(&["branch", "-D", &branch], None);
            let _ = fs::remove_dir_all(&dir);
            return Err(e);
        }
    }
    // A swarm has verifiers for this, and you review a resolution.
    let reviewer =
        (eff.review.as_deref() == Some("agent") && req.swarm.is_none() && conflict.is_none())
            .then(|| crate::reviewer::Reviewer::of(&eff));
    let created = now();
    let a = Agent {
        id: id.clone(),
        title,
        prompt: prompt.to_string(),
        workspace: ws.record.id.clone(),
        workspace_name: ws.record.name.clone(),
        start: StartPoint {
            branch: from,
            commit,
            trunk: is_trunk,
        },
        mode,
        branch,
        stack: Vec::new(),
        // Not there yet: its parent stands in for the canonical path.
        worktree: match (wt.parent(), wt.file_name()) {
            (Some(p), Some(n)) if fs::create_dir_all(p).is_ok() => canon(p).join(n),
            _ => canon(&wt),
        },
        command: if runner == "command" {
            eff.command.clone()
        } else {
            None
        },
        runner,
        permissions: Some(
            eff.permissions
                .clone()
                .unwrap_or_else(|| DEFAULT_PERMISSIONS.into()),
        ),
        sandbox: eff.sandbox.unwrap_or(false),
        setup_from: Some(canon(&ws.path)),
        claude_mode: None,
        model: eff.model.clone(),
        effort: eff.effort.clone(),
        check: eff.check.clone(),
        seed: eff.seed.clone(),
        seed_paths: eff.seed_paths.clone().unwrap_or_default(),
        build_lock: eff.build_lock.unwrap_or(false).then(|| {
            eff.build_commands
                .clone()
                .unwrap_or_else(default_build_commands)
        }),
        env_files: eff.env_files.clone().unwrap_or_default(),
        setup: eff.setup.clone(),
        reviewer,
        review_rounds: 0,
        port: None,
        machine: workspace::machine(),
        state: AgentState::Queued,
        worker_pid: None,
        child_pid: None,
        session_id: None,
        created_at: created,
        updated_at: created,
        started_at: None,
        finished_at: None,
        turn_started_at: None,
        seconds: 0,
        cost_usd: 0.0,
        turns: 0,
        last_step: None,
        question: None,
        pending_reply: None,
        stop_requested: false,
        steer: false,
        tests: None,
        result: None,
        error: None,
        landed: None,
        auto_land: eff.auto_land.unwrap_or(DEFAULT_AUTO_LAND),
        land_error: None,
        messages: vec![Message {
            from: "you".into(),
            text: prompt.to_string(),
            at: created,
            answer: false,
        }],
        conflict: conflict.cloned(),
        markers_left: Vec::new(),
        stack_edits: Vec::new(),
        fix: fix.cloned(),
        swarm: req.swarm.clone(),
        stale: false,
        stalled: false,
        urgency: None,
        waiting_since: None,
        live_text: None,
    };
    write_agent(&dir, &a)?;
    add_step(&dir, "you", prompt);
    launch(&req.exe, &dir)
}

// ---- resolving conflicts -----------------------------------------------------

/// Whether conflicts in `w` go to an agent: its `conflicts` setting, then
/// `git config agentvc.agent-conflicts`, is not `manual`.
pub fn resolves_conflicts(w: &Window) -> bool {
    let setting = w
        .state
        .agents
        .conflicts
        .clone()
        .or_else(|| config(w, "agentvc.agent-conflicts"));
    setting.as_deref() != Some("manual")
}

/// The `agentvc` program agents run with when the caller has none at hand:
/// `$AGENTVC_BIN`, this program if it is `agentvc`, one next to it, else
/// `agentvc` on `PATH`.
pub fn agentvc_program() -> PathBuf {
    if let Some(p) = std::env::var_os("AGENTVC_BIN").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let name = if cfg!(windows) {
        "agentvc.exe"
    } else {
        "agentvc"
    };
    if let Ok(e) = std::env::current_exe() {
        if e.file_name().is_some_and(|n| n == name) {
            return e;
        }
        let p = e.with_file_name(name);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(name)
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

/// What a resolve agent is asked to do.
fn resolve_prompt(h: &crate::stack::HandOff, binary_lfs: &[String]) -> String {
    let parent = h.parent.trim_start_matches("origin/");
    let files: String = h.paths.iter().map(|p| format!("- {p}\n")).collect();
    let lfs = if binary_lfs.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n{}, so the markers are around their two LFS pointers, not content: \
keep one side with `git checkout {onto} -- <path>` (what `{parent}` has) or `git checkout {c} -- <path>` \
(this branch's), or write the file you want in its place.",
            binary_lfs
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ")
                + if binary_lfs.len() == 1 {
                    " is a binary Git LFS file"
                } else {
                    " are binary Git LFS files"
                },
            onto = short(&h.onto),
            c = short(&h.commit),
        )
    };
    let rest = match h.rest {
        0 => String::new(),
        1 => " The branch has one more commit after it; agentvc replays it on your resolution."
            .into(),
        n => format!(
            " The branch has {n} more commits after it; agentvc replays them on your resolution."
        ),
    };
    format!(
        "Resolve the clash restacking {branch} onto {parent}\n\n\
agentvc is restacking branch `{branch}` onto the new tip of `{parent}` ({onto}). Its commit {c} \"{subject}\" \
changes the same lines as `{parent}` in:\n{files}\n\
Those files hold the merge with diff3 conflict markers: `<<<<<<< {onto}` starts what `{parent}` has now, \
`|||||||` what both started from, and `>>>>>>> {branch} {c}` ends this branch's change. Everything else \
already merged.{rest}\n\n\
Edit each file so it keeps what both sides meant, remove every marker, and leave the rest of the change as it is. \
To see the two sides: `git diff {c}^ {c} -- <path>` (this branch's change) and `git diff {c}^ HEAD -- <path>` \
(what {parent} changed).{lfs} Build and test what you touched if you can. Do not commit, rebase or switch branches: \
agentvc puts your resolution on the stack once the person accepts it. Finish with one line per file on how you \
resolved it.",
        branch = h.branch,
        onto = short(&h.onto),
        c = short(&h.commit),
        subject = h.subject,
    )
}

/// Start an agent that resolves a conflicting restack of workspace
/// `workspace` (see [`crate::stack::HandOff`]), with the workspace's agent
/// settings. Returns the agent already working on the same conflict, if
/// there is one.
pub fn start_resolve(
    cwd: &Path,
    workspace: &str,
    h: &crate::stack::HandOff,
    exe: &Path,
) -> Result<Agent> {
    let w = Window::open(cwd)?;
    let root = agents_root(&w.common_dir);
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let Ok(a) = read_agent(&e.path()) else {
                continue;
            };
            let same = a.mode == Mode::Resolve
                && a.workspace == workspace
                && !a.state.is_closed()
                && a.conflict.as_ref().is_some_and(|c| {
                    c.branch == h.branch && c.old == h.old && c.commit == h.commit
                });
            if same {
                return Ok(a);
            }
        }
    }
    // Binary LFS files keep git's clash of their pointers (#79).
    let binary_lfs: Vec<String> = h
        .paths
        .iter()
        .filter(|p| {
            w.repo
                .git_raw(&["cat-file", "blob", &format!("{}:{p}", h.tree)])
                .is_ok_and(|t| {
                    t.starts_with(crate::lfs::POINTER_VERSION) && t.contains("\n<<<<<<< ")
                })
        })
        .cloned()
        .collect();
    let req = StartRequest {
        workspace: Some(workspace.to_string()),
        from: Some(h.branch.clone()),
        at: None,
        prompt: resolve_prompt(h, &binary_lfs),
        mode: Mode::Resolve,
        model: None,
        effort: None,
        check: None,
        command: None,
        runner: None,
        permissions: None,
        // Reviewed before it lands.
        auto_land: Some(false),
        swarm: None,
        exe: exe.to_path_buf(),
    };
    start_inner(cwd, &req, Some(h), None)
}

// ---- fixing failing checks ---------------------------------------------------

/// A PR head whose checks failed, handed to an agent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckFix {
    /// The stack branch of the PR.
    pub branch: String,
    pub pr: u64,
    /// The PR head (the branch tip) the checks failed on.
    pub head: String,
    /// The failing checks.
    #[serde(default)]
    pub failing: Vec<String>,
    /// Started by a person (Fix with an agent), not by the PR poller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asked: bool,
    /// The commit pushed to the PR once the fix landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed: Option<String>,
    /// Why pushing the landed fix failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_error: Option<String>,
    /// The agent changed no files: it closed with nothing to land or push,
    /// and the failing checks are the person's again (#276).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

/// One failing check as GitHub reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailedCheck {
    pub name: String,
    pub url: Option<String>,
    /// The check's own title and summary, trimmed.
    pub summary: Option<String>,
    /// The last lines of its log (GitHub Actions jobs).
    pub log: Vec<String>,
}

/// What failed on a PR head, for the fix agent's prompt.
#[derive(Clone, Debug, Default)]
pub struct Failure {
    pub checks: Vec<FailedCheck>,
    /// Failing checks that fail on the trunk's tip as well.
    pub on_trunk: Vec<String>,
}

/// Log lines of one check handed to the agent.
const FIX_LOG_LINES: usize = 80;
/// Checks whose logs are fetched.
const FIX_LOGS: usize = 3;

/// Whether failing PR checks in `w` go to an agent: its `fix_checks`
/// setting, then `git config agentvc.agent-fix-checks`, is not `manual`.
pub fn fixes_checks(w: &Window) -> bool {
    let setting = w
        .state
        .agents
        .fix_checks
        .clone()
        .or_else(|| config(w, "agentvc.agent-fix-checks"));
    setting.as_deref() != Some("manual")
}

fn fix_tries(w: &Window) -> usize {
    config(w, "agentvc.agent-fix-checks-tries")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_FIX_TRIES)
}

/// Every agent record of the space, archived ones included.
fn all_agents(w: &Window) -> Vec<Agent> {
    let mut out = Vec::new();
    for root in space_roots(w) {
        for d in [root.clone(), root.join(ARCHIVE)] {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                if let Ok(a) = read_agent(&e.path()) {
                    out.push(a);
                }
            }
        }
    }
    out
}

/// What to do about a PR head whose checks failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FixPlan {
    /// Start an agent.
    Start,
    /// An agent already took this head.
    Started(String),
    /// Leave it to the person, and say why.
    Skip(String),
    /// Not now; look again at the next refresh.
    Wait,
}

/// The guards in front of a fix agent: one per PR head, a few per PR, none
/// while the branch has local commits the PR does not, and none while
/// another agent revises the branch.
pub(crate) fn fix_plan(
    agents: &[Agent],
    workspace: &str,
    branch: &str,
    pr: u64,
    head: &str,
    tip: Option<&str>,
    tries: usize,
) -> FixPlan {
    let fixes: Vec<&Agent> = agents
        .iter()
        .filter(|a| {
            a.workspace == workspace
                && a.fix
                    .as_ref()
                    .is_some_and(|f| f.branch == branch && f.pr == pr && !f.asked)
        })
        .collect();
    if let Some(a) = fixes
        .iter()
        .find(|a| a.fix.as_ref().is_some_and(|f| f.head == head))
    {
        return FixPlan::Started(a.id.clone());
    }
    // The same PR tracked by another checkout of the space (`stack get`
    // there, or a branch given and fetched back): one agent per failing
    // head is enough, whichever workspace's poll saw it first.
    if let Some(a) = agents.iter().find(|a| {
        a.workspace != workspace
            && a.fix
                .as_ref()
                .is_some_and(|f| f.pr == pr && f.head == head && !f.asked)
    }) {
        return FixPlan::Started(a.id.clone());
    }
    if tip != Some(head) {
        return FixPlan::Skip(format!(
            "{branch} has commits that are not on PR #{pr}; push them first"
        ));
    }
    let busy = agents.iter().any(|a| {
        a.workspace == workspace
            && a.mode != Mode::New
            && a.start.branch == branch
            && (a.state.is_active() || a.state == AgentState::Landing)
    });
    if busy {
        return FixPlan::Wait;
    }
    if fixes.len() >= tries {
        return FixPlan::Skip(format!(
            "{} agent{} already tried to fix PR #{pr}; over to you",
            fixes.len(),
            if fixes.len() == 1 { "" } else { "s" }
        ));
    }
    FixPlan::Start
}

/// Drop the timestamp GitHub Actions puts in front of each log line.
fn log_line(l: &str) -> String {
    let l = l.trim_end_matches('\r');
    let l = match l.split_once(' ') {
        Some((ts, rest)) if ts.len() >= 20 && ts.ends_with('Z') && ts.as_bytes()[4] == b'-' => rest,
        _ => l,
    };
    let mut s: String = l.chars().take(300).collect();
    if s.len() < l.len() {
        s.push('…');
    }
    s
}

fn failing_runs(v: &Value) -> Vec<&Value> {
    v["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["status"].as_str() == Some("completed")
                && !matches!(
                    r["conclusion"].as_str().unwrap_or(""),
                    "success" | "neutral" | "skipped"
                )
        })
        .collect()
}

/// What failed on `head` of `repo`: each failing check with its summary
/// and the end of its log, and which of them fail on `trunk` too.
pub(crate) fn fetch_failure(
    api: &crate::github::Api,
    repo: &str,
    head: &str,
    trunk: Option<&str>,
) -> Result<Failure> {
    let runs = api.call(
        "GET",
        &format!("/repos/{repo}/commits/{head}/check-runs?per_page=100"),
        None,
    )?;
    let mut checks = Vec::new();
    for r in failing_runs(&runs) {
        let name = r["name"].as_str().unwrap_or("check").to_string();
        let mut summary = String::new();
        for k in ["title", "summary", "text"] {
            if let Some(t) = r["output"][k].as_str().filter(|t| !t.trim().is_empty()) {
                if !summary.is_empty() {
                    summary.push('\n');
                }
                summary.push_str(t.trim());
            }
        }
        if summary.len() > 2000 {
            let cut = (0..=2000)
                .rev()
                .find(|&i| summary.is_char_boundary(i))
                .unwrap_or(0);
            summary.truncate(cut);
            summary.push('…');
        }
        let mut log = Vec::new();
        if r["app"]["slug"].as_str() == Some("github-actions") && checks.len() < FIX_LOGS {
            if let Some(id) = r["id"].as_u64() {
                if let Ok(t) = api.text(&format!("/repos/{repo}/actions/jobs/{id}/logs")) {
                    let lines: Vec<&str> = t.lines().collect();
                    let from = lines.len().saturating_sub(FIX_LOG_LINES);
                    log = lines[from..].iter().map(|l| log_line(l)).collect();
                }
            }
        }
        checks.push(FailedCheck {
            name,
            url: r["html_url"]
                .as_str()
                .or(r["details_url"].as_str())
                .map(str::to_string),
            summary: (!summary.is_empty()).then_some(summary),
            log,
        });
    }
    if let Ok(st) = api.call("GET", &format!("/repos/{repo}/commits/{head}/status"), None) {
        for s in st["statuses"].as_array().into_iter().flatten() {
            if matches!(s["state"].as_str(), Some("failure" | "error")) {
                checks.push(FailedCheck {
                    name: s["context"].as_str().unwrap_or("status").to_string(),
                    url: s["target_url"].as_str().map(str::to_string),
                    summary: s["description"].as_str().map(str::to_string),
                    log: Vec::new(),
                });
            }
        }
    }
    let mut on_trunk = Vec::new();
    if let Some(t) = trunk {
        if let Ok(v) = api.call(
            "GET",
            &format!("/repos/{repo}/commits/{t}/check-runs?per_page=100"),
            None,
        ) {
            let bad: Vec<&str> = failing_runs(&v)
                .iter()
                .filter_map(|r| r["name"].as_str())
                .collect();
            on_trunk = checks
                .iter()
                .filter(|c| bad.contains(&c.name.as_str()))
                .map(|c| c.name.clone())
                .collect();
        }
    }
    Ok(Failure { checks, on_trunk })
}

/// What a fix agent is asked to do.
fn fix_prompt(f: &CheckFix, failure: Option<&Failure>, trunk: &str) -> String {
    fix_text(f, failure, trunk, false)
}

/// The failing checks as told to an agent: a headless fix agent, or the
/// agent open in the person's editor on the branch (`editor`), which
/// commits and pushes its fix itself.
pub(crate) fn fix_text(
    f: &CheckFix,
    failure: Option<&Failure>,
    trunk: &str,
    editor: bool,
) -> String {
    let names = if f.failing.is_empty() {
        "some checks".to_string()
    } else {
        f.failing.join(", ")
    };
    let mut details = String::new();
    for c in failure.map(|x| x.checks.as_slice()).unwrap_or_default() {
        details.push_str(&format!("\n{} failed", c.name));
        if let Some(u) = &c.url {
            details.push_str(&format!(" ({u})"));
        }
        details.push_str(":\n");
        if let Some(s) = &c.summary {
            details.push_str(&format!("\n{s}\n"));
        }
        if !c.log.is_empty() {
            details.push_str(&format!(
                "\nThe end of its log:\n\n```\n{}\n```\n",
                c.log.join("\n")
            ));
        }
    }
    if details.is_empty() {
        details = "\nagentvc could not fetch their output; run them here to see why.\n".into();
    }
    if editor {
        return format!(
            "agentvc: the checks of PR #{pr} ({branch}) fail\n\n\
The checks of pull request #{pr} fail on its head {head}: {names}. You work on `{branch}` here, so they come to you \
rather than to a new agent.\n{details}\n\
Find out why they fail: run the failing check here the way CI runs it if you can, fix the cause, and run it again \
until it passes. Keep the fix to what the checks need, and never skip, delete, disable or loosen a test to make it \
pass. If the failure has nothing to do with this branch (a flaky test, CI infrastructure, a missing secret or \
service, or it fails on {trunk} as well), change nothing and say why. If you are in the middle of other work for \
your user, finish or pause it first and tell them about the failure. Once the checks pass, commit the fix to \
`{branch}` and push it to PR #{pr} with agentvc (the `stack_modify` and `stack_submit` tools, or `agentvc stack \
modify -a -m ...` and `agentvc stack submit --branch {branch}`), as you push other work here.",
            pr = f.pr,
            branch = f.branch,
            head = short(&f.head),
        );
    }
    format!(
        "Fix the failing checks of PR #{pr} ({branch})\n\n\
The checks of pull request #{pr} fail on its head {head}: {names}. This worktree has branch `{branch}` at that commit.\n{details}\n\
Find out why they fail: run the failing check here the way CI runs it if you can, fix the cause, and run it again \
until it passes. Keep the fix to what the checks need; do not change unrelated code, and never skip, delete, disable \
or loosen a test to make it pass. If the failure has nothing to do with this branch (a flaky test, CI infrastructure, \
a missing secret or service, or it fails on {trunk} as well), change nothing and say why in a short paragraph. \
Do not commit, push or open pull requests: agentvc commits what you leave, puts it on `{branch}` and pushes it to \
PR #{pr} once your checks pass. Finish with what failed and what you changed.",
        pr = f.pr,
        branch = f.branch,
        head = short(&f.head),
    )
}

/// Start an agent that fixes the failing checks `fix` names, in workspace
/// `workspace`, as a new version of the branch that lands and is pushed by
/// itself.
pub fn start_fix_checks(
    cwd: &Path,
    workspace: &str,
    fix: &CheckFix,
    failure: Option<&Failure>,
    exe: &Path,
) -> Result<Agent> {
    let w = Window::open(cwd)?;
    let trunk = w.state.trunk.trim_start_matches("origin/").to_string();
    let req = StartRequest {
        workspace: Some(workspace.to_string()),
        from: Some(fix.branch.clone()),
        at: None,
        prompt: fix_prompt(fix, failure, &trunk),
        mode: Mode::Revise,
        model: None,
        effort: None,
        check: None,
        command: None,
        runner: None,
        permissions: None,
        // The point is not to wait for a person.
        auto_land: Some(true),
        swarm: None,
        exe: exe.to_path_buf(),
    };
    start_inner(cwd, &req, None, Some(fix))
}

/// Hand the failing checks of `w`'s submitted branches to agents, as its
/// `fix_checks` setting says, and note on each PR's status what was done
/// (see [`crate::stack::AutoFix`]). `failure` fetches what failed on a
/// head. Call with the workspace's stack lock held; saves `w`. Returns the
/// agents started.
pub fn auto_fix_checks(
    w: &mut Window,
    workspace: &str,
    exe: &Path,
    failure: &dyn Fn(&Window, &str) -> Option<Failure>,
) -> Result<Vec<String>> {
    let at = now();
    // (branch, PR, head, failing checks, the editor note it waited in)
    type Candidate = (String, u64, String, Vec<String>, Option<String>);
    let candidates: Vec<Candidate> = w
        .state
        .branches
        .iter()
        .filter(|b| !matches!(b.pr_state.as_deref(), Some("merged" | "closed")))
        .filter_map(|b| {
            let st = b.pr_status.as_ref()?;
            if st.checks != "fail" || st.pending > 0 {
                return None;
            }
            let head = st.head.clone()?;
            // Each head is decided once, except failing checks sent to an
            // editor session that did not take them in time (or is gone):
            // those go to a headless agent after all.
            let mut waited = None;
            if let Some(x) = st.auto_fix.as_ref().filter(|x| x.head == head) {
                let n = x
                    .note
                    .as_deref()
                    .and_then(|id| crate::editor::note(w, id))?;
                let gone = || {
                    crate::editor::attached(w, workspace, &b.name)
                        .is_none_or(|e| Some(&e.session) != x.editor.as_ref())
                };
                if !n.pending() || !(crate::editor::overdue(w, &n, at) || gone()) {
                    return None;
                }
                waited = Some(n.id);
            }
            Some((b.name.clone(), b.pr?, head, st.failing.clone(), waited))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let on = fixes_checks(w);
    let agents = if on { all_agents(w) } else { Vec::new() };
    let tries = fix_tries(w);
    let mut started = Vec::new();
    for (branch, pr, head, failing, waited) in candidates {
        if let Some(id) = &waited {
            // Taken in the meantime: the session has it.
            if !crate::editor::withdraw(w, id).unwrap_or(false) {
                continue;
            }
        }
        let tip = w.branch_tip(&branch);
        let plan = if on {
            fix_plan(
                &agents,
                workspace,
                &branch,
                pr,
                &head,
                tip.as_deref(),
                tries,
            )
        } else {
            FixPlan::Skip("fixing failing checks is set to manual".into())
        };
        let note = |agent: Option<String>, skipped: Option<String>| crate::stack::AutoFix {
            head: head.clone(),
            agent,
            skipped,
            editor: None,
            note: None,
            at: now(),
        };
        let note = match plan {
            FixPlan::Wait => continue,
            FixPlan::Started(id) => note(Some(id), None),
            FixPlan::Skip(why) => note(None, Some(why)),
            FixPlan::Start => {
                let found = failure(w, &head);
                let trunk = w.state.trunk.trim_start_matches("origin/").to_string();
                let all_on_trunk = found.as_ref().is_some_and(|f| {
                    !f.on_trunk.is_empty() && failing.iter().all(|n| f.on_trunk.contains(n))
                });
                if all_on_trunk {
                    note(
                        None,
                        Some(format!(
                            "{} fail{} on {trunk} too, so not because of this branch",
                            failing.join(", "),
                            if failing.len() == 1 { "s" } else { "" }
                        )),
                    )
                } else {
                    let fix = CheckFix {
                        branch: branch.clone(),
                        pr,
                        head: head.clone(),
                        failing: failing.clone(),
                        asked: false,
                        pushed: None,
                        push_error: None,
                        unchanged: false,
                    };
                    // An agent open in the person's editor on this branch
                    // gets them, unless it already let them wait.
                    let sent = waited
                        .is_none()
                        .then(|| crate::editor::attached(w, workspace, &branch))
                        .flatten()
                        .and_then(|e| {
                            let text = fix_text(&fix, found.as_ref(), &trunk, true);
                            crate::editor::queue_checks(
                                w, workspace, &branch, pr, &head, text, &e.session,
                            )
                            .ok()
                            .map(|n| (e.session, n.id))
                        });
                    if let Some((session, id)) = sent {
                        crate::stack::AutoFix {
                            editor: Some(session),
                            note: Some(id),
                            ..note(None, None)
                        }
                    } else {
                        match start_fix_checks(w.path(), workspace, &fix, found.as_ref(), exe) {
                            Ok(a) => {
                                started.push(a.id.clone());
                                note(Some(a.id), None)
                            }
                            Err(e) => note(None, Some(format!("could not start an agent: {e}"))),
                        }
                    }
                }
            }
        };
        if let Some(i) = w.find(&branch) {
            if let Some(st) = w.state.branches[i].pr_status.as_mut() {
                st.auto_fix = Some(note);
            }
        }
    }
    w.save()?;
    Ok(started)
}

/// A person asked an agent to fix `branch`'s failing checks: start one now,
/// whatever the setting and the tries so far say. Returns the agent
/// still working on the branch's current head, if there is one.
pub fn fix_checks_now(cwd: &Path, workspace: &str, branch: &str, exe: &Path) -> Result<Agent> {
    let here = Window::open(cwd)?;
    let ws = workspace::find_local(&here, workspace)?;
    let w = Window::open(&ws.path)?;
    let i = w.find(branch).ok_or_else(|| {
        agent_err_with(
            "not_in_stack",
            format!(
                "branch {branch} is not in workspace {}'s stack",
                ws.record.name
            ),
            json!({ "branch": branch }),
        )
    })?;
    let b = &w.state.branches[i];
    let tip = w
        .branch_tip(branch)
        .ok_or_else(|| agent_err("no_branch", format!("no branch {branch}")))?;
    let pr =
        b.pr.ok_or_else(|| agent_err("no_pr", format!("{branch} has no pull request yet")))?;
    let failing = b
        .pr_status
        .as_ref()
        .map(|s| s.failing.clone())
        .unwrap_or_default();
    for a in all_agents(&w) {
        let same = a.workspace == ws.record.id
            && (a.state.is_active() || a.state == AgentState::Landing)
            && a.fix
                .as_ref()
                .is_some_and(|f| f.branch == branch && f.head == tip);
        if same {
            return Ok(a);
        }
    }
    let failure = crate::github::token().ok().and_then(|t| {
        let api = crate::github::Api::new(t);
        let repo = w.github_repo(None).ok()?;
        fetch_failure(&api, &repo, &tip, w.base().as_deref()).ok()
    });
    let fix = CheckFix {
        branch: branch.to_string(),
        pr,
        head: tip,
        failing,
        asked: true,
        pushed: None,
        push_error: None,
        unchanged: false,
    };
    start_fix_checks(&ws.path, &ws.record.id, &fix, failure.as_ref(), exe)
}

/// A fix agent's work is on the branch: push it to the PR (queued behind
/// the landing when that waits too).
fn push_fix(cwd: &Path, dir: &Path, a: &Agent, queue: bool) -> Agent {
    let Some(f) = &a.fix else {
        return a.clone();
    };
    let op = Op::Submit {
        branch: Some(a.start.branch.clone()),
    };
    let r = workspace::edit_full(
        cwd,
        &a.workspace,
        op,
        Some(&format!("agent:{}", a.id)),
        queue,
        workspace::OnConflict::Fail,
    );
    let (step, pushed, err) = match r {
        Ok(o) if o.outcome == RequestStatus::Queued => (
            format!(
                "The push to PR #{} waits: {}",
                f.pr,
                o.reason.unwrap_or_default()
            ),
            None,
            None,
        ),
        Ok(_) => {
            let tip = agent_window(cwd, a)
                .ok()
                .and_then(|w| w.branch_tip(&a.start.branch));
            (format!("Pushed the fix to PR #{}", f.pr), tip, None)
        }
        Err(e) => (
            format!("Could not push the fix to PR #{}: {e}", f.pr),
            None,
            Some(e.to_string()),
        ),
    };
    add_step(dir, "line", &step);
    // Earlier fix agents of this branch that stopped short are done with.
    if pushed.is_some() {
        if let Ok(w) = agent_window(cwd, a) {
            for old in all_agents(&w) {
                let earlier = old.id != a.id
                    && old.workspace == a.workspace
                    && old.state.is_done()
                    && old.fix.as_ref().is_some_and(|o| o.branch == f.branch);
                if earlier {
                    let _ = discard(cwd, &old.id);
                }
            }
        }
    }
    update(dir, |x| {
        if let Some(f) = x.fix.as_mut() {
            f.pushed = pushed.clone();
            f.push_error = err.clone();
        }
        Ok(())
    })
    .unwrap_or_else(|_| a.clone())
}

/// Files of a resolve agent's result that still hold conflict markers.
fn markers_in(a: &Agent) -> Vec<String> {
    let Some(h) = &a.conflict else {
        return Vec::new();
    };
    h.paths
        .iter()
        .filter(|p| {
            fs::read_to_string(a.worktree.join(p)).is_ok_and(|t| {
                let mut open = false;
                for l in t.lines() {
                    if l.starts_with("<<<<<<< ") {
                        open = true;
                    } else if open && l.starts_with(">>>>>>> ") {
                        return true;
                    }
                }
                false
            })
        })
        .cloned()
        .collect()
}

/// Spawn the worker; a failure to spawn fails the agent rather than losing it.
fn launch(exe: &Path, dir: &Path) -> Result<Agent> {
    match spawn_worker(exe, dir) {
        Ok(()) => read_agent(dir),
        Err(e) => update(dir, |a| {
            a.state = AgentState::Failed;
            a.error = Some(format!("could not start the agent's worker: {e}"));
            Ok(())
        }),
    }
}

/// Launch `agentvc agent-worker <dir>` detached from the caller.
fn spawn_worker(exe: &Path, dir: &Path) -> Result<()> {
    let log = dir.join("worker.log");
    let f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .at(&log)?;
    let mut cmd = Command::new(exe);
    cmd.arg("agent-worker")
        .arg(dir)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(f.try_clone().at(&log)?)
        .stderr(f);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A hidden console of its own, so closing the terminal the agent
        // was started from does not end it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().at(exe)?;
    Ok(())
}

// ---- reading -----------------------------------------------------------------

/// Fill the computed fields, and mark an agent whose worker died as failed.
fn refresh(
    dir: &Path,
    mut a: Agent,
    here: &str,
    stall_after: i64,
    tips: &mut dyn FnMut(&Agent) -> Option<String>,
) -> Agent {
    if a.state.is_active() && a.machine == here {
        let dead = match a.worker_pid {
            Some(pid) => !pid_alive(pid),
            // A worker records its pid within a second of starting.
            None => now() - a.updated_at > 30,
        };
        if dead {
            // Its runner (or check) may outlive it: don't leave it working
            // in the worktree behind the person's back.
            if let Some(pid) = a.child_pid.filter(|p| pid_alive(*p)) {
                kill_now(pid);
            }
            if let Ok(b) = update(dir, |b| {
                if b.state.is_active() && b.worker_pid == a.worker_pid {
                    b.state = AgentState::Failed;
                    b.error = Some("the agent's worker stopped unexpectedly".into());
                    b.question = None;
                    b.worker_pid = None;
                    b.child_pid = None;
                }
                Ok(())
            }) {
                a = b;
            }
        }
    }
    // Records written before final states dropped it.
    a.settle_last_step();
    if a.state.is_working() {
        if let Some(t) = a.turn_started_at {
            a.seconds += (now() - t).max(0);
        }
    }
    // Quiet for too long while it runs (not while it waits on a person,
    // and not while its check runs, which writes elsewhere).
    let quiet_since = last_output(dir).max(a.turn_started_at.unwrap_or(0));
    a.stalled = a.state == AgentState::Running
        && stall_after > 0
        && quiet_since > 0
        && now() - quiet_since >= stall_after
        && !a.last_step.as_deref().is_some_and(|s| {
            [SETTING_UP, IN_REVIEW, "Checking"]
                .iter()
                .any(|p| s.starts_with(p))
        });
    if a.state.is_done() {
        if let Some(t) = tips(&a) {
            // A resolution is stale once its branch moved off the tip whose
            // restack it resolves.
            let base = a.conflict.as_ref().map_or(&a.start.commit, |c| &c.old);
            a.stale = t != *base;
        }
    }
    a.urgency = a.compute_urgency();
    a.waiting_since = a.urgency.map(|_| match &a.question {
        Some(q) => q.asked_at,
        None if a.stalled => quiet_since,
        None => a.finished_at.unwrap_or(a.updated_at),
    });
    a
}

/// When the runner of the agent in `dir` last wrote output (unix seconds),
/// 0 when it never did.
fn last_output(dir: &Path) -> i64 {
    fs::metadata(dir.join(OUTPUT))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

/// Move a closed agent's directory into its root's archive.
fn archive(root: &Path, dir: &Path) -> bool {
    let Some(name) = dir.file_name() else {
        return false;
    };
    let to = root.join(ARCHIVE);
    fs::create_dir_all(&to).is_ok() && fs::rename(dir, to.join(name)).is_ok()
}

/// What [`list`] returns.
#[derive(Clone, Debug, Serialize)]
pub struct AgentList {
    /// Newest first, landed and discarded ones only with `all`.
    pub agents: Vec<Agent>,
    /// How many need a person.
    pub needs_you: usize,
    /// Agents working on this machine, and how many may.
    pub working: usize,
    pub limit: usize,
    pub machine: String,
    /// Whoever asked may start, answer, stop and land agents here. False for
    /// calls relayed by the hosted service to a daemon without
    /// `--allow-remote-agents`.
    pub can_steer: bool,
}

/// Every agent of the repo containing `cwd`.
pub fn list(cwd: &Path, all: bool) -> Result<AgentList> {
    let w = Window::open(cwd)?;
    let roots = space_roots(&w);
    let here = workspace::machine();
    let windows: std::cell::RefCell<std::collections::HashMap<String, Option<Window>>> =
        Default::default();
    let locals = workspace::space_locals(&w).unwrap_or_default();
    let with_window = |ws: &str, f: &mut dyn FnMut(&Window) -> Option<String>| {
        let mut map = windows.borrow_mut();
        let win = map.entry(ws.to_string()).or_insert_with(|| {
            locals
                .iter()
                .find(|l| l.record.id == ws)
                .and_then(|l| Window::open(&l.path).ok())
        });
        win.as_ref().and_then(f)
    };
    let mut tips = |a: &Agent| -> Option<String> {
        with_window(&a.workspace, &mut |win| {
            if a.start.trunk {
                win.base()
            } else {
                win.branch_tip(&a.start.branch)
            }
        })
    };
    // A landed agent stays listed while the branch its work landed on is in
    // its workspace's stack: it still takes replies and review comments.
    let follows_up = |a: &Agent| -> bool {
        a.state == AgentState::Landed
            && a.landed.as_ref().is_some_and(|l| {
                l.outcome == RequestStatus::Applied
                    && with_window(&a.workspace, &mut |win| {
                        win.tracks(&l.branch).then(String::new)
                    })
                    .is_some()
            })
    };
    let stall_after = duration_config(&w, "agentvc.agents-stall-after", DEFAULT_STALL_AFTER);
    let archive_after = duration_config(&w, "agentvc.agents-archive-after", DEFAULT_ARCHIVE_AFTER);
    let mut agents: Vec<Agent> = Vec::new();
    for root in &roots {
        let Ok(rd) = fs::read_dir(root) else { continue };
        for e in rd.flatten() {
            let dir = e.path();
            let Ok(a) = read_agent(&dir) else { continue };
            let a = settle_landing(&dir, a, &w);
            // Long closed: out of the way, so listing stays cheap (#232).
            if a.state.is_closed()
                && archive_after > 0
                && now() - a.finished_at.unwrap_or(a.updated_at) >= archive_after
                && !follows_up(&a)
                && archive(root, &dir)
            {
                continue;
            }
            if !all && a.state.is_closed() && !follows_up(&a) {
                continue;
            }
            // Agents made before checkouts shared a space can share an id;
            // this checkout's own win.
            if agents.iter().any(|x| x.id == a.id) {
                continue;
            }
            agents.push(refresh(&dir, a, &here, stall_after, &mut tips));
        }
    }
    agents.sort_by_key(|a| std::cmp::Reverse(parse_agent_id(&a.id).unwrap_or(0)));
    let needs_you = agents.iter().filter(|a| a.urgency.is_some()).count();
    let working = agents
        .iter()
        .filter(|a| a.machine == here && a.state.is_working())
        .count();
    Ok(AgentList {
        agents,
        needs_you,
        working,
        limit: limit(&w),
        machine: here,
        can_steer: true,
    })
}

fn limit(w: &Window) -> usize {
    config(w, "agentvc.agents-max")
        .and_then(|v| v.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_LIMIT)
}

/// One agent's record as stored, without the checks [`list`] makes.
pub fn record(cwd: &Path, id: &str) -> Result<Agent> {
    read_agent(&agent_dir(cwd, id)?)
}

/// One agent with its recent steps.
#[derive(Clone, Debug, Serialize)]
pub struct AgentDetail {
    pub agent: Agent,
    pub steps: Vec<Step>,
}

pub fn show(cwd: &Path, id: &str) -> Result<AgentDetail> {
    let dir = agent_dir(cwd, id)?;
    let listed = list(cwd, true)?
        .agents
        .into_iter()
        .find(|a| a.id == id.trim());
    // Not listed: archived (#232), shown as stored.
    let mut agent = match listed {
        Some(a) => a,
        None => read_agent(&dir)?,
    };
    // While it works, what it changed so far, uncommitted files included.
    if agent.state.is_active() && agent.worktree.is_dir() {
        agent.result = Some(changes_of(&agent, true));
        agent.stack = stack_of(&agent);
    }
    if agent.state.is_working() {
        agent.live_text = live_text(&dir);
    }
    Ok(AgentDetail {
        agent,
        // Tool calls come with their outputs: two steps each.
        steps: steps(&dir, 400).into_iter().map(Step::shortened).collect(),
    })
}

// ---- talking to it -----------------------------------------------------------

/// Send the agent a follow-up. An agent waiting on a question gets it as the
/// answer; a stopped one starts another turn with it.
pub fn reply(cwd: &Path, id: &str, text: &str, exe: &Path) -> Result<Agent> {
    reply_with(cwd, id, text, exe, false)
}

/// [`reply`], steering an agent that is working: the message waits for
/// the end of its turn and starts the next one (`now` false), or `now`
/// interrupts the turn under way and the agent goes on with the message
/// right away, its session and what it did so far kept. Like typing into
/// Claude Code or Cursor while they work.
pub fn reply_with(cwd: &Path, id: &str, text: &str, exe: &Path, now_: bool) -> Result<Agent> {
    reply_from(cwd, id, "you", text, exe, now_)
}

/// [`reply_with`], from the person (`you`) or the `reviewer`.
fn reply_from(
    cwd: &Path,
    id: &str,
    from: &str,
    text: &str,
    exe: &Path,
    now_: bool,
) -> Result<Agent> {
    let text = text.trim();
    if text.is_empty() {
        return Err(agent_err("reply_required", "the reply is empty"));
    }
    let dir = agent_dir(cwd, id)?;
    let a = settle_landing(&dir, read_agent(&dir)?, &Window::open(cwd)?);
    match a.state {
        AgentState::Asking => return answer(cwd, id, Some(text), None),
        AgentState::Landing => return Err(landing_queued(&a)),
        AgentState::NeedsApproval => {
            return Err(agent_err(
                "needs_approval",
                format!("{id} is waiting for Approve or Deny"),
            ))
        }
        AgentState::Queued | AgentState::Running => return steer(&dir, text, now_),
        AgentState::Landed => reopen(cwd, &dir, &a)?,
        AgentState::Discarded => {
            return Err(agent_err(
                "agent_closed",
                format!("{id} is {:?}", a.state).to_lowercase(),
            ))
        }
        _ => {}
    }
    // Never two runners in one worktree: one left over from a worker that
    // died goes first.
    if let Some(pid) = a.child_pid.filter(|p| pid_alive(*p)) {
        terminate(pid);
    }
    let a = update(&dir, |a| {
        a.state = AgentState::Queued;
        a.pending_reply = Some(text.to_string());
        a.child_pid = None;
        a.error = None;
        a.stop_requested = false;
        a.worker_pid = None;
        if from == "you" {
            a.review_rounds = 0;
        }
        a.messages.push(Message {
            from: from.into(),
            text: text.into(),
            at: now(),
            answer: false,
        });
        Ok(())
    })?;
    add_step(&dir, from, text);
    let _ = a;
    launch(exe, &dir)
}

/// A message for a working agent: queued for its next turn, and with `now`
/// its runner is interrupted so that turn starts at once (see [`work`]).
fn steer(dir: &Path, text: &str, now_: bool) -> Result<Agent> {
    let a = update(dir, |a| {
        if !matches!(a.state, AgentState::Queued | AgentState::Running) {
            return Err(agent_err(
                "agent_busy",
                format!("{} is not working any more; reply again", a.id),
            ));
        }
        a.pending_reply = Some(match a.pending_reply.take() {
            Some(p) => format!("{p}\n\n{text}"),
            None => text.to_string(),
        });
        if now_ && a.child_pid.is_some() {
            a.steer = true;
        }
        a.messages.push(Message {
            from: "you".into(),
            text: text.into(),
            at: now(),
            answer: false,
        });
        Ok(())
    })?;
    add_step(
        dir,
        "you",
        &format!("{} {text}", if a.steer { "(now)" } else { "(next)" }),
    );
    if a.steer {
        if let Some(pid) = a.child_pid.filter(|p| pid_alive(*p)) {
            terminate(pid);
        }
    }
    read_agent(dir)
}

/// Answer the agent's open question: `text` for `ask_human`, `allow` (and
/// an optional reason in `text`) for an approval.
pub fn answer(cwd: &Path, id: &str, text: Option<&str>, allow: Option<bool>) -> Result<Agent> {
    let dir = agent_dir(cwd, id)?;
    let a = update(&dir, |a| {
        let q = a.question.clone().ok_or_else(|| {
            agent_err(
                "no_question",
                format!("{} is not waiting on a question", a.id),
            )
        })?;
        let ans = match q.kind {
            QuestionKind::Ask => Answer {
                text: Some(
                    text.filter(|t| !t.trim().is_empty())
                        .ok_or_else(|| agent_err("reply_required", "the answer is empty"))?
                        .to_string(),
                ),
                allow: None,
            },
            QuestionKind::Approve => Answer {
                text: text.map(str::to_string),
                allow: Some(allow.ok_or_else(|| {
                    agent_err("allow_required", "approve or deny (--allow / --deny)")
                })?),
            },
        };
        let answers = dir.join("answers");
        fs::create_dir_all(&answers).at(&answers)?;
        let path = answers.join(format!("{}.json", q.id));
        fs::write(
            &path,
            serde_json::to_string(&ans).expect("answer serializes"),
        )
        .at(&path)?;
        let said = match (q.kind, ans.allow) {
            (QuestionKind::Approve, Some(true)) => "Approved".to_string(),
            (QuestionKind::Approve, _) => {
                format!(
                    "Denied{}",
                    text.map(|t| format!(": {t}")).unwrap_or_default()
                )
            }
            _ => ans.text.clone().unwrap_or_default(),
        };
        a.messages.push(Message {
            from: "you".into(),
            text: said,
            at: now(),
            answer: true,
        });
        a.question = None;
        a.state = AgentState::Running;
        Ok(())
    })?;
    Ok(a)
}

/// The directory of the agent this process runs inside (`AGENTVC_AGENT_DIR`).
fn own_dir() -> Result<PathBuf> {
    std::env::var_os(ENV_DIR)
        .map(PathBuf::from)
        .filter(|d| d.join(RECORD).exists())
        .ok_or_else(|| {
            agent_err(
                "not_an_agent",
                "only an agent started by `agentvc agent start` can ask the person",
            )
        })
}

fn new_question_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("q{nanos:x}")
}

/// Put `q` to the person and wait for the answer file.
fn wait_for_answer(q: Question) -> Result<Answer> {
    let dir = own_dir()?;
    let state = match q.kind {
        QuestionKind::Ask => AgentState::Asking,
        QuestionKind::Approve => AgentState::NeedsApproval,
    };
    let id = q.id.clone();
    let text = q.text.clone();
    let kind = q.kind;
    update(&dir, |a| {
        a.state = state;
        a.question = Some(q);
        if kind == QuestionKind::Ask {
            a.messages.push(Message {
                from: "agent".into(),
                text: text.clone(),
                at: now(),
                answer: false,
            });
        }
        Ok(())
    })?;
    add_step(&dir, "question", &text);
    let path = dir.join("answers").join(format!("{id}.json"));
    loop {
        if let Ok(t) = fs::read_to_string(&path) {
            if let Ok(ans) = serde_json::from_str::<Answer>(&t) {
                return Ok(ans);
            }
        }
        match read_agent(&dir) {
            Ok(a) if a.stop_requested || a.state.is_closed() => {
                return Err(agent_err("agent_stopped", "the person stopped this agent"));
            }
            // Its worker died and the agent was marked failed: nobody will
            // answer here.
            Ok(a) if !a.state.is_active() => {
                return Err(agent_err(
                    "agent_stopped",
                    format!("the agent is {}; nobody will answer", state_word(a.state)),
                ));
            }
            _ => {}
        }
        std::thread::sleep(POLL);
    }
}

/// `ask_human`: ask the person one question and wait for the answer.
pub fn ask(question: &str) -> Result<String> {
    let q = Question {
        id: new_question_id(),
        kind: QuestionKind::Ask,
        text: question.trim().to_string(),
        tool: None,
        input: None,
        asked_at: now(),
    };
    Ok(wait_for_answer(q)?.text.unwrap_or_default())
}

/// The permission prompt tool: ask the person to approve `tool` with
/// `input`. Returns Claude Code's permission decision.
pub fn approve(tool: &str, input: &Value) -> Result<Value> {
    if tool.starts_with("mcp__agentvc__") {
        return Ok(json!({ "behavior": "allow", "updatedInput": input }));
    }
    let summary = step_of_tool(tool, input);
    let q = Question {
        id: new_question_id(),
        kind: QuestionKind::Approve,
        text: summary,
        tool: Some(tool.to_string()),
        input: Some(input.clone()),
        asked_at: now(),
    };
    let ans = wait_for_answer(q)?;
    Ok(if ans.allow == Some(true) {
        json!({ "behavior": "allow", "updatedInput": input })
    } else {
        json!({
            "behavior": "deny",
            "message": ans.text.unwrap_or_else(|| "The person denied this.".into()),
        })
    })
}

// ---- stopping, landing, discarding -------------------------------------------

#[cfg(unix)]
fn signal_group(pid: i64, sig: libc::c_int) {
    if let Ok(p) = libc::pid_t::try_from(pid) {
        // The runner and the check lead their own process group: signal
        // their children too.
        unsafe {
            libc::kill(-p, sig);
            libc::kill(p, sig);
        }
    }
}

/// How long a runner gets to exit after SIGTERM before SIGKILL.
#[cfg(unix)]
fn grace() -> Duration {
    std::env::var("AGENTVC_AGENT_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5))
}

/// Stop the process group `pid` leads: SIGTERM, then SIGKILL if it is
/// still there after [`grace`].
#[cfg(unix)]
fn terminate(pid: i64) {
    signal_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + grace();
    while pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_group(pid, libc::SIGKILL);
}

/// Kill the process group `pid` leads now (its worker is gone, nothing
/// waits for it to finish cleanly).
#[cfg(unix)]
fn kill_now(pid: i64) {
    signal_group(pid, libc::SIGKILL);
}

/// Stop `pid` and what it started. Windows has no signal to ask first with.
#[cfg(not(unix))]
fn terminate(pid: i64) {
    kill_now(pid);
}

#[cfg(not(unix))]
fn kill_now(pid: i64) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Stop a queued or working agent. It ends up `stopped`, with whatever it
/// did so far committed.
pub fn stop(cwd: &Path, id: &str) -> Result<Agent> {
    let dir = agent_dir(cwd, id)?;
    let a = update(&dir, |a| {
        if !a.state.is_active() {
            return Err(agent_err("not_running", format!("{} is not running", a.id)));
        }
        a.stop_requested = true;
        Ok(())
    })?;
    if let Some(pid) = a.child_pid.filter(|p| pid_alive(*p)) {
        terminate(pid);
    }
    Ok(a)
}

/// `git worktree add` with a parallel checkout (one worker per core) unless
/// the person set `checkout.workers` themselves: in a big repo this makes
/// the agent's copy several times faster.
fn add_worktree(w: &Window, path: &str, extra: &[&str], commit: &str) -> Result<()> {
    let parallel = w
        .repo
        .git(&["config", "--get", "checkout.workers"], None)
        .is_err();
    let mut args: Vec<&str> = Vec::new();
    if parallel {
        args.extend(["-c", "checkout.workers=0"]);
    }
    args.extend(["worktree", "add", "--quiet"]);
    args.extend(extra);
    args.extend([path, commit]);
    w.repo.git(&args, None).map(|_| ())
}

fn mark_worktree(wt: &Path, id: &str) {
    if let Ok(g) = git_in(wt).git(&["rev-parse", "--absolute-git-dir"], None) {
        let _ = fs::write(Path::new(&g).join(AGENT_MARKER), id);
    }
}

/// Check out the agent's branch in its worktree, if that is not done yet:
/// a new agent, or a landed one taking a follow-up.
fn prepare_worktree(dir: &Path, a: &Agent) -> Result<()> {
    let from = a
        .setup_from
        .clone()
        .or_else(|| dir.ancestors().nth(3).map(Path::to_path_buf))
        .ok_or_else(|| agent_err("no_workspace", "the agent's workspace is gone"))?;
    if a.worktree.is_dir() {
        // A resolve agent's worktree is made when it starts; seed it once,
        // here in the background.
        if a.conflict.is_some() && !dir.join(SEEDED).exists() {
            if let Ok(w) = Window::open(&from) {
                seed_worktree(dir, a, &w, &from);
            }
        }
        return Ok(());
    }
    let w = Window::open(&from)?;
    let t = Instant::now();
    let _ = update(dir, |a| {
        a.last_step = Some("Making its own copy of the repo".into());
        Ok(())
    });
    if let Some(p) = a.worktree.parent() {
        fs::create_dir_all(p).at(p)?;
    }
    add_worktree(&w, &a.worktree.to_string_lossy(), &[], &a.branch)?;
    mark_worktree(&a.worktree, &a.id);
    add_step(
        dir,
        "line",
        &format!("Made its copy in {:.1}s", t.elapsed().as_secs_f64()),
    );
    seed_worktree(dir, a, &w, &from);
    Ok(())
}

/// Give the agent's fresh worktree the workspace's build and dependency
/// folders (copy-on-write where the filesystem can), so its first build and
/// install are incremental instead of cold. Never fails the agent: what
/// could not be seeded is said in its steps.
fn seed_worktree(dir: &Path, a: &Agent, w: &Window, from: &Path) {
    let mode = a
        .seed
        .as_deref()
        .and_then(workspace::SeedMode::parse)
        .unwrap_or_default();
    let _ = fs::write(dir.join(SEEDED), "");
    if a.setup.is_some() {
        let _ = fs::write(dir.join(SETUP_DUE), "");
    }
    let env = workspace::copy_env_files(from, &a.worktree, &a.env_files);
    if !env.copied.is_empty() {
        add_step(
            dir,
            "line",
            &format!("Copied {} from the workspace", env.copied.join(", ")),
        );
    }
    for (file, why) in &env.failed {
        add_step(dir, "line", &format!("Not copied: {file} ({why})"));
    }
    if mode == workspace::SeedMode::Off {
        return;
    }
    let _ = update(dir, |a| {
        a.last_step = Some("Seeding build folders".into());
        Ok(())
    });
    let seeded = workspace::seed_folders(w, from, &a.worktree, mode, &a.seed_paths);
    if seeded.is_empty() {
        return;
    }
    let done: Vec<&workspace::Seeded> = seeded.iter().filter(|s| s.how != "skipped").collect();
    let skipped: Vec<&workspace::Seeded> = seeded.iter().filter(|s| s.how == "skipped").collect();
    if !done.is_empty() {
        let ms: u128 = done.iter().map(|s| s.millis).sum();
        let copied: u64 = done.iter().map(|s| s.bytes_copied).sum();
        let hows: Vec<&str> = {
            let mut h: Vec<&str> = done.iter().map(|s| s.how.as_str()).collect();
            h.sort_unstable();
            h.dedup();
            h
        };
        add_step(
            dir,
            "line",
            &format!(
                "Seeded {} from the workspace in {:.1}s ({}{})",
                done.iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                ms as f64 / 1000.0,
                hows.join(", "),
                if copied > 0 {
                    format!(", {} MB copied", copied / (1024 * 1024))
                } else {
                    String::new()
                }
            ),
        );
    }
    if !skipped.is_empty() {
        add_step(
            dir,
            "line",
            &format!(
                "Not seeded: {} ({})",
                skipped
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                skipped[0].reason.as_deref().unwrap_or("")
            ),
        );
    }
}

fn remove_worktree(w: &Window, a: &Agent) {
    if a.worktree.exists() {
        let _ = w.repo.git(
            &[
                "worktree",
                "remove",
                "--force",
                &a.worktree.to_string_lossy(),
            ],
            None,
        );
    }
    let _ = w.repo.git(&["worktree", "prune"], None);
}

/// Put the agent's work on its workspace's stack: its branch as a child of
/// the start branch ([`Mode::New`]) or as the start branch's new version
/// ([`Mode::Revise`]). Goes through the workspace's edit queue, so it waits
/// while an agent works in that workspace's own checkout.
pub fn land(cwd: &Path, id: &str) -> Result<(Agent, EditOutcome)> {
    land_as(cwd, id, false)
}

fn land_as(cwd: &Path, id: &str, automatic: bool) -> Result<(Agent, EditOutcome)> {
    let dir = agent_dir(cwd, id)?;
    let a = read_agent(&dir)?;
    if !a.state.is_done() {
        return Err(agent_err_with(
            "not_ready",
            format!("{id} is {}; land it after it stops", state_word(a.state)),
            json!({ "state": a.state }),
        ));
    }
    let w = agent_window(cwd, &a)?;
    // A conflict's resolution is one tree; other agents may have made one
    // review per branch.
    let parts = if a.mode == Mode::Resolve {
        vec![a.branch.clone()]
    } else {
        parts_of(&a)
    };
    let mut tips = Vec::new();
    for p in &parts {
        tips.push(
            w.branch_tip(p)
                .ok_or_else(|| agent_err("no_branch", format!("the agent's branch {p} is gone")))?,
        );
    }
    if tips.last() == Some(&a.start.commit) {
        // A failed or stopped turn that changed nothing stays for a look.
        if a.mode != Mode::Resolve && a.state == AgentState::Ready {
            if let Some(done) = close_unchanged(&w, &dir, &a, automatic)? {
                let out = EditOutcome {
                    outcome: RequestStatus::Applied,
                    request_id: String::new(),
                    workspace: a.workspace.clone(),
                    reason: Some("nothing to land".into()),
                    result: None,
                };
                return Ok((done, out));
            }
        }
        return Err(agent_err(
            "nothing_to_land",
            format!("{id} changed nothing"),
        ));
    }
    let from = format!("agent:{id}");
    // Each review joins the stack on the one before; a revise moves the
    // start branch to the first.
    let mut ops = Vec::new();
    let mut parent = a.start.branch.clone();
    if a.mode == Mode::Resolve {
        let conflict = a
            .conflict
            .clone()
            .ok_or_else(|| agent_err("bad_mode", format!("{id} has no conflict to resolve")))?;
        let left = markers_in(&a);
        if !left.is_empty() {
            return Err(agent_err_with(
                "unresolved_conflicts",
                format!("conflict markers are left in {}", left.join(", ")),
                json!({ "paths": left }),
            ));
        }
        let tree = w
            .repo
            .git(&["rev-parse", &format!("{}^{{tree}}", tips[0])], None)?;
        ops.push(Op::Resolve {
            branch: a.start.branch.clone(),
            tree,
            conflict,
        });
    } else {
        for (i, p) in parts.iter().enumerate() {
            if i == 0 && a.mode == Mode::Revise {
                ops.push(Op::Revise {
                    branch: a.start.branch.clone(),
                    commit: tips[0].clone(),
                    base: a.start.commit.clone(),
                });
                continue;
            }
            ops.push(Op::Adopt {
                branch: p.clone(),
                parent: parent.clone(),
                // The start branch may have been amended or restacked since:
                // only what the agent added is its own.
                base: Some(if i == 0 {
                    a.start.commit.clone()
                } else {
                    tips[i - 1].clone()
                }),
            });
            parent = p.clone();
        }
    }
    let landed_on = parent;
    if a.mode == Mode::Revise {
        // Refuse before the worktree goes, so the agent can go on.
        let now_at = w.branch_tip(&a.start.branch);
        if now_at.as_deref() != Some(a.start.commit.as_str()) {
            return Err(agent_err_with(
                "branch_moved",
                format!(
                    "{} changed since {id} started; land it as a new branch or ask it to start again from there",
                    a.start.branch
                ),
                json!({ "branch": a.start.branch, "tip": now_at, "base": a.start.commit }),
            ));
        }
    }
    // The branches must not stay checked out in the agent's worktree, or
    // the workspace could not check them out. The worktree itself stays
    // until the work is on the stack (#203).
    let head = git_in(&a.worktree)
        .git(&["symbolic-ref", "--short", "-q", "HEAD"], None)
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| a.branch.clone());
    if a.worktree.is_dir() {
        git_in(&a.worktree).git(&["checkout", "--quiet", "--detach"], None)?;
    }
    // Where the stack's undo log stood, to put back a landing of several
    // branches whose later part fails.
    let mark = workspace::undo_mark(cwd, &a.workspace).ok().flatten();
    let mut out: Option<EditOutcome> = None;
    for op in ops {
        // Once one part waits in the queue, the rest wait behind it.
        let queue = out
            .as_ref()
            .is_some_and(|o| o.outcome == RequestStatus::Queued);
        // Branches above that conflict go to agents of their own (or stop
        // for the person), as the workspace's `conflicts` setting says.
        match workspace::edit_full(
            cwd,
            &a.workspace,
            op,
            Some(&from),
            queue,
            workspace::OnConflict::Resolve,
        ) {
            Ok(o) => out = Some(o),
            Err(e) => {
                let applied = out
                    .as_ref()
                    .is_some_and(|o| o.outcome == RequestStatus::Applied);
                let undone = if applied {
                    workspace::undo_since(cwd, &a.workspace, mark)
                } else {
                    Ok(())
                };
                reattach_worktree(&w, &a, &head);
                if let Err(u) = undone {
                    return Err(agent_err_with(
                        "land_incomplete",
                        format!(
                            "{id} landed only in part ({e}), and putting the stack back failed ({u}); see `agentvc stack undo --list`"
                        ),
                        json!({ "code": e.code(), "undo_code": u.code() }),
                    ));
                }
                return Err(e);
            }
        }
    }
    let out = out.expect("at least one branch to land");
    let landing = Landing {
        outcome: out.outcome,
        request_id: out.request_id.clone(),
        branch: landed_on,
        at: now(),
        automatic,
        from: None,
        head: None,
    };
    if out.outcome == RequestStatus::Queued {
        // Not landed yet: the agent keeps its worktree, and goes back to how
        // it was if the queued edit fails ([`settle_landing`]).
        let why = out.reason.clone().unwrap_or_default();
        let state = a.state;
        let a = update(&dir, |a| {
            a.state = AgentState::Landing;
            a.landed = Some(Landing {
                from: Some(state),
                head: Some(head.clone()),
                ..landing.clone()
            });
            a.land_error = None;
            Ok(())
        })?;
        add_step(
            &dir,
            "line",
            &format!("Waiting to land on {}: {why}", landing.branch),
        );
        let a = push_fix(cwd, &dir, &a, true);
        return Ok((a, out));
    }
    let a = complete_landing(&w, &dir, &a, &parts, landing)?;
    let a = push_fix(cwd, &dir, &a, false);
    Ok((a, out))
}

/// An agent that changed no files (it answered, reviewed, or edited the
/// stack itself with [`edit_stack`]) has nothing to land: close it on the
/// branch it started from, without a branch of its own on the stack, so a
/// follow-up revises that branch. `None` when it started on the trunk (or
/// a branch that left the stack): it stays ready, with nothing to land.
fn close_unchanged(w: &Window, dir: &Path, a: &Agent, automatic: bool) -> Result<Option<Agent>> {
    if a.start.trunk || !w.tracks(&a.start.branch) {
        return Ok(None);
    }
    remove_worktree(w, a);
    for b in std::iter::once(&a.branch).chain(a.stack.iter()) {
        if w.branch_tip(b).as_deref() == Some(a.start.commit.as_str()) && !w.tracks(b) {
            let _ = w.repo.git(&["branch", "-D", b], None);
        }
    }
    let on = a.start.branch.clone();
    let done = update(dir, |r| {
        r.state = AgentState::Landed;
        r.landed = Some(Landing {
            outcome: RequestStatus::Applied,
            request_id: String::new(),
            branch: on.clone(),
            at: now(),
            automatic,
            from: None,
            head: None,
        });
        r.land_error = None;
        if let Some(f) = r.fix.as_mut() {
            f.unchanged = true;
        }
        Ok(())
    })?;
    let text = if let Some(f) = a.fix.as_ref().filter(|_| a.stack_edits.is_empty()) {
        format!(
            "Changed no files: nothing to land or push; the failing checks of PR #{} are yours to look at",
            f.pr
        )
    } else if a.stack_edits.is_empty() {
        format!("Changed no files: nothing to land, {on} stays as it is")
    } else {
        format!(
            "Edited the stack in place ({}); no new branch",
            a.stack_edits.join(", ")
        )
    };
    add_step(dir, "result", &text);
    Ok(Some(done))
}

/// The work is on the stack: let go of the agent's worktree and of the
/// branches the landing used up, and mark the agent landed.
fn complete_landing(
    w: &Window,
    dir: &Path,
    a: &Agent,
    parts: &[String],
    landing: Landing,
) -> Result<Agent> {
    remove_worktree(w, a);
    // Its own branch, when the work went elsewhere (a revise, or reviews on
    // branches of their own).
    let own_unused = !parts.contains(&a.branch)
        && w.branch_tip(&a.branch).as_deref() == Some(a.start.commit.as_str());
    if own_unused {
        let _ = w.repo.git(&["branch", "-D", &a.branch], None);
    }
    // A revise or a resolve moved the start branch to the first commit.
    if a.mode != Mode::New {
        if let Some(first) = parts.first() {
            let _ = w.repo.git(&["branch", "-D", first], None);
        }
    }
    let automatic = landing.automatic;
    let a = update(dir, |a| {
        a.state = AgentState::Landed;
        a.landed = Some(Landing {
            outcome: RequestStatus::Applied,
            from: None,
            head: None,
            ..landing.clone()
        });
        a.land_error = None;
        Ok(())
    })?;
    add_step(
        dir,
        "result",
        &format!(
            "Landed on {}{}",
            landing.branch,
            if automatic { " automatically" } else { "" }
        ),
    );
    Ok(a)
}

/// The error for a follow-up to an agent whose landing waits in its
/// workspace's edit queue.
fn landing_queued(a: &Agent) -> Error {
    agent_err_with(
        "landing_queued",
        format!(
            "{}'s work waits to land in workspace {}; try again once it has, or cancel it with `agentvc workspace cancel {}`",
            a.id,
            a.workspace_name,
            a.landed.as_ref().map(|l| l.request_id.as_str()).unwrap_or("REQUEST")
        ),
        json!({ "request_id": a.landed.as_ref().map(|l| l.request_id.clone()) }),
    )
}

/// A landing that waited in the workspace's edit queue: once the request
/// ran, record how it went. A failed or cancelled one puts the agent back
/// to how it was, with its worktree and the reason (#203).
fn settle_landing(dir: &Path, a: Agent, here: &Window) -> Agent {
    let Some(l) = a.landed.clone() else { return a };
    // `landed` with a queued outcome: a record from before `landing`.
    let waiting = a.state == AgentState::Landing
        || (a.state == AgentState::Landed && l.outcome == RequestStatus::Queued);
    if !waiting {
        return a;
    }
    let Ok(w) = agent_window(here.path(), &a) else {
        return a;
    };
    let Some(git_dir) = workspace::find_local(&w, &a.workspace)
        .ok()
        .and_then(|ws| Window::open(&ws.path).ok())
        .map(|ws| ws.git_dir)
    else {
        return a;
    };
    let Some(req) = workspace::requests(&git_dir)
        .into_iter()
        .find(|r| r.id == l.request_id)
    else {
        return a;
    };
    match req.status {
        RequestStatus::Queued => a,
        RequestStatus::Applied => {
            let parts = if a.mode == Mode::Resolve {
                vec![a.branch.clone()]
            } else {
                parts_of(&a)
            };
            complete_landing(&w, dir, &a, &parts, l).unwrap_or(a)
        }
        RequestStatus::Failed | RequestStatus::Cancelled => {
            let why = req.reason.clone().unwrap_or_else(|| {
                if req.status == RequestStatus::Cancelled {
                    "the queued landing was cancelled".into()
                } else {
                    "the workspace did not apply it".into()
                }
            });
            let head = l
                .head
                .clone()
                .or_else(|| a.stack.last().cloned())
                .unwrap_or_else(|| a.branch.clone());
            reattach_worktree(&w, &a, &head);
            add_step(dir, "line", &format!("Did not land: {why}"));
            update(dir, |a| {
                a.state = l.from.filter(|s| s.is_done()).unwrap_or(AgentState::Ready);
                a.landed = None;
                a.land_error = Some(why.clone());
                Ok(())
            })
            .unwrap_or(a)
        }
    }
}

/// Check `branch` out again in the agent's worktree, detached for a
/// landing that did not happen; a worktree that is gone is added back.
fn reattach_worktree(w: &Window, a: &Agent, branch: &str) {
    if a.worktree.is_dir() {
        let _ = git_in(&a.worktree).git(&["checkout", "--quiet", branch], None);
    } else {
        restore_worktree(w, a, branch);
    }
}

/// Check `branch` out in the agent's worktree again after a landing that
/// changed nothing failed.
fn restore_worktree(w: &Window, a: &Agent, branch: &str) {
    if a.worktree.exists() {
        return;
    }
    let wt = a.worktree.to_string_lossy().into_owned();
    if w.repo
        .git(&["worktree", "add", "--quiet", &wt, branch], None)
        .is_ok()
    {
        if let Ok(g) = git_in(&a.worktree).git(&["rev-parse", "--absolute-git-dir"], None) {
            let _ = fs::write(Path::new(&g).join(AGENT_MARKER), &a.id);
        }
    }
}

/// Where an agent's workspace lives on this machine, to run stack edits
/// from once its worktree is gone.
fn home_of(a: &Agent, fallback: &Path) -> PathBuf {
    match &a.setup_from {
        Some(p) if p.is_dir() => p.clone(),
        _ if a.worktree.is_dir() => a.worktree.clone(),
        _ => fallback.to_path_buf(),
    }
}

/// Auto-land: put a finished agent's work on the stack by itself. A
/// landing that can't happen (the branch moved, nothing changed) leaves the
/// agent ready for review with the reason.
/// Land a finished agent the way auto-land does: what keeps it from landing
/// is noted on it, for the person.
pub(crate) fn land_finished(cwd: &Path, id: &str) -> Result<Agent> {
    let dir = agent_dir(cwd, id)?;
    auto_land(&dir, &read_agent(&dir)?, cwd)
}

/// Note that a verifier looks at a finished swarm agent's work, or no longer.
pub(crate) fn set_checking(cwd: &Path, id: &str, on: bool) -> Result<()> {
    let dir = agent_dir(cwd, id)?;
    let is = |a: &Agent| a.swarm.as_ref().is_some_and(|l| l.checking);
    if is(&read_agent(&dir)?) != on {
        update(&dir, |a| {
            if let Some(l) = &mut a.swarm {
                l.checking = on;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Whether agents of the workspace at `cwd` land by themselves.
pub(crate) fn lands_by_itself(cwd: &Path) -> Result<bool> {
    let s = settings(cwd, None)?;
    let set = s.settings.over(&s.defaults).auto_land;
    Ok(set.unwrap_or(DEFAULT_AUTO_LAND))
}

/// The runner and model agents of the workspace at `cwd` start with.
pub(crate) fn runs_with(cwd: &Path) -> Result<(String, Option<String>)> {
    let s = settings(cwd, None)?;
    let eff = s.settings.over(&s.defaults);
    Ok((eff.runner.unwrap_or_else(|| "claude".into()), eff.model))
}

fn auto_land(dir: &Path, a: &Agent, fallback: &Path) -> Result<Agent> {
    let cwd = home_of(a, fallback);
    match land_as(&cwd, &a.id, true) {
        Ok((landed, _)) => {
            if let (true, Some(l)) = (a.reviewer.is_some(), &landed.landed) {
                use crate::comments::Target;
                let to = Target::branch(&a.workspace, &l.branch);
                let _ = crate::comments::follow_landing(&cwd, &Target::agent(&a.id), &to);
            }
            Ok(landed)
        }
        Err(e) if e.code() == "nothing_to_land" => read_agent(dir),
        Err(e) => {
            let why = e.to_string();
            add_step(dir, "line", &format!("Did not land by itself: {why}"));
            update(dir, |a| {
                a.land_error = Some(why);
                Ok(())
            })
        }
    }
}

/// A landed agent takes a follow-up: it gets a new worktree at the branch
/// its work landed on, and its next result lands as a new version of that
/// branch.
fn reopen(cwd: &Path, dir: &Path, a: &Agent) -> Result<()> {
    let l = a
        .landed
        .as_ref()
        .ok_or_else(|| agent_err("agent_closed", format!("{} is closed", a.id)))?;
    if l.outcome != RequestStatus::Applied {
        return Err(landing_queued(a));
    }
    let w = agent_window(cwd, a)?;
    let tip = w.branch_tip(&l.branch).ok_or_else(|| {
        agent_err_with(
            "no_branch",
            format!(
                "{} is gone (merged or deleted); start a new agent",
                l.branch
            ),
            json!({ "branch": l.branch }),
        )
    })?;
    if !w.tracks(&l.branch) {
        return Err(agent_err_with(
            "not_in_stack",
            format!(
                "{} is no longer in workspace {}'s stack",
                l.branch, a.workspace_name
            ),
            json!({ "branch": l.branch }),
        ));
    }
    let base = format!("agentvc/{}", a.id);
    let mut branch = base.clone();
    let mut k = 2;
    while w.branch_tip(&branch).is_some() {
        branch = format!("{base}-{k}");
        k += 1;
    }
    if a.worktree.exists() {
        remove_worktree(&w, a);
    }
    // Its worker checks the branch out again (see [`prepare_worktree`]).
    w.repo.git(&["branch", "--no-track", &branch, &tip], None)?;
    let on = l.branch.clone();
    update(dir, |a| {
        a.start = StartPoint {
            branch: on.clone(),
            commit: tip.clone(),
            trunk: false,
        };
        a.mode = Mode::Revise;
        a.branch = branch.clone();
        a.stack = Vec::new();
        a.landed = None;
        a.land_error = None;
        a.tests = None;
        a.result = None;
        Ok(())
    })?;
    add_step(dir, "line", &format!("Working on {on} again"));
    Ok(())
}

/// Throw the agent's work away: stop it, remove its worktree and branch.
pub fn discard(cwd: &Path, id: &str) -> Result<Agent> {
    let dir = agent_dir(cwd, id)?;
    let a = settle_landing(&dir, read_agent(&dir)?, &Window::open(cwd)?);
    if a.state == AgentState::Landed {
        return Err(agent_err("agent_closed", format!("{id} already landed")));
    }
    if a.state == AgentState::Landing {
        return Err(landing_queued(&a));
    }
    if a.state.is_active() {
        let _ = stop(cwd, id);
    }
    let w = agent_window(cwd, &a)?;
    let parts = parts_of(&a);
    remove_worktree(&w, &a);
    let _ = w.repo.git(&["branch", "-D", &a.branch], None);
    for p in parts.iter().filter(|p| **p != a.branch) {
        let _ = w.repo.git(&["branch", "-D", p], None);
    }
    update(&dir, |a| {
        a.state = AgentState::Discarded;
        a.stop_requested = true;
        a.question = None;
        Ok(())
    })
}

fn state_word(s: AgentState) -> &'static str {
    match s {
        AgentState::Queued => "queued",
        AgentState::Running => "running",
        AgentState::Asking => "asking",
        AgentState::NeedsApproval => "waiting for approval",
        AgentState::Ready => "ready",
        AgentState::TestsFailing => "failing tests",
        AgentState::Failed => "failed",
        AgentState::Stopped => "stopped",
        AgentState::Landing => "landing",
        AgentState::Landed => "landed",
        AgentState::Discarded => "discarded",
    }
}

// ---- the worker --------------------------------------------------------------

/// One line describing a tool call, e.g. `Edit src/lib.rs`.
fn step_of_tool(name: &str, input: &Value) -> String {
    let field = [
        "file_path",
        "command",
        "pattern",
        "path",
        "url",
        "description",
        "query",
    ]
    .iter()
    .find_map(|k| input.get(*k).and_then(Value::as_str));
    let mut s = match field {
        Some(f) => format!("{name} {}", f.lines().next().unwrap_or("")),
        None => name.to_string(),
    };
    if s.chars().count() > 160 {
        s = s.chars().take(160).collect::<String>() + "…";
    }
    s
}

fn first_line(s: &str) -> String {
    let l = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if l.chars().count() > 160 {
        l.chars().take(160).collect::<String>() + "…"
    } else {
        l.to_string()
    }
}

/// The reply an agent working in `dir` is writing now, if any.
pub fn live_text(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(LIVE))
        .ok()
        .filter(|t| !t.trim().is_empty())
}

/// What a turn's output stream has shown so far.
#[derive(Default)]
struct Stream {
    /// The text block streaming in now.
    live: String,
    written: Option<Instant>,
    dirty: bool,
    /// The last reply put in the conversation this turn: the final result
    /// repeats it.
    last_said: Option<String>,
}

impl Stream {
    fn flush(&mut self, dir: &Path, force: bool) {
        if !self.dirty || (!force && self.written.is_some_and(|t| t.elapsed() < LIVE_EVERY)) {
            return;
        }
        let path = dir.join(LIVE);
        let tmp = dir.join(format!("{LIVE}.tmp"));
        if fs::write(&tmp, &self.live).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
        self.written = Some(Instant::now());
        self.dirty = false;
    }

    fn clear(&mut self, dir: &Path) {
        self.live.clear();
        self.dirty = true;
        self.flush(dir, true);
    }
}

/// Apply one line of Claude Code's `stream-json` output to the record.
/// Each text the agent writes joins the conversation as it finishes; with
/// `--include-partial-messages` it also streams into [`LIVE`] as it is
/// written, so the UI shows it word by word, like Claude Code does.
fn on_stream_line(dir: &Path, line: &str, st: &mut Stream) {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    match v.get("type").and_then(Value::as_str) {
        Some("stream_event") => {
            let Some(e) = v.get("event") else { return };
            match e.get("type").and_then(Value::as_str) {
                Some("content_block_start") => {
                    if e.pointer("/content_block/type").and_then(Value::as_str) == Some("text") {
                        st.live.clear();
                        st.dirty = true;
                    }
                }
                Some("content_block_delta") => {
                    if let Some(t) = e
                        .pointer("/delta/text")
                        .and_then(Value::as_str)
                        .filter(|_| {
                            e.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                        })
                    {
                        st.live.push_str(t);
                        st.dirty = true;
                        st.flush(dir, false);
                    }
                }
                Some("content_block_stop") | Some("message_stop") => st.flush(dir, true),
                _ => {}
            }
        }
        Some("user") => {
            // Tool results: what each command printed, what a file read held.
            let content = v
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for c in content {
                if c.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let text = match c.get("content") {
                    Some(Value::String(t)) => t.clone(),
                    Some(Value::Array(parts)) => parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                write_step(
                    dir,
                    Step {
                        at: now(),
                        kind: "output".into(),
                        text: cut_middle(&text, STEP_KEEP).0,
                        id: c
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        tool: None,
                        input: None,
                        error: c.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                        cut: false,
                    },
                );
            }
        }
        Some("system") => {
            if let Some(sid) = v.get("session_id").and_then(Value::as_str) {
                let sid = sid.to_string();
                let mode = v
                    .get("permissionMode")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let _ = update(dir, |a| {
                    a.session_id = Some(sid);
                    if mode.is_some() {
                        a.claude_mode = mode;
                    }
                    Ok(())
                });
            }
        }
        Some("assistant") => {
            let content = v
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // A subagent's messages are its own business, not the reply.
            let own = v.get("parent_tool_use_id").is_none_or(Value::is_null);
            for c in content {
                if c.get("type").and_then(Value::as_str) == Some("thinking") {
                    // Its thinking, as far as the model shows it (often only
                    // that it thought): the conversation shows "Thought Ns".
                    if own {
                        let t = c.get("thinking").and_then(Value::as_str).unwrap_or("");
                        add_step(dir, "thinking", &cut_middle(t.trim(), 8 * 1024).0);
                    }
                    continue;
                }
                let (kind, text) = match c.get("type").and_then(Value::as_str) {
                    Some("text") => (
                        "text",
                        c.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    ),
                    Some("tool_use") => (
                        "tool",
                        step_of_tool(
                            c.get("name").and_then(Value::as_str).unwrap_or("tool"),
                            c.get("input").unwrap_or(&Value::Null),
                        ),
                    ),
                    _ => continue,
                };
                if text.trim().is_empty() {
                    continue;
                }
                if kind == "tool" {
                    // The whole call, so a person can see the full command
                    // and what it touched.
                    let mut input = c.get("input").cloned();
                    if let Some(i) = input.as_mut() {
                        cut_strings(i, STEP_KEEP);
                    }
                    write_step(
                        dir,
                        Step {
                            at: now(),
                            kind: "tool".into(),
                            text: text.clone(),
                            id: c.get("id").and_then(Value::as_str).map(str::to_string),
                            tool: c.get("name").and_then(Value::as_str).map(str::to_string),
                            input,
                            error: false,
                            cut: false,
                        },
                    );
                } else {
                    add_step(dir, kind, &text);
                }
                let step = first_line(&text);
                let said = (kind == "text" && own).then(|| text.trim().to_string());
                let _ = update(dir, |a| {
                    a.last_step = Some(step);
                    if let Some(t) = &said {
                        a.messages.push(Message {
                            from: "agent".into(),
                            text: t.clone(),
                            at: now(),
                            answer: false,
                        });
                    }
                    Ok(())
                });
                if said.is_some() {
                    st.last_said = said;
                    st.clear(dir);
                }
            }
        }
        Some("result") => {
            let cost = v
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let turns = v.get("num_turns").and_then(Value::as_u64).unwrap_or(0);
            let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let text = v
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !text.is_empty() {
                add_step(dir, "result", &text);
            }
            // Usually the last text it wrote, already in the conversation.
            let repeat = st.last_said.as_deref() == Some(text.trim());
            let _ = update(dir, |a| {
                a.cost_usd += cost;
                a.turns += turns;
                if !text.trim().is_empty() && !repeat {
                    a.messages.push(Message {
                        from: "agent".into(),
                        text: text.trim().to_string(),
                        at: now(),
                        answer: false,
                    });
                }
                if is_error {
                    a.error = Some(first_line(&text));
                }
                Ok(())
            });
            st.clear(dir);
        }
        _ => {}
    }
}

/// The Codex CLI, non-interactive. `AGENTVC_CODEX` names another program.
const CODEX: &str = r#"exec "${AGENTVC_CODEX:-codex}" exec --full-auto ${AGENTVC_AGENT_MODEL:+-m "$AGENTVC_AGENT_MODEL"} ${AGENTVC_AGENT_EFFORT:+-c "model_reasoning_effort=\"$AGENTVC_AGENT_EFFORT\""} "$AGENTVC_AGENT_PROMPT""#;
/// The Cursor CLI in print mode. `AGENTVC_CURSOR` names another program.
const CURSOR: &str = r#"exec "${AGENTVC_CURSOR:-cursor-agent}" -p --force --output-format text ${AGENTVC_AGENT_MODEL:+--model "$AGENTVC_AGENT_MODEL"} "$AGENTVC_AGENT_PROMPT""#;

/// The command line for one turn of the agent.
fn turn_command(a: &Agent, dir: &Path, exe: &Path, prompt: &str) -> Command {
    let mut cmd = match a.runner.as_str() {
        "command" | "codex" | "cursor" => {
            let script = match a.runner.as_str() {
                "codex" => CODEX,
                "cursor" => CURSOR,
                _ => a.command.as_deref().unwrap_or("true"),
            };
            let mut c = Command::new("sh");
            c.arg("-c").arg(script);
            // The same program the model menu asked (#tool_path).
            if let Some((key, _)) = crate::tool_path::tool_names(&a.runner) {
                if let Some(p) = crate::tool_path::resolve_tool(&a.runner) {
                    c.env(key, p);
                }
            }
            // These take no system prompt; a plain command gets what was
            // asked and nothing else.
            let prompt = match &a.swarm {
                Some(l) if a.runner != "command" => {
                    format!("{}\n\n{prompt}", crate::swarm_run::briefing(l, false))
                }
                _ => prompt.to_string(),
            };
            let prompt = match ports_note(a) {
                Some(n) if a.runner != "command" => format!("{prompt}\n\n({n})"),
                _ => prompt,
            };
            c.env("AGENTVC_AGENT_PROMPT", prompt)
                .env("AGENTVC_AGENT_MODEL", a.model.as_deref().unwrap_or(""))
                .env("AGENTVC_AGENT_EFFORT", a.effort.as_deref().unwrap_or(""))
                .env("AGENTVC_BIN", exe);
            c
        }
        _ => {
            // Found where the model menu looks too: on `PATH` or in the usual
            // install folders.
            let program = crate::tool_path::resolve_tool("claude").unwrap_or_else(|| {
                PathBuf::from(std::env::var(ENV_CLAUDE).unwrap_or_else(|_| "claude".into()))
            });
            // The person's own setup for the workspace's checkout (#162):
            // its local settings and MCP servers, plus agentvc's guard rails.
            let setup = a
                .setup_from
                .as_deref()
                .map(crate::agent_setup::read)
                .unwrap_or_default();
            let mut servers = setup.mcp_servers_arg().clone();
            servers.insert(
                "agentvc".into(),
                json!({
                    "type": "stdio",
                    "command": exe,
                    "args": ["mcp"],
                    "env": { ENV_DIR: dir },
                }),
            );
            let mcp = json!({ "mcpServers": servers });
            let mut c = Command::new(program);
            c.arg("-p")
                .arg(prompt)
                .args(["--output-format", "stream-json", "--verbose"])
                // Stream the reply as it is written (see [`on_stream_line`]).
                .arg("--include-partial-messages")
                .args([
                    "--permission-mode",
                    claude_permission_mode(a.permissions.as_deref()),
                ])
                .arg("--settings")
                .arg(setup.settings_arg(exe, a.sandbox).to_string())
                .arg("--mcp-config")
                .arg(mcp.to_string())
                .args(["--permission-prompt-tool", "mcp__agentvc__approve"])
                .args([
                    "--allowedTools",
                    "mcp__agentvc__ask_human,mcp__agentvc__commit_review,mcp__agentvc__squash_branch,mcp__agentvc__fold_branch,mcp__agentvc__swarm_read,mcp__agentvc__swarm_post,mcp__agentvc__swarm_add,mcp__agentvc__swarm_verdict",
                ])
                .arg("--append-system-prompt")
                .arg(system_prompt(a));
            if let Some(s) = &a.session_id {
                c.arg("--resume").arg(s);
            }
            if let Some(m) = &a.model {
                c.arg("--model").arg(m);
            }
            if let Some(e) = &a.effort {
                c.arg("--effort").arg(e);
            }
            c
        }
    };
    if let Some(tools) = &a.build_lock {
        // The agent's own builds take the space's build lock too: shims for
        // its build tools go first on its PATH.
        let shims = dir.join("bin");
        if crate::buildlock::write_shims(&shims, exe, tools).is_ok_and(|m| !m.is_empty()) {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut dirs = vec![shims.clone()];
            dirs.extend(std::env::split_paths(&path).filter(|p| *p != shims));
            if let Ok(p) = std::env::join_paths(dirs) {
                cmd.env("PATH", p).env(crate::buildlock::ENV_SHIMS, &shims);
            }
        }
        cmd.env(crate::agent_setup::ENV_BUILD_TOOLS, tools.join(","));
    }
    agent_env(&mut cmd, a);
    cmd.current_dir(&a.worktree)
        .env(ENV_DIR, dir)
        .env("AGENTVC_AGENT", &a.id)
        .env("AGENTVC_BIN", exe)
        .env(crate::agent_setup::ENV_WORKTREE, &a.worktree)
        // `ask_human` waits for a person, which can take hours.
        .env("MCP_TOOL_TIMEOUT", "86400000")
        .env_remove("CLAUDECODE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// Commit what the agent left in its worktree.
fn commit_work(a: &Agent) -> Result<Option<String>> {
    let g = git_in(&a.worktree);
    g.git(&["add", "-A"], None)?;
    if g.git(&["diff", "--cached", "--quiet"], None).is_ok() {
        return Ok(None);
    }
    let msg = work_message(a);
    let have_identity = g
        .git(&["config", "user.email"], None)
        .is_ok_and(|e| !e.is_empty());
    if have_identity {
        g.git(&["commit", "--quiet", "--no-verify", "-F", "-"], Some(&msg))?;
    } else {
        g.git_env(
            &["commit", "--quiet", "--no-verify", "-F", "-"],
            Some(&msg),
            &[
                ("GIT_AUTHOR_NAME", "agentvc agent"),
                ("GIT_AUTHOR_EMAIL", "agent@agentvc.invalid"),
                ("GIT_COMMITTER_NAME", "agentvc agent"),
                ("GIT_COMMITTER_EMAIL", "agent@agentvc.invalid"),
            ],
        )?;
    }
    Ok(g.rev("HEAD"))
}

/// The subject of a turn's commit: what the person last asked for. Answers to
/// the agent's questions and approvals belong to the ask they came in, and a
/// review is named after its first comment.
fn work_subject(a: &Agent) -> String {
    let asked = a
        .messages
        .iter()
        .filter(|m| m.from == "you" && !m.answer && !m.text.trim().is_empty())
        .map(|m| m.text.trim())
        .next_back()
        .filter(|t| *t != a.prompt.trim());
    let subject = match asked {
        Some(t) => title_of(&crate::comments::review_subject(t).unwrap_or_else(|| t.to_string())),
        None => String::new(),
    };
    if subject.is_empty() {
        a.title.clone()
    } else {
        subject
    }
}

/// The message for a turn's commit: what was asked ([`work_subject`]), then
/// the report the agent ended the turn with, so a branch's commits say what
/// each turn did instead of repeating the first prompt.
fn work_message(a: &Agent) -> String {
    let turns = crate::prdesc::turns_of(a);
    let turn = turns.last().cloned().unwrap_or_default();
    let subject = work_subject(a);
    let mut body = match &turn.report {
        Some(r) => r.clone(),
        None => turn.asked.clone(),
    };
    if body.len() > 4000 {
        let mut end = 4000;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
        body.push_str("\n…");
    }
    format!("{subject}\n\n{}\n\nAgent: {}", body.trim(), a.id)
}

fn result_of(a: &Agent) -> AgentResult {
    changes_of(a, false)
}

/// What the agent changed since it started: up to its committed `HEAD`, or
/// with `live`, in its worktree as it is now (new files included).
fn changes_of(a: &Agent, live: bool) -> AgentResult {
    let g = git_in(&a.worktree);
    let head = g.rev("HEAD");
    let mut r = AgentResult {
        commit: head.clone().filter(|h| *h != a.start.commit),
        ..Default::default()
    };
    let tip = (!live).then_some("HEAD");
    let mut seen = std::collections::HashSet::new();
    for f in crate::workspace::changed_files(&g, &a.start.commit, tip).unwrap_or_default() {
        use crate::snapshot::ChangeKind;
        // A file in conflict is listed twice: unmerged, and as it is now.
        if !seen.insert(f.path.clone()) {
            continue;
        }
        let (insertions, deletions) = (f.insertions.unwrap_or(0), f.deletions.unwrap_or(0));
        r.files += 1;
        r.insertions += insertions;
        r.deletions += deletions;
        r.paths.push(f.path.clone());
        r.changes.push(FileKind {
            path: f.path,
            kind: match f.kind {
                ChangeKind::Added => "added",
                ChangeKind::Removed => "removed",
                _ => "modified",
            }
            .into(),
            insertions,
            deletions,
            change: (!live).then_some(f.change),
        });
    }
    if live {
        if let Ok(out) = g.git_raw(&["ls-files", "--others", "--exclude-standard", "-z"]) {
            for p in out.split('\0').filter(|l| !l.is_empty()) {
                let lines = fs::read(a.worktree.join(p))
                    .map(|b| b.iter().filter(|c| **c == b'\n').count())
                    .unwrap_or(0);
                r.files += 1;
                r.insertions += lines;
                r.paths.push(p.to_string());
                r.changes.push(FileKind {
                    path: p.to_string(),
                    kind: "added".into(),
                    insertions: lines,
                    deletions: 0,
                    change: None,
                });
            }
        }
    }
    r
}

/// The branches in the agent's worktree that hold its commits, bottom
/// first: each one's tip is past the start commit and under `HEAD`. Empty
/// when that is only the agent's own branch (or nothing yet).
fn stack_of(a: &Agent) -> Vec<String> {
    let g = git_in(&a.worktree);
    let Some(head) = g.rev("HEAD") else {
        return Vec::new();
    };
    let on = g
        .git(&["symbolic-ref", "--short", "-q", "HEAD"], None)
        .ok()
        .filter(|b| !b.is_empty());
    let Ok(out) = g.git(
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "--contains",
            &a.start.commit,
            "--merged",
            &head,
            "refs/heads",
        ],
        None,
    ) else {
        return Vec::new();
    };
    // (commits past the start, preferred, name) per tip.
    let mut by_tip: std::collections::BTreeMap<String, (usize, u8, String)> = Default::default();
    for l in out.lines() {
        let Some((name, tip)) = l.split_once(' ') else {
            continue;
        };
        if tip == a.start.commit || name == a.start.branch {
            continue;
        }
        let depth = g
            .git(
                &["rev-list", "--count", &format!("{}..{tip}", a.start.commit)],
                None,
            )
            .ok()
            .and_then(|n| n.trim().parse::<usize>().ok())
            .unwrap_or(0);
        // Two names on one commit: the checked-out one, then the agent's own.
        let rank = if on.as_deref() == Some(name) {
            0
        } else if name == a.branch {
            1
        } else {
            2
        };
        let e = by_tip
            .entry(tip.to_string())
            .or_insert((depth, rank, name.to_string()));
        if rank < e.1 {
            *e = (depth, rank, name.to_string());
        }
    }
    let mut parts: Vec<(usize, String)> = by_tip.into_values().map(|(d, _, n)| (d, n)).collect();
    parts.sort();
    let names: Vec<String> = parts.into_iter().map(|(_, n)| n).collect();
    if names.len() == 1 && names[0] == a.branch {
        return Vec::new();
    }
    names
}

/// The branches to land, bottom first: [`Agent::stack`], or its own branch.
fn parts_of(a: &Agent) -> Vec<String> {
    let s = if a.worktree.is_dir() {
        stack_of(a)
    } else {
        a.stack.clone()
    };
    if s.is_empty() {
        vec![a.branch.clone()]
    } else {
        s
    }
}

/// What [`commit_review`] made.
#[derive(Clone, Debug, Serialize)]
pub struct Review {
    /// The branch now holding the review.
    pub branch: String,
    pub commit: String,
    /// Every review so far, bottom first.
    pub stack: Vec<String>,
}

/// Inside an agent: commit what it changed since its last review as one
/// review on a new branch `name`, stacked on the last one, and keep working
/// on top of it. `agentvc agent commit`, the MCP tool `commit_review`.
pub fn commit_review(name: &str, message: &str) -> Result<Review> {
    commit_review_in(&own_dir()?, name, message)
}

fn commit_review_in(dir: &Path, name: &str, message: &str) -> Result<Review> {
    let a = read_agent(dir)?;
    let message = message.trim();
    if message.is_empty() {
        return Err(agent_err("message_required", "say what this review does"));
    }
    let branch = slug(name);
    if branch.is_empty() {
        return Err(agent_err(
            "bad_branch",
            format!("{name:?} is not a branch name"),
        ));
    }
    let g = git_in(&a.worktree);
    if g.rev(&format!("refs/heads/{branch}")).is_some() {
        return Err(agent_err_with(
            "branch_exists",
            format!("there is already a branch {branch}; pick another name"),
            json!({ "branch": branch }),
        ));
    }
    g.git(&["add", "-A"], None)?;
    if g.git(&["diff", "--cached", "--quiet"], None).is_ok() {
        return Err(agent_err(
            "nothing_to_commit",
            "nothing changed since the last review; change the code first",
        ));
    }
    g.git(&["checkout", "--quiet", "-b", &branch], None)?;
    let msg = format!("{message}\n\nAgent: {}", a.id);
    let have_identity = g
        .git(&["config", "user.email"], None)
        .is_ok_and(|e| !e.is_empty());
    if have_identity {
        g.git(&["commit", "--quiet", "--no-verify", "-F", "-"], Some(&msg))?;
    } else {
        g.git_env(
            &["commit", "--quiet", "--no-verify", "-F", "-"],
            Some(&msg),
            &[
                ("GIT_AUTHOR_NAME", "agentvc agent"),
                ("GIT_AUTHOR_EMAIL", "agent@agentvc.invalid"),
                ("GIT_COMMITTER_NAME", "agentvc agent"),
                ("GIT_COMMITTER_EMAIL", "agent@agentvc.invalid"),
            ],
        )?;
    }
    let commit = g.rev("HEAD").unwrap_or_default();
    let stack = stack_of(&a);
    let a = update(dir, |r| {
        r.stack = stack.clone();
        Ok(())
    })?;
    add_step(
        dir,
        "result",
        &format!("Committed review {} on {branch}", a.stack.len().max(1)),
    );
    Ok(Review {
        branch,
        commit,
        stack,
    })
}

/// A history edit an agent makes right on its workspace's stack.
#[derive(Clone, Debug)]
pub enum StackEdit {
    /// Squash a branch's commits into one; with `message`, that is its
    /// message (on a one-commit branch: reword it).
    Squash {
        branch: Option<String>,
        message: Option<String>,
    },
    /// Fold a branch into its parent: their two PRs become one.
    Fold { branch: Option<String> },
}

/// Inside an agent: squash, reword or fold branches of its workspace's
/// stack right away (`agentvc agent squash` / `agentvc agent fold`, the MCP
/// tools `squash_branch` and `fold_branch`), the way `agentvc stack squash`
/// and `stack fold` would in the workspace. The branch defaults to the one
/// the agent started from. When that branch moved and the agent has
/// committed nothing yet, its worktree follows, so what it changes next
/// sits on the new history and nothing is left to land when it changes
/// nothing else.
pub fn edit_stack(edit: StackEdit) -> Result<Value> {
    edit_stack_in(&own_dir()?, edit)
}

fn edit_stack_in(dir: &Path, edit: StackEdit) -> Result<Value> {
    let a = read_agent(dir)?;
    if a.mode == Mode::Resolve {
        return Err(agent_err(
            "bad_mode",
            "a conflict resolution can't edit the stack; resolve the conflict only",
        ));
    }
    let named = match &edit {
        StackEdit::Squash { branch, .. } | StackEdit::Fold { branch } => branch.clone(),
    };
    let branch = match named
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
    {
        Some(b) => b,
        None if a.start.trunk => {
            return Err(agent_err(
                "branch_required",
                format!(
                    "you started on the trunk ({}); name the branch of the stack to edit",
                    a.start.branch
                ),
            ))
        }
        None => a.start.branch.clone(),
    };
    let op = match &edit {
        StackEdit::Squash { message, .. } => Op::Squash {
            branch: branch.clone(),
            message: message
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string),
        },
        StackEdit::Fold { .. } => Op::Fold {
            branch: branch.clone(),
        },
    };
    let label = op.label();
    let cwd = home_of(&a, &a.worktree);
    let out = workspace::edit_full(
        &cwd,
        &a.workspace,
        op,
        Some(&format!("agent:{}", a.id)),
        false,
        workspace::OnConflict::Resolve,
    )?;
    if out.outcome == RequestStatus::Queued {
        add_step(
            dir,
            "line",
            &format!(
                "Stack edit waits: {label} ({})",
                out.reason.clone().unwrap_or_default()
            ),
        );
        return Ok(json!({ "edit": label, "outcome": out }));
    }
    // Where the agent stands now: a folded start branch went into its parent.
    let w = agent_window(&cwd, &a)?;
    let mut start_branch = a.start.branch.clone();
    if let (StackEdit::Fold { .. }, Some(r)) = (&edit, &out.result) {
        if branch == start_branch {
            if let Some(into) = r.get("into").and_then(Value::as_str) {
                start_branch = into.to_string();
            }
        }
    }
    let new_tip = if a.start.trunk {
        Some(a.start.commit.clone())
    } else {
        w.branch_tip(&start_branch)
    };
    let mut followed = false;
    let mut note = None;
    if let Some(tip) = new_tip.as_ref().filter(|t| **t != a.start.commit) {
        let g = git_in(&a.worktree);
        let head = a.worktree.is_dir().then(|| g.rev("HEAD")).flatten();
        match head {
            // Nothing committed yet: follow the new history, keeping edits.
            Some(h) if h == a.start.commit => {
                if g.git(&["reset", "--keep", "--quiet", tip], None).is_ok() {
                    followed = true;
                } else {
                    note = Some(format!(
                        "your uncommitted changes clash with the new {start_branch}; your worktree stays on the old one"
                    ));
                }
            }
            // Not checked out yet (the worker makes it): move the branch.
            None if w.branch_tip(&a.branch).as_deref() == Some(a.start.commit.as_str()) => {
                followed = w
                    .repo
                    .git(&["branch", "-f", "--no-track", &a.branch, tip], None)
                    .is_ok();
            }
            _ => {
                note = Some(format!(
                    "you already committed on top of the old {start_branch}; your commits stay there"
                ));
            }
        }
    }
    let a = update(dir, |r| {
        r.stack_edits.push(label.clone());
        // Its start branch was folded away: it starts from the parent now.
        r.start.branch = start_branch.clone();
        if followed {
            if let Some(t) = &new_tip {
                r.start.commit = t.clone();
            }
        }
        Ok(())
    })?;
    add_step(dir, "result", &format!("Edited the stack: {label}"));
    Ok(json!({
        "edit": label,
        "outcome": out,
        "start": a.start,
        "worktree_followed": followed,
        "note": note,
    }))
}

/// Ports of its own for the agent in `dir`, so that its app and tests don't
/// meet another agent's: the first free block no other agent here holds.
fn give_ports(dir: &Path, common: &Path) -> Result<()> {
    let _lock = lock_record(common)?;
    if read_agent(dir)?.port.is_some() {
        return Ok(());
    }
    let taken: Vec<u16> = fs::read_dir(common)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| read_agent(&e.path()).ok())
                .filter(|o| o.worktree.is_dir())
                .filter_map(|o| o.port)
                .collect()
        })
        .unwrap_or_default();
    let free = |first: u16| {
        !taken.contains(&first)
            && (first..first + PORTS).all(|p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
    };
    // Agents of other repos start looking elsewhere in the range.
    let blocks = (PORT_RANGE.end - PORT_RANGE.start) / PORTS;
    let at = (dir_hash(dir) % u64::from(blocks)) as u16;
    let port = (0..blocks)
        .map(|i| PORT_RANGE.start + (at + i) % blocks * PORTS)
        .find(|p| free(*p));
    update(dir, |a| {
        a.port = port;
        Ok(())
    })
    .map(|_| ())
}

/// What every command run for the agent finds in its environment.
fn agent_env(cmd: &mut Command, a: &Agent) {
    if let Some(p) = a.port {
        cmd.env(ENV_PORT, p.to_string());
    }
    if let Some(from) = &a.setup_from {
        cmd.env(ENV_WORKSPACE_DIR, from);
    }
}

/// Run the setup command in the agent's fresh worktree, once. `Some`: the
/// agent does not go on (it failed, or was stopped or closed meanwhile).
fn set_up(dir: &Path, a: &Agent, began: i64) -> Result<Option<Agent>> {
    let due = dir.join(SETUP_DUE);
    let Some(command) = a.setup.as_deref().filter(|_| due.exists()) else {
        return Ok(None);
    };
    loop {
        update(dir, |a| {
            a.last_step = Some(format!("{SETTING_UP}{command}"));
            Ok(())
        })?;
        let r = run_shell(dir, a, "setup", command);
        let mut again = false;
        let cur = update(dir, |a| {
            a.child_pid = None;
            // A message sent "now" interrupted it: it still has to run, and
            // the message is in the first turn anyway.
            again = a.steer && !r.passed && !a.stop_requested && !a.state.is_closed();
            a.steer = false;
            Ok(())
        })?;
        if again {
            continue;
        }
        if r.passed {
            let _ = fs::remove_file(&due);
            add_step(
                dir,
                "line",
                &format!(
                    "Set up with {command} in {:.1}s",
                    r.duration_ms as f64 / 1000.0
                ),
            );
            if !cur.stop_requested && !cur.state.is_closed() {
                return Ok(None);
            }
        }
        let stopped = cur.stop_requested;
        if !r.passed && !stopped {
            add_step(
                dir,
                "line",
                &format!("Setup failed: {command}\n{}", r.tail.join("\n")),
            );
        }
        return update(dir, |a| {
            a.worker_pid = None;
            a.turn_started_at = None;
            if a.state.is_closed() {
                return Ok(());
            }
            a.seconds += now() - began;
            a.finished_at = Some(now());
            a.stop_requested = false;
            a.pending_reply = None;
            if stopped {
                a.state = AgentState::Stopped;
                return Ok(());
            }
            a.state = AgentState::Failed;
            a.error = Some(format!(
                "setup failed: {command} {}{}",
                r.exit_code
                    .map_or("was killed".into(), |c| format!("exited with {c}")),
                r.tail
                    .iter()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| format!(": {}", first_line(l)))
                    .unwrap_or_default()
            ));
            Ok(())
        })
        .map(Some);
    }
}

/// Have the agent's reviewer look at what it committed. `None`: it has no
/// reviewer, changed nothing, or was stopped or written to meanwhile.
fn review_work(dir: &Path) -> Result<Option<Result<crate::reviewer::Reviewed>>> {
    let a = read_agent(dir)?;
    let Some(by) = a.reviewer.clone() else {
        return Ok(None);
    };
    if a.stop_requested || a.pending_reply.is_some() || a.state.is_closed() {
        return Ok(None);
    }
    let target = crate::comments::Target::agent(&a.id);
    let started = match crate::reviewer::start(&a.worktree, &target, Some(by)) {
        Ok(s) => s,
        Err(e) if e.code() == "nothing_to_review" => return Ok(None),
        Err(e) => return Ok(Some(Err(e))),
    };
    update(dir, |a| {
        a.last_step = Some(format!("{IN_REVIEW} by {}", started.review.by));
        Ok(())
    })?;
    let out = started.run(Some(&|pid| {
        let _ = update(dir, |a| {
            a.child_pid = Some(pid);
            Ok(())
        });
    }));
    let cur = update(dir, |a| {
        a.child_pid = None;
        Ok(())
    })?;
    if cur.stop_requested || cur.pending_reply.is_some() || cur.state.is_closed() {
        return Ok(None);
    }
    let said = match &out {
        Ok(r) => match (r.review.comments, &r.review.summary) {
            (0, Some(s)) => format!("Reviewed by {}: {s}", r.review.by),
            (0, None) => format!("Reviewed by {}: nothing to change", r.review.by),
            (n, s) => format!(
                "Reviewed by {}, {n} comment{}{}",
                r.review.by,
                if n == 1 { "" } else { "s" },
                s.as_ref().map(|s| format!(": {s}")).unwrap_or_default()
            ),
        },
        Err(e) => format!("Not reviewed: {e}"),
    };
    add_step(dir, "line", &said);
    Ok(Some(out))
}

/// Run the check of the agent in `dir`.
fn run_check(dir: &Path, a: &Agent, command: &str) -> CheckResult {
    run_shell(dir, a, "check", command)
}

/// Run the check or the setup command in its own process group, recorded as
/// the agent's `child_pid` so that stopping the agent stops it too.
fn run_shell(dir: &Path, a: &Agent, what: &str, command: &str) -> CheckResult {
    let t = Instant::now();
    // One build at a time in the space, when the workspace asks for it.
    let _held = match a
        .build_lock
        .as_ref()
        .and_then(|_| Window::open(&a.worktree).ok())
    {
        Some(w) => {
            let path = crate::buildlock::lock_path(&w);
            let label = format!("{}: {what} {command}", a.id);
            crate::buildlock::hold(&path, &label, None, |h, _| {
                let who = h
                    .map(|h| format!(" (held by {})", h.describe()))
                    .unwrap_or_default();
                let _ = update(dir, |a| {
                    a.last_step = Some(format!("Waiting for the build lock{who}"));
                    Ok(())
                });
            })
            .ok()
        }
        None => None,
    };
    let mut cmd = Command::new("sh");
    agent_env(&mut cmd, a);
    cmd.arg("-c")
        .arg(command)
        .env(
            crate::buildlock::ENV_HELD,
            if _held.is_some() { "1" } else { "" },
        )
        .current_dir(&a.worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let out = cmd.spawn().and_then(|child| {
        let pid = child.id() as i64;
        let _ = update(dir, |a| {
            a.child_pid = Some(pid);
            Ok(())
        });
        child.wait_with_output()
    });
    let (code, text) = match out {
        Ok(o) => (
            o.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (None, format!("could not run {command}: {e}")),
    };
    CheckResult {
        command: command.to_string(),
        exit_code: code,
        passed: code == Some(0),
        tail: tail(&text, TAIL_LINES),
        duration_ms: t.elapsed().as_millis() as i64,
    }
}

/// The background process behind one agent turn: wait for a slot, run the
/// runner, then commit, check and record the outcome. `agentvc agent-worker`.
/// Where this machine's agent slots are kept: one file per working agent,
/// named `<worker pid>-<agent>`, under `$AGENTVC_HOME/agent-slots` (#232).
fn machine_slots() -> Option<PathBuf> {
    crate::checkouts::home().map(|h| h.join("agent-slots"))
}

/// FNV-1a of an agent's directory.
fn dir_hash(dir: &Path) -> u64 {
    dir.to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// The slot file name of the agent in `dir` (its worker is this process).
fn slot_name(dir: &Path) -> String {
    // Agents of different repos share ids.
    let h = dir_hash(dir);
    let id = dir.file_name().and_then(|n| n.to_str()).unwrap_or("ag");
    format!("{}-{id}-{h:016x}", std::process::id())
}

/// Slots held on this machine by live workers, other than `mine`. Slots of
/// workers that died are removed.
fn machine_busy(slots: &Path, mine: &str) -> usize {
    let Ok(rd) = fs::read_dir(slots) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let name = e.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            let Some(pid) = name.split('-').next().and_then(|p| p.parse::<i64>().ok()) else {
                return false;
            };
            if name == mine {
                return false;
            }
            if !pid_alive(pid) {
                let _ = fs::remove_file(e.path());
                return false;
            }
            true
        })
        .count()
}

/// A slot this worker holds; let go when dropped.
struct Slot(PathBuf);

impl Slot {
    fn take(slots: &Path, name: &str) -> Result<Slot> {
        let path = slots.join(name);
        fs::write(&path, b"").at(&path)?;
        Ok(Slot(path))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Stops a turn that has run for longer than its timeout. Time the agent
/// spends waiting on a person does not count. Ends when dropped.
struct Watchdog(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

impl Watchdog {
    fn start(dir: &Path, pid: i64, timeout: i64) -> Watchdog {
        use std::sync::atomic::{AtomicBool, Ordering};
        if timeout <= 0 {
            return Watchdog(None);
        }
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let (flag, dir) = (done.clone(), dir.to_path_buf());
        let limit = Duration::from_secs(timeout as u64);
        std::thread::spawn(move || {
            let tick = Duration::from_millis(250);
            let mut ran = Duration::ZERO;
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(tick);
                let Ok(a) = read_agent(&dir) else { return };
                if !a.state.is_active() || a.stop_requested {
                    return;
                }
                if a.state == AgentState::Running {
                    ran += tick;
                }
                if ran >= limit {
                    let why = format!(
                        "the turn ran for longer than {} and was stopped \
                         (agentvc.agents-turn-timeout)",
                        human_duration(timeout)
                    );
                    add_step(&dir, "line", &why);
                    let _ = update(&dir, |a| {
                        a.error = Some(why);
                        Ok(())
                    });
                    if !flag.load(Ordering::Relaxed) {
                        terminate(pid);
                    }
                    return;
                }
            }
        });
        Watchdog(Some(done))
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            f.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// `90` → `1m 30s`, `7200` → `2h`.
fn human_duration(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    [(h, "h"), (m, "m"), (s, "s")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, u)| format!("{n}{u}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn work(dir: &Path, exe: &Path) -> Result<Agent> {
    let me = std::process::id() as i64;
    let a = update(dir, |a| {
        a.worker_pid = Some(me);
        Ok(())
    })?;
    if !a.state.is_closed() {
        if let Err(e) = prepare_worktree(dir, &a) {
            let why = format!("could not make the agent's worktree: {e}");
            add_step(dir, "line", &why);
            return update(dir, |a| {
                a.state = AgentState::Failed;
                a.error = Some(why);
                a.pending_reply = None;
                a.worker_pid = None;
                a.finished_at = Some(now());
                Ok(())
            });
        }
    }
    // Wait for a free slot on this machine. Counting and taking the slot
    // happen under one lock on the agents directory, so two workers that
    // start together can't both take the last slot.
    let common = dir.parent().map(Path::to_path_buf).unwrap_or_default();
    // Nice to have: an agent without ports of its own still works.
    let _ = give_ports(dir, &common);
    let wt = Window::open(&a.worktree).ok();
    let max = wt.as_ref().map(limit).unwrap_or(DEFAULT_LIMIT);
    // The cap holds across every repo on this machine, not just this one.
    let machine = machine_slots();
    let (a, began, _slot) = loop {
        let cur = read_agent(dir)?;
        if cur.stop_requested {
            return update(dir, |a| {
                a.state = AgentState::Stopped;
                a.stop_requested = false;
                a.pending_reply = None;
                a.worker_pid = None;
                Ok(())
            });
        }
        let slots = lock_record(&common)?;
        let machine_lock = match &machine {
            Some(m) => {
                fs::create_dir_all(m).at(m)?;
                Some(lock_record(m)?)
            }
            None => None,
        };
        let mine = slot_name(dir);
        let elsewhere = machine.as_deref().map_or(0, |m| machine_busy(m, &mine));
        let here = workspace::machine();
        let busy: Vec<Agent> = fs::read_dir(&common)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| read_agent(&e.path()).ok())
                    .filter(|o| {
                        o.id != cur.id
                            && o.machine == here
                            && o.state.is_working()
                            && o.worker_pid.is_some_and(pid_alive)
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The workspace's own cap, read each time so a change applies to
        // agents already waiting.
        let ws_max = wt
            .as_ref()
            .and_then(|w| workspace_settings(w, &cur.workspace).max);
        let in_ws = busy.iter().filter(|o| o.workspace == cur.workspace).count();
        if busy.len() < max && elsewhere < max && ws_max.is_none_or(|m| in_ws < m) {
            let slot = match &machine {
                Some(m) => Some(Slot::take(m, &mine)?),
                None => None,
            };
            let began = now();
            let a = update(dir, |a| {
                a.state = AgentState::Running;
                a.started_at.get_or_insert(began);
                a.turn_started_at = Some(began);
                a.finished_at = None;
                a.error = None;
                Ok(())
            })?;
            drop(machine_lock);
            drop(slots);
            break (a, began, slot);
        }
        drop(machine_lock);
        drop(slots);
        std::thread::sleep(Duration::from_secs(1));
    };
    if let Some(over) = set_up(dir, &a, began)? {
        return Ok(over);
    }
    // A message can have come in meanwhile.
    let a = read_agent(dir)?;
    let prompt = match (&a.pending_reply, &a.session_id, a.runner.as_str()) {
        (Some(r), Some(_), _) | (Some(r), _, "command") => r.clone(),
        // No session to resume: give the whole conversation again.
        (Some(r), None, _) => format!("{}\n\nFollow-up from the person: {r}", a.prompt),
        (None, _, _) => a.prompt.clone(),
    };
    let out_path = dir.join(OUTPUT);
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&out_path)
        .at(&out_path)?;
    let mut cmd = turn_command(&a, dir, exe, &prompt);
    cmd.stderr(log.try_clone().at(&out_path)?);
    let spawned = cmd.spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let why = format!("could not start the {} runner: {e}", a.runner);
            add_step(dir, "line", &why);
            return update(dir, |a| {
                a.state = AgentState::Failed;
                a.error = Some(why);
                a.turn_started_at = None;
                a.pending_reply = None;
                a.worker_pid = None;
                a.finished_at = Some(now());
                Ok(())
            });
        }
    };
    let pid = child.id() as i64;
    let used = a.pending_reply.clone();
    update(dir, |a| {
        a.child_pid = Some(pid);
        // A message that came in since is for the next turn.
        if a.pending_reply == used {
            a.pending_reply = None;
        }
        Ok(())
    })?;
    let timeout = wt.as_ref().map_or(DEFAULT_TURN_TIMEOUT, |w| {
        duration_config(w, "agentvc.agents-turn-timeout", DEFAULT_TURN_TIMEOUT)
    });
    let watchdog = Watchdog::start(dir, pid, timeout);
    let stream = a.runner != "command";
    let mut st = Stream::default();
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            let _ = writeln!(log, "{line}");
            if stream {
                on_stream_line(dir, &line, &mut st);
            } else if !line.trim().is_empty() {
                add_step(dir, "line", &line);
                let step = first_line(&line);
                let _ = update(dir, |a| {
                    a.last_step = Some(step);
                    Ok(())
                });
            }
        }
    }
    let status = child.wait().at("runner")?;
    drop(watchdog);
    // Whatever was still streaming when it stopped is not a reply.
    let _ = fs::remove_file(dir.join(LIVE));
    let cur = read_agent(dir)?;
    // Discarded (or landed) while it ran: that is final, and its worktree
    // may be gone. Only let go of it.
    if cur.state.is_closed() {
        return update(dir, |a| {
            a.worker_pid = None;
            a.child_pid = None;
            a.turn_started_at = None;
            a.question = None;
            Ok(())
        });
    }
    let committed = commit_work(&cur);
    let result = result_of(&cur);
    let stack = stack_of(&cur);
    let stopped = cur.stop_requested;
    // Messages came in while it worked: its next turn starts with them,
    // before any check or landing (an interrupted runner is no failure).
    let steered = !stopped && cur.pending_reply.is_some();
    let markers = markers_in(&cur);
    let failed = !status.success() && !stopped && !cur.steer;
    if steered {
        let a = update(dir, |a| {
            a.seconds += now() - began;
            a.turn_started_at = None;
            a.stack = stack.clone();
            a.worker_pid = None;
            a.child_pid = None;
            a.question = None;
            a.result = Some(result.clone());
            a.steer = false;
            if let Err(e) = &committed {
                a.error = Some(format!("could not commit the agent's work: {e}"));
            }
            if !a.state.is_closed() {
                a.state = AgentState::Queued;
            }
            Ok(())
        })?;
        if a.state.is_closed() {
            return Ok(a);
        }
        add_step(dir, "line", "Going on with your message");
        return launch(exe, dir);
    }
    let check = match (&cur.check, failed || stopped) {
        (Some(_), false) if read_agent(dir).is_ok_and(|a| a.stop_requested) => None,
        (Some(c), false) => {
            update(dir, |a| {
                a.last_step = Some(format!("Checking: {c}"));
                Ok(())
            })?;
            let r = run_check(dir, &cur, c);
            add_step(
                dir,
                "check",
                &format!(
                    "{} {}",
                    if r.passed { "Passed:" } else { "Failed:" },
                    r.command
                ),
            );
            Some(r)
        }
        _ => None,
    };
    // A second agent looks at work that would be ready now.
    let clean = !failed
        && !stopped
        && committed.is_ok()
        && markers.is_empty()
        && check.as_ref().is_none_or(|c| c.passed);
    let reviewed = if clean { review_work(dir)? } else { None };
    let output_tail = tail(&read_tail(&out_path, 64 * 1024), 5);
    // A stop that came while the check ran stops the agent too.
    let stopped = stopped || read_agent(dir).is_ok_and(|a| a.stop_requested);
    // A check cut short by the stop says nothing about the work.
    let check = if stopped { None } else { check };
    let done = update(dir, |a| {
        if a.state.is_closed() {
            a.worker_pid = None;
            a.child_pid = None;
            a.turn_started_at = None;
            return Ok(());
        }
        a.seconds += now() - began;
        a.turn_started_at = None;
        a.stack = stack;
        a.finished_at = Some(now());
        a.worker_pid = None;
        a.child_pid = None;
        a.question = None;
        a.result = Some(result);
        if let Err(e) = &committed {
            a.error = Some(format!("could not commit the agent's work: {e}"));
        }
        a.markers_left = markers.clone();
        a.state = if stopped {
            AgentState::Stopped
        } else if !failed && !markers.is_empty() {
            a.error = Some(format!(
                "conflict markers are left in {}",
                markers.join(", ")
            ));
            AgentState::Failed
        } else if failed {
            if a.error.is_none() {
                a.error = Some(match status.code() {
                    Some(c) => format!(
                        "the runner exited with {c}{}",
                        output_tail
                            .last()
                            .map(|l| format!(": {}", first_line(l)))
                            .unwrap_or_default()
                    ),
                    None => "the runner was killed".into(),
                });
            }
            AgentState::Failed
        } else if check.as_ref().is_some_and(|c| !c.passed) {
            AgentState::TestsFailing
        } else {
            AgentState::Ready
        };
        a.stop_requested = false;
        a.steer = false;
        // Stopped: a message waiting for the next turn is not sent.
        if stopped {
            a.pending_reply = None;
        }
        if let Some(c) = &check {
            a.last_step = Some(
                if c.passed {
                    "Checks passed"
                } else {
                    "Checks failed"
                }
                .into(),
            );
        }
        if check.is_some() {
            a.tests = check;
        }
        Ok(())
    })?;
    // Review comments sent while it worked and not handed over by its hook
    // start its next turn (#169).
    if !stopped && !done.state.is_closed() {
        let cwd = if done.worktree.is_dir() {
            done.worktree.clone()
        } else {
            common.clone()
        };
        if let Ok(Some(text)) = crate::comments::queued_for_agent(&cwd, &done) {
            return reply(&cwd, &done.id, &text, exe);
        }
    }
    // A message that came in during the check or the review.
    if !stopped && done.state.is_done() && done.pending_reply.is_some() {
        update(dir, |a| {
            a.state = AgentState::Queued;
            Ok(())
        })?;
        add_step(dir, "line", "Going on with your message");
        return launch(exe, dir);
    }
    // What the reviewer found goes back to the agent; after a few rounds, or
    // when it could not be asked, a person decides.
    if let (Some(r), AgentState::Ready) = (&reviewed, done.state) {
        let hold = match r {
            Ok(r) => {
                let left = r.problems();
                if !left.is_empty() && done.review_rounds < MAX_REVIEW_ROUNDS {
                    update(dir, |a| {
                        a.review_rounds += 1;
                        Ok(())
                    })?;
                    let text = crate::comments::format_review(&left);
                    let cwd = done.worktree.clone();
                    return reply_from(&cwd, &done.id, "reviewer", &text, exe, false);
                }
                (!left.is_empty()).then(|| {
                    format!(
                        "the reviewer still sees {} after {MAX_REVIEW_ROUNDS} rounds",
                        if left.len() == 1 {
                            "a problem".to_string()
                        } else {
                            format!("{} problems", left.len())
                        }
                    )
                })
            }
            Err(e) => Some(format!("it was not reviewed: {e}")),
        };
        if let Some(why) = hold {
            return update(dir, |a| {
                a.land_error = Some(why);
                Ok(())
            });
        }
    }
    // Auto-land: a finished turn with its checks passing goes onto the
    // stack by itself. Failing checks, failures and stops wait for a person.
    // A conflict resolution is always reviewed before it lands.
    if done.state == AgentState::Ready && done.auto_land && done.mode != Mode::Resolve {
        return auto_land(dir, &done, &common);
    }
    // Without auto-land, an agent that only edited the stack in place has
    // nothing to review or land: it is done. So is a fix agent that changed
    // nothing, even when its own run of the checks still fails: the
    // failing checks go back to the person (#276).
    let unchanged_fix = done.fix.is_some() && done.state == AgentState::TestsFailing;
    if (done.state == AgentState::Ready || unchanged_fix)
        && done.mode != Mode::Resolve
        && (!done.stack_edits.is_empty() || unchanged_fix)
    {
        if let Ok(w) = agent_window(&home_of(&done, &common), &done) {
            let tip = w.branch_tip(&done.branch);
            if tip.as_deref() == Some(done.start.commit.as_str()) && stack_of(&done).len() <= 1 {
                if let Ok(Some(closed)) = close_unchanged(&w, dir, &done, true) {
                    return Ok(closed);
                }
            }
        }
    }
    Ok(done)
}

// The tests drive agents with `sh` commands.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo with origin/main and one stack branch `feat`.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let origin = t.path().join("origin.git");
        let work = t.path().join("work");
        git(
            t.path(),
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            t.path(),
            &["init", "--quiet", "-b", "main", work.to_str().unwrap()],
        );
        git(&work, &["config", "user.name", "t"]);
        git(&work, &["config", "user.email", "t@t"]);
        let wts = t.path().join("wts");
        git(
            &work,
            &["config", "agentvc.agent-worktrees", wts.to_str().unwrap()],
        );
        fs::write(work.join("a.txt"), "one\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "--quiet", "-m", "init"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "--quiet", "origin", "main"]);
        git(&work, &["fetch", "--quiet", "origin"]);
        let mut w = Window::open(&work).unwrap();
        fs::write(work.join("b.txt"), "feat\n").unwrap();
        git(&work, &["add", "."]);
        w.create(Some("feat"), Some("feat"), false).unwrap();
        (t, canon(&work))
    }

    /// Run the worker inline (the test binary is not `agentvc`).
    fn start_inline(work: &Path, req: StartRequest) -> Agent {
        let a = start(
            work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req
            },
        )
        .unwrap();
        let dir = agent_dir(work, &a.id).unwrap();
        work_inline(&dir)
    }

    fn work_inline(dir: &Path) -> Agent {
        // The spawn of the real worker failed or is racing us; take over.
        let _ = update(dir, |a| {
            a.worker_pid = None;
            Ok(())
        });
        work(dir, Path::new("true")).unwrap()
    }

    fn req(prompt: &str, command: &str) -> StartRequest {
        StartRequest {
            workspace: None,
            from: Some("feat".into()),
            at: None,
            prompt: prompt.into(),
            mode: Mode::New,
            model: None,
            effort: None,
            check: None,
            command: Some(command.into()),
            runner: None,
            permissions: None,
            // Tests land by hand unless they test auto-land.
            auto_land: Some(false),
            swarm: None,
            exe: PathBuf::new(),
        }
    }

    #[test]
    fn commits_are_titled_by_the_ask_not_by_answers() {
        let (_t, work) = repo();
        let mut a = start_inline(&work, req("Accept slash dates", "echo x > x.txt"));
        let say = |a: &mut Agent, from: &str, text: &str, answer: bool| {
            a.messages.push(Message {
                from: from.into(),
                text: text.into(),
                at: now(),
                answer,
            })
        };
        // Answers and approvals are part of the first ask.
        say(&mut a, "agent", "Which order?", false);
        say(&mut a, "you", "DD/MM/YYYY", true);
        say(&mut a, "you", "Approved", true);
        say(&mut a, "agent", "Accepts DD/MM/YYYY now.", false);
        let msg = work_message(&a);
        assert!(msg.starts_with("Accept slash dates\n\n"), "{msg}");
        assert!(msg.contains("Accepts DD/MM/YYYY now."), "{msg}");
        // A follow-up is a new ask.
        say(&mut a, "you", "Also accept dots", false);
        assert!(work_message(&a).starts_with("Also accept dots\n"));
        // A review is named after its first comment, not the instructions.
        let review = |n: usize| {
            format!(
                "Review comments ({n}). Address each one, then reply.\n\n[c1] a.txt:1\n    \
                 > one\n  Reject 31/02\n\n[c2] a.txt:2\n  Other\n"
            )
        };
        say(&mut a, "you", &review(1), false);
        assert!(work_message(&a).starts_with("Address review: Reject 31/02\n"));
        say(&mut a, "you", &review(2), false);
        assert!(work_message(&a).starts_with("Address 2 review comments: Reject 31/02\n"));
    }

    #[test]
    fn an_agents_worktree_is_in_the_space_of_a_relative_remote() {
        let (_t, work) = repo();
        git(&work, &["remote", "set-url", "origin", "../origin.git"]);
        let a = start_inline(&work, req("Add x", "echo x > x.txt"));
        let space = |p: &Path| crate::checkouts::space_of(&Window::open(p).unwrap()).0;
        assert!(space(&work).is_some());
        assert_eq!(space(&a.worktree), space(&work));
    }

    #[test]
    fn a_runner_that_is_not_installed_is_refused_up_front() {
        let (_t, work) = repo();
        // No other test names AGENTVC_CURSOR.
        std::env::set_var("AGENTVC_CURSOR", "/nonexistent/agentvc-test/cursor-agent");
        let e = start(
            &work,
            &StartRequest {
                runner: Some("cursor".into()),
                command: None,
                ..req("Add x", "true")
            },
        )
        .unwrap_err();
        std::env::remove_var("AGENTVC_CURSOR");
        assert_eq!(e.code(), "runner_not_installed");
        let msg = e.to_string();
        assert!(
            msg.contains("/nonexistent/agentvc-test/cursor-agent"),
            "{msg}"
        );
        assert!(msg.contains("AGENTVC_CURSOR"), "{msg}");
        // Nothing was made.
        assert!(list(&work, true).unwrap().agents.is_empty());
        assert!(agent_dir(&work, "ag1").is_err());
    }

    #[test]
    fn agents_inherit_their_workspaces_settings() {
        let (_t, work) = repo();
        // Nothing set: Claude Code, repo check from git config.
        git(&work, &["config", "agentvc.agent-check", "true"]);
        let s = settings(&work, None).unwrap();
        assert!(s.settings.is_empty());
        assert_eq!(s.defaults.check.as_deref(), Some("true"));
        assert_eq!(s.machine_limit, DEFAULT_LIMIT);

        // Bad values are refused.
        let bad = |x: AgentSettings| set_settings(&work, None, x).unwrap_err().code();
        assert_eq!(
            bad(AgentSettings {
                runner: Some("vim".into()),
                ..Default::default()
            }),
            "bad_setting"
        );
        assert_eq!(
            bad(AgentSettings {
                max: Some(0),
                ..Default::default()
            }),
            "bad_setting"
        );
        assert_eq!(
            bad(AgentSettings {
                runner: Some("command".into()),
                ..Default::default()
            }),
            "command_required"
        );

        let s = set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("printf 'ws\\n' > ws.txt".into()),
                check: Some("grep -q ws ws.txt".into()),
                model: Some("  ".into()),
                effort: None,
                permissions: Some("edits".into()),
                sandbox: Some(true),
                max: Some(2),
                auto_land: Some(false),
                conflicts: None,
                pr_descriptions: None,
                fix_checks: None,
                seed: None,
                seed_paths: Some(vec![" ".into()]),
                env_files: None,
                setup: None,
                review: None,
                reviewer: None,
                review_model: None,
                build_lock: None,
                build_commands: None,
            },
        )
        .unwrap();
        assert_eq!(s.settings.model, None, "blank clears");
        assert_eq!(s.settings.seed_paths, None, "an empty list clears");
        // It survives stack edits and is part of the workspace's info.
        let mut w = Window::open(&work).unwrap();
        fs::write(work.join("d.txt"), "d\n").unwrap();
        git(&work, &["add", "."]);
        w.create(Some("more"), Some("more"), false).unwrap();
        let w = Window::open(&work).unwrap();
        assert_eq!(w.state.agents.max, Some(2));

        // An agent started without its own settings uses the workspace's.
        let a = start_inline(
            &work,
            StartRequest {
                command: None,
                ..req("Write ws", "unused")
            },
        );
        assert_eq!(a.runner, "command");
        assert_eq!(a.permissions.as_deref(), Some("edits"));
        assert!(a.sandbox);
        let p = permissions(&work).unwrap();
        assert_eq!(p.workspaces[0].permissions, "edits");
        assert_eq!(p.workspaces[0].permissions_from, "workspace");
        assert!(p.workspaces[0].sandbox);
        assert_eq!(p.workspaces[0].claude_mode, "acceptEdits");
        assert_eq!(a.check.as_deref(), Some("grep -q ws ws.txt"));
        assert_eq!(a.state, AgentState::Ready, "{a:?}");

        // The request wins over the workspace.
        let a = start_inline(
            &work,
            StartRequest {
                check: Some("false".into()),
                ..req("Own check", "true")
            },
        );
        assert_eq!(a.state, AgentState::TestsFailing, "{a:?}");
    }

    #[test]
    fn agent_runs_in_its_own_worktree_and_lands_on_top() {
        let (_t, work) = repo();
        let a = start_inline(
            &work,
            StartRequest {
                check: Some("grep -q hello c.txt".into()),
                ..req(
                    "Add a greeting file",
                    "echo working; printf 'hello\\n' > c.txt",
                )
            },
        );
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert_eq!(a.branch, "add-greeting-file");
        assert_eq!(a.result.as_ref().unwrap().paths, vec!["c.txt"]);
        assert_eq!(a.result.as_ref().unwrap().changes[0].kind, "added");
        assert!(a.tests.as_ref().unwrap().passed);
        assert_eq!(a.last_step.as_deref(), Some("Checks passed"));
        let dir = agent_dir(&work, &a.id).unwrap();
        assert!(steps(&dir, 0)
            .iter()
            .any(|s| s.kind == "line" && s.text == "working"));
        // The workspace's checkout is untouched.
        assert!(!work.join("c.txt").exists());
        // Agent worktrees are not workspaces.
        let w = Window::open(&work).unwrap();
        assert_eq!(workspace::locals(&w).unwrap().len(), 1);

        let l = list(&work, false).unwrap();
        assert_eq!(l.agents.len(), 1);
        assert_eq!(l.needs_you, 1);
        assert_eq!(l.agents[0].urgency, Some(4));

        let (landed, out) = land(&work, &a.id).unwrap();
        assert_eq!(out.outcome, RequestStatus::Applied);
        assert_eq!(landed.state, AgentState::Landed);
        let w = Window::open(&work).unwrap();
        let t = w
            .state
            .branches
            .iter()
            .find(|b| b.name == a.branch)
            .unwrap();
        assert_eq!(t.parent, "feat");
        assert!(!a.worktree.exists());
        // It stays listed (for follow-ups) while its branch is on the
        // stack, but needs nobody.
        let l = list(&work, false).unwrap();
        assert_eq!(l.agents.len(), 1);
        assert_eq!(l.needs_you, 0);
        assert_eq!(l.agents[0].state, AgentState::Landed);
    }

    #[test]
    fn landing_on_a_branch_amended_meanwhile_brings_only_the_agents_commit() {
        let (_t, work) = repo();
        let a = start_inline(&work, req("Add c", "echo c > c.txt"));
        // feat is rewritten while the agent works.
        fs::write(work.join("b.txt"), "feat, amended\n").unwrap();
        git(
            &work,
            &["commit", "--quiet", "-a", "--amend", "-m", "feat 2"],
        );
        land(&work, &a.id).unwrap();
        let mut w = Window::open(&work).unwrap();
        w.restack(None, false).unwrap();
        let own = w
            .repo
            .git(
                &["log", "--format=%s", &format!("feat..{}", a.branch)],
                None,
            )
            .unwrap();
        assert_eq!(own.lines().count(), 1, "{own}");
        assert!(w.repo.is_ancestor("feat", &a.branch));
    }

    #[test]
    fn revise_moves_the_start_branch_and_failing_checks_need_you() {
        let (_t, work) = repo();
        let old_tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        let a = start_inline(
            &work,
            StartRequest {
                mode: Mode::Revise,
                check: Some("false".into()),
                ..req("Tweak b", "printf 'feat 2\\n' > b.txt")
            },
        );
        assert_eq!(a.state, AgentState::TestsFailing);
        assert_eq!(a.compute_urgency(), Some(3));
        assert_eq!(a.branch, format!("agentvc/{}", a.id));
        land(&work, &a.id).unwrap();
        let w = Window::open(&work).unwrap();
        let tip = w.branch_tip("feat").unwrap();
        assert_ne!(tip, old_tip);
        assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "feat 2\n");
        assert!(w.branch_tip(&a.branch).is_none());
    }

    #[test]
    fn auto_land_lands_by_itself_and_a_follow_up_revises_the_branch() {
        let (_t, work) = repo();
        // Nothing set anywhere: auto-land is on.
        let a = start_inline(
            &work,
            StartRequest {
                auto_land: None,
                ..req("Add c", "printf 'c\\n' > c.txt")
            },
        );
        assert_eq!(a.state, AgentState::Landed, "{a:?}");
        // A silent command leaves no setup line behind (#276).
        assert!(steps(&agent_dir(&work, &a.id).unwrap(), 50)
            .iter()
            .any(|s| s.text.starts_with("Made its copy")));
        assert_eq!(a.last_step, None, "{a:?}");
        assert!(a.auto_land);
        let l = a.landed.clone().unwrap();
        assert!(l.automatic);
        assert_eq!(l.branch, a.branch);
        let w = Window::open(&work).unwrap();
        assert!(w.tracks(&a.branch));
        let first = w.branch_tip(&a.branch).unwrap();
        assert!(!a.worktree.exists());

        // A review on the landed branch goes to the agent.
        let ws = a.workspace.clone();
        let found =
            crate::comments::agent_for(&work, &crate::comments::Target::branch(&ws, &a.branch))
                .unwrap();
        assert_eq!(found.id, a.id);

        // A follow-up reopens it at that branch and lands a new version.
        let dir = agent_dir(&work, &a.id).unwrap();
        update(&dir, |a| {
            a.command = Some("printf '%s\\n' \"$AGENTVC_AGENT_PROMPT\" >> c.txt".into());
            Ok(())
        })
        .unwrap();
        let r = reply(&work, &a.id, "more", Path::new("true")).unwrap();
        assert_eq!(r.state, AgentState::Queued);
        assert_eq!(r.mode, Mode::Revise);
        assert_eq!(r.start.branch, a.branch);
        assert_eq!(r.start.commit, first);
        // Its worker checks the branch out again, not the reply.
        assert!(!r.worktree.exists());
        prepare_worktree(&dir, &r).unwrap();
        assert!(r.worktree.join("c.txt").exists());
        let b = work_inline(&dir);
        assert_eq!(b.state, AgentState::Landed, "{b:?}");
        assert_eq!(b.landed.as_ref().unwrap().branch, a.branch);
        let w = Window::open(&work).unwrap();
        let second = w.branch_tip(&a.branch).unwrap();
        assert_ne!(second, first);
        assert!(w.repo.is_ancestor(&first, &second));
        let c = git(&work, &["show", &format!("{second}:c.txt")]);
        assert_eq!(c, "c\nmore");
        // Its working branch went away with the revise.
        assert!(w.branch_tip(&b.branch).is_none());
    }

    #[test]
    fn the_prompt_picks_new_branch_or_revise_and_a_short_name() {
        for p in [
            "I think changes looks small enough, please squash",
            "Also, update description of PR, it needs to be well formatted",
            "fold the docs branch into this one",
            "Reword the commit message",
            "address the review comments",
            "combine these two commits",
            "Fix the typo on this branch",
        ] {
            assert_eq!(guess_mode(p), Mode::Revise, "{p}");
        }
        for p in [
            "Add a --json flag to agentvc log",
            "please review stack of changes, make sure that cleanup is complete",
            "Write tests for the parser",
        ] {
            assert_eq!(guess_mode(p), Mode::New, "{p}");
        }
        assert_eq!(
            branch_name("I think changes looks small enough, please squash"),
            "changes-small-enough-squash"
        );
        assert_eq!(
            branch_name("please review stack of changes make sure that cleanup is complete"),
            "review-stack-changes-cleanup"
        );
        assert_eq!(
            branch_name("Add a --json flag to agentvc log"),
            "add-json-flag-agentvc"
        );
        assert_eq!(branch_name("please do it"), "please-do-it");
        assert!(branch_name(&"x".repeat(100)).len() <= 32);
    }

    /// `feat` with two commits and `docs` on top of it, `docs` checked out.
    fn two_commit_stack(work: &Path) {
        fs::write(work.join("b.txt"), "feat 2\n").unwrap();
        git(work, &["commit", "--quiet", "-am", "feat 2"]);
        let mut w = Window::open(work).unwrap();
        fs::write(work.join("d.txt"), "docs\n").unwrap();
        git(work, &["add", "."]);
        w.create(Some("docs"), Some("docs"), false).unwrap();
    }

    fn count(work: &Path, range: &str) -> usize {
        git(work, &["rev-list", "--count", range])
            .trim()
            .parse()
            .unwrap()
    }

    #[test]
    fn asked_to_squash_an_agent_edits_the_stack_in_place_and_lands_nothing_new() {
        let (_t, work) = repo();
        two_commit_stack(&work);
        assert_eq!(count(&work, "main..feat"), 2);
        let a = start(
            &work,
            &StartRequest {
                mode: Mode::Auto,
                auto_land: None,
                swarm: None,
                exe: PathBuf::from("true"),
                ..req("I think changes looks small enough, please squash", "true")
            },
        )
        .unwrap();
        // The prompt asks to change feat itself: a revise, no new branch name.
        assert_eq!(a.mode, Mode::Revise);
        let dir = agent_dir(&work, &a.id).unwrap();
        let r = edit_stack_in(
            &dir,
            StackEdit::Squash {
                branch: None,
                message: Some("Feat, squashed".into()),
            },
        )
        .unwrap();
        assert_eq!(r["edit"], "squash feat -m");
        let w = Window::open(&work).unwrap();
        assert_eq!(count(&work, "main..feat"), 1);
        assert_eq!(
            git(&work, &["log", "-1", "--format=%s", "feat"]).trim(),
            "Feat, squashed"
        );
        assert_eq!(git(&work, &["show", "feat:b.txt"]).trim(), "feat 2");
        // docs restacked on the squashed feat; its checkout kept up.
        let feat = w.branch_tip("feat").unwrap();
        assert_eq!(git(&work, &["rev-parse", "docs~1"]).trim(), feat);
        assert_eq!(w.current_branch().as_deref(), Some("docs"));
        // The agent follows the new feat.
        let a = read_agent(&dir).unwrap();
        assert_eq!(a.start.commit, feat);
        assert_eq!(w.branch_tip(&a.branch).as_deref(), Some(feat.as_str()));

        // It changed no files: it closes on feat, no branch of its own left.
        let done = work_inline(&dir);
        assert_eq!(done.state, AgentState::Landed, "{done:?}");
        assert_eq!(done.landed.as_ref().unwrap().branch, "feat");
        let w = Window::open(&work).unwrap();
        assert!(w.branch_tip(&a.branch).is_none());
        assert!(!w.tracks(&a.branch));
        assert_eq!(w.state.branches.len(), 2);
        assert!(!done.worktree.exists());
    }

    #[test]
    fn an_agent_folds_a_branch_into_its_parent_even_without_auto_land() {
        let (_t, work) = repo();
        two_commit_stack(&work);
        let docs = Window::open(&work).unwrap().branch_tip("docs").unwrap();
        let a = start(
            &work,
            &StartRequest {
                from: Some("docs".into()),
                mode: Mode::New,
                exe: PathBuf::from("true"),
                ..req("Make feat and docs one PR", "true")
            },
        )
        .unwrap();
        assert_eq!(a.mode, Mode::New);
        let dir = agent_dir(&work, &a.id).unwrap();
        let r = edit_stack_in(&dir, StackEdit::Fold { branch: None }).unwrap();
        assert_eq!(r["edit"], "fold docs");
        let w = Window::open(&work).unwrap();
        assert!(!w.tracks("docs"));
        assert_eq!(w.branch_tip("feat").as_deref(), Some(docs.as_str()));
        // docs was checked out: feat is now.
        assert_eq!(w.current_branch().as_deref(), Some("feat"));
        let a = read_agent(&dir).unwrap();
        assert_eq!(a.start.branch, "feat");
        // Auto-land is off, yet nothing waits for a Land click.
        let done = work_inline(&dir);
        assert_eq!(done.state, AgentState::Landed, "{done:?}");
        assert_eq!(done.landed.as_ref().unwrap().branch, "feat");
        assert!(Window::open(&work).unwrap().branch_tip(&a.branch).is_none());

        // The trunk is no branch to squash by default.
        let (_t2, work2) = repo();
        let b = start(
            &work2,
            &StartRequest {
                from: Some("main".into()),
                mode: Mode::Auto,
                exe: PathBuf::from("true"),
                ..req("squash everything", "true")
            },
        )
        .unwrap();
        assert_eq!(b.mode, Mode::New);
        let dir2 = agent_dir(&work2, &b.id).unwrap();
        let e = edit_stack_in(
            &dir2,
            StackEdit::Squash {
                branch: None,
                message: None,
            },
        )
        .unwrap_err();
        assert_eq!(e.code(), "branch_required");
    }

    fn failing_pr(work: &Path, head: &str) {
        let mut w = Window::open(work).unwrap();
        let i = w.find("feat").unwrap();
        let b = &mut w.state.branches[i];
        b.pr = Some(7);
        b.pr_state = Some("open".into());
        b.pr_status = Some(crate::stack::PrBrief {
            checks: "fail".into(),
            failing: vec!["pytest".into()],
            pending: 0,
            review: "none".into(),
            unresolved: 0,
            mergeable: Some(true),
            mergeable_state: None,
            head: Some(head.to_string()),
            at: now(),
            auto_fix: None,
        });
        w.save().unwrap();
    }

    fn auto_fix(work: &Path, failure: Option<Failure>) -> (Vec<String>, crate::stack::AutoFix) {
        let ws = workspace::find_local(&Window::open(work).unwrap(), &work.to_string_lossy())
            .unwrap()
            .record
            .id;
        let mut w = Window::open(work).unwrap();
        let f = failure.clone();
        let started =
            auto_fix_checks(&mut w, &ws, Path::new("true"), &move |_, _| f.clone()).unwrap();
        let w = Window::open(work).unwrap();
        let note = w.state.branches[w.find("feat").unwrap()]
            .pr_status
            .clone()
            .unwrap()
            .auto_fix
            .unwrap();
        (started, note)
    }

    #[test]
    fn failing_pr_checks_start_one_fix_agent_that_lands_by_itself() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("printf 'fixed\\n' > b.txt".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        failing_pr(&work, &tip);
        let failure = Failure {
            checks: vec![FailedCheck {
                name: "pytest".into(),
                url: None,
                summary: Some("1 failed".into()),
                log: vec!["FAILED test_b.py::test_b".into()],
            }],
            on_trunk: Vec::new(),
        };
        let (started, note) = auto_fix(&work, Some(failure));
        assert_eq!(started.len(), 1);
        assert_eq!(note.agent.as_deref(), Some(started[0].as_str()));
        let dir = agent_dir(&work, &started[0]).unwrap();
        let a = read_agent(&dir).unwrap();
        assert_eq!(a.mode, Mode::Revise);
        assert!(a.auto_land);
        assert_eq!(a.fix.as_ref().unwrap().head, tip);
        assert!(
            a.prompt.contains("FAILED test_b.py::test_b"),
            "{}",
            a.prompt
        );
        assert!(a.prompt.contains("PR #7"));

        // The same head is never handed out twice.
        let (again, _) = auto_fix(&work, None);
        assert!(again.is_empty());

        // It lands on feat by itself; the push to GitHub is tried (and fails
        // here: the remote is no GitHub repo) and said.
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Landed, "{a:?}");
        let w = Window::open(&work).unwrap();
        let new_tip = w.branch_tip("feat").unwrap();
        assert_ne!(new_tip, tip);
        assert_eq!(git(&work, &["show", &format!("{new_tip}:b.txt")]), "fixed");
        let f = a.fix.unwrap();
        assert!(f.pushed.is_some() || f.push_error.is_some(), "{f:?}");
    }

    /// #276: a fix agent that changed nothing (say the failure is not this
    /// branch's doing) has nothing to land: it closes as done with no
    /// changes, out of the review queue, and the same failing head is not
    /// handed to another agent; the failing checks stay the person's.
    #[test]
    fn a_fix_agent_that_changed_nothing_closes_and_hands_the_checks_back() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("echo 'nothing to fix here'".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        failing_pr(&work, &tip);
        let (started, _) = auto_fix(&work, None);
        assert_eq!(started.len(), 1);
        let dir = agent_dir(&work, &started[0]).unwrap();
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Landed, "{a:?}");
        assert!(a.compute_urgency().is_none());
        assert_eq!(a.landed.as_ref().unwrap().branch, "feat");
        assert!(a.fix.as_ref().unwrap().pushed.is_none(), "nothing pushed");
        let w = Window::open(&work).unwrap();
        assert_eq!(w.branch_tip("feat").unwrap(), tip, "feat unchanged");
        assert_eq!(list(&work, false).unwrap().needs_you, 0);
        assert!(a.fix.as_ref().unwrap().unchanged);
        assert!(steps(&dir, 50)
            .iter()
            .any(|s| s.text.contains("yours to look at")));
        // Not restarted for the same failing head.
        let (again, note) = auto_fix(&work, None);
        assert!(again.is_empty());
        assert_eq!(note.agent.as_deref(), Some(started[0].as_str()));

        // Its own run of the checks fails like the PR's: still nothing to
        // review, so it closes the same way.
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("true".into()),
                check: Some("false".into()),
                ..Default::default()
            },
        )
        .unwrap();
        commit_file_on_feat(&work);
        let tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        failing_pr(&work, &tip);
        let (started, _) = auto_fix(&work, None);
        assert_eq!(started.len(), 1);
        let a = work_inline(&agent_dir(&work, &started[0]).unwrap());
        assert_eq!(a.state, AgentState::Landed, "{a:?}");
        assert!(a.fix.unwrap().unchanged);
        assert_eq!(list(&work, false).unwrap().needs_you, 0);
    }

    /// A new commit on feat, so the PR has a new failing head.
    fn commit_file_on_feat(work: &Path) {
        let w = Window::open(work).unwrap();
        let tip = w.branch_tip("feat").unwrap();
        let tree = git(work, &["rev-parse", &format!("{tip}^{{tree}}")]);
        let c = git(work, &["commit-tree", &tree, "-p", &tip, "-m", "again"]);
        git(work, &["update-ref", "refs/heads/feat", &c]);
    }

    #[test]
    fn failing_checks_go_to_the_editor_session_on_the_branch_first() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("true".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        failing_pr(&work, &tip);
        // A Claude Code session open in the editor, working on feat.
        let input = json!({ "session_id": "s1", "cwd": work });
        crate::editor::observe("user-prompt-submit", &input, &work, "claude-code")
            .unwrap()
            .expect("an editor session");
        let failure = Failure {
            checks: vec![FailedCheck {
                name: "pytest".into(),
                url: None,
                summary: None,
                log: vec!["FAILED test_b.py::test_b".into()],
            }],
            on_trunk: Vec::new(),
        };
        let (started, note) = auto_fix(&work, Some(failure));
        assert!(started.is_empty(), "no new agent: {started:?}");
        assert_eq!(note.editor.as_deref(), Some("s1"));
        assert!(note.agent.is_none());

        // It gets them at its next step, once.
        let text = crate::editor::take(&work, "hook")
            .unwrap()
            .expect("waiting");
        assert!(
            text.contains("PR #7") && text.contains("FAILED test_b.py"),
            "{text}"
        );
        assert!(
            text.contains("stack_submit"),
            "the session pushes its fix: {text}"
        );
        assert!(crate::editor::take(&work, "hook").unwrap().is_none());
        // Taken: no agent comes after it.
        let (again, _) = auto_fix(&work, None);
        assert!(again.is_empty());

        // The next failure waits for the session; when it does not take it
        // in time, a headless agent fixes it after all.
        failing_pr(&work, &tip);
        let (started, note) = auto_fix(&work, None);
        assert!(started.is_empty());
        let waiting = note.note.unwrap();
        git(&work, &["config", "agentvc.agent-editor-wait", "0"]);
        let (started, note) = auto_fix(&work, None);
        assert_eq!(started.len(), 1, "{note:?}");
        assert_eq!(note.agent.as_deref(), Some(started[0].as_str()));
        assert!(note.editor.is_none());
        let w = Window::open(&work).unwrap();
        assert!(crate::editor::note(&w, &waiting).unwrap().withdrawn);
        assert!(crate::editor::take(&work, "hook").unwrap().is_none());

        // A session that went away is not waited for at all.
        crate::editor::observe("session-end", &input, &work, "claude-code").unwrap();
        failing_pr(&work, &tip);
        let (_, note) = auto_fix(&work, None);
        assert!(note.editor.is_none(), "{note:?}");
    }

    #[test]
    fn fix_agents_stop_at_the_tries_cap_and_skip_trunk_failures() {
        let (_t, work) = repo();
        let tip = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        // Failing on main as well: not this branch's doing.
        failing_pr(&work, &tip);
        let (started, note) = auto_fix(
            &work,
            Some(Failure {
                checks: Vec::new(),
                on_trunk: vec!["pytest".into()],
            }),
        );
        assert!(started.is_empty());
        assert!(note.skipped.unwrap().contains("fails on main too"));

        // Local commits not on the PR: the person pushes first.
        failing_pr(&work, "0000000000000000000000000000000000000000");
        let (started, note) = auto_fix(&work, None);
        assert!(started.is_empty());
        assert!(note.skipped.unwrap().contains("not on PR #7"));

        // Manual: nothing starts.
        set_settings(
            &work,
            None,
            AgentSettings {
                fix_checks: Some("manual".into()),
                ..Default::default()
            },
        )
        .unwrap();
        failing_pr(&work, &tip);
        let (started, note) = auto_fix(&work, None);
        assert!(started.is_empty());
        assert!(note.skipped.unwrap().contains("manual"));
    }

    #[test]
    fn fix_plan_guards() {
        let mk = |id: &str, head: &str, state: AgentState| {
            let mut a: Agent = serde_json::from_value(json!({
                "id": id, "title": "t", "prompt": "p", "workspace": "w", "workspace_name": "w",
                "start": { "branch": "feat", "commit": head }, "mode": "revise",
                "branch": format!("agentvc/{id}"), "worktree": "/x", "runner": "claude",
                "machine": "m", "state": "landed", "created_at": 0, "updated_at": 0,
            }))
            .unwrap();
            a.state = state;
            a.fix = Some(CheckFix {
                branch: "feat".into(),
                pr: 7,
                head: head.into(),
                failing: vec![],
                asked: false,
                pushed: None,
                push_error: None,
                unchanged: false,
            });
            a
        };
        let plan =
            |agents: &[Agent], head: &str| fix_plan(agents, "w", "feat", 7, head, Some(head), 3);
        assert_eq!(plan(&[], "h1"), FixPlan::Start);
        let one = [mk("ag1", "h1", AgentState::Landed)];
        assert_eq!(plan(&one, "h1"), FixPlan::Started("ag1".into()));
        assert_eq!(plan(&one, "h2"), FixPlan::Start);
        // Another agent still revising the branch: look again later.
        let busy = [mk("ag1", "h1", AgentState::Running)];
        assert_eq!(plan(&busy, "h2"), FixPlan::Wait);
        let three = [
            mk("ag1", "h1", AgentState::Landed),
            mk("ag2", "h2", AgentState::Landed),
            mk("ag3", "h3", AgentState::Landed),
        ];
        assert!(matches!(plan(&three, "h4"), FixPlan::Skip(w) if w.contains("3 agents")));
        // Another workspace already has an agent on this PR's failing head.
        let mut other = mk("ag9", "h1", AgentState::Running);
        other.workspace = "w2".into();
        assert_eq!(plan(&[other.clone()], "h1"), FixPlan::Started("ag9".into()));
        assert_eq!(plan(&[other], "h2"), FixPlan::Start);
        assert!(matches!(
            fix_plan(&[], "w", "feat", 7, "h1", Some("h0"), 3),
            FixPlan::Skip(_)
        ));
        assert_eq!(
            log_line("2026-11-30T04:12:01.1234567Z FAILED x"),
            "FAILED x"
        );
        assert_eq!(log_line("plain line"), "plain line");
    }

    #[test]
    fn auto_land_waits_on_failing_checks_and_moved_branches() {
        let (_t, work) = repo();
        // Failing checks need a person.
        let a = start_inline(
            &work,
            StartRequest {
                auto_land: None,
                check: Some("false".into()),
                ..req("Add c", "printf 'c\\n' > c.txt")
            },
        );
        assert_eq!(a.state, AgentState::TestsFailing);
        assert!(a.landed.is_none());

        // A revise whose branch moved meanwhile stays ready, with why, and
        // keeps its worktree.
        let s = start(
            &work,
            &StartRequest {
                auto_land: Some(true),
                mode: Mode::Revise,
                exe: PathBuf::from("true"),
                ..req("Tweak b", "printf 'feat 2\\n' > b.txt")
            },
        )
        .unwrap();
        fs::write(work.join("d.txt"), "d\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "--quiet", "-m", "move feat"]);
        let b = work_inline(&agent_dir(&work, &s.id).unwrap());
        assert_eq!(b.state, AgentState::Ready, "{b:?}");
        assert!(b.land_error.as_deref().unwrap().contains("changed since"));
        assert!(b.worktree.exists());

        // The workspace can turn it off.
        set_settings(
            &work,
            None,
            AgentSettings {
                auto_land: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        let c = start_inline(
            &work,
            StartRequest {
                auto_land: None,
                ..req("Add e", "printf 'e\\n' > e.txt")
            },
        );
        assert_eq!(c.state, AgentState::Ready);
        assert!(!c.auto_land);
    }

    #[test]
    fn a_revise_whose_restack_fails_changes_nothing_and_keeps_the_agent() {
        // #203: a tracked branch below was deleted with plain git.
        let (_t, work) = repo();
        let mut w = Window::open(&work).unwrap();
        fs::write(work.join("f2.txt"), "f2\n").unwrap();
        git(&work, &["add", "."]);
        w.create(Some("feat2"), Some("feat2"), false).unwrap();
        fs::write(work.join("top.txt"), "top\n").unwrap();
        git(&work, &["add", "."]);
        w.create(Some("top"), Some("top"), false).unwrap();
        let a = start_inline(
            &work,
            StartRequest {
                from: Some("feat2".into()),
                mode: Mode::Revise,
                ..req("Tweak f2", "printf 'f2 v2\\n' > f2.txt")
            },
        );
        assert_eq!(a.state, AgentState::Ready);
        let before = Window::open(&work).unwrap().branch_tip("feat2").unwrap();
        git(&work, &["branch", "-D", "feat"]);
        let e = land(&work, &a.id).unwrap_err();
        assert_eq!(e.code(), "branch_missing", "{e}");
        let w = Window::open(&work).unwrap();
        assert_eq!(w.branch_tip("feat2").unwrap(), before, "rolled back");
        let b = show(&work, &a.id).unwrap().agent;
        assert_eq!(b.state, AgentState::Ready);
        assert!(b.worktree.join("f2.txt").exists(), "worktree kept");
        assert_eq!(
            git(&b.worktree, &["symbolic-ref", "--short", "HEAD"]),
            a.branch,
            "its branch is checked out there again"
        );
        // Once the cause is fixed, the same agent lands.
        let mut w = Window::open(&work).unwrap();
        w.untrack("feat").unwrap();
        let (l, _) = land(&work, &a.id).unwrap();
        assert_eq!(l.state, AgentState::Landed);
        assert!(!l.worktree.exists());
    }

    #[test]
    fn a_revise_whose_upstack_restack_conflicts_changes_nothing() {
        // #203: the branch above changes the same lines as the revise.
        let (_t, work) = repo();
        let mut w = Window::open(&work).unwrap();
        fs::write(work.join("b.txt"), "top\n").unwrap();
        git(&work, &["add", "."]);
        w.create(Some("top"), Some("top"), false).unwrap();
        let a = start_inline(
            &work,
            StartRequest {
                from: Some("feat".into()),
                mode: Mode::Revise,
                ..req("Tweak b", "printf 'feat 2\\n' > b.txt")
            },
        );
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        let w = Window::open(&work).unwrap();
        let (feat, top) = (w.branch_tip("feat").unwrap(), w.branch_tip("top").unwrap());
        let tip = w.branch_tip(&a.branch).unwrap();
        let ws = work.to_string_lossy().into_owned();
        // Both the branch it is on (`top`) and one checked out elsewhere.
        for on in ["top", "feat"] {
            git(&work, &["checkout", "--quiet", on]);
            let e = workspace::edit_full(
                &work,
                &ws,
                Op::Revise {
                    branch: "feat".into(),
                    commit: tip.clone(),
                    base: feat.clone(),
                },
                None,
                false,
                workspace::OnConflict::Fail,
            )
            .unwrap_err();
            assert_eq!(e.code(), "conflict", "{e}");
            let w = Window::open(&work).unwrap();
            assert_eq!(w.branch_tip("feat").unwrap(), feat, "rolled back ({on})");
            assert_eq!(w.branch_tip("top").unwrap(), top);
            assert!(!w.rebase_in_progress());
        }
        // Landing hands the conflict to an agent (the default) and lands.
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("true".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let (l, out) = land(&work, &a.id).unwrap();
        assert_eq!(l.state, AgentState::Landed);
        let v = out.result.unwrap();
        assert_eq!(v["resolving"][0]["branch"], "top", "{v}");
        assert_eq!(
            Window::open(&work).unwrap().branch_tip("feat").unwrap(),
            tip
        );
    }

    #[test]
    fn a_revise_into_a_dirty_checkout_changes_nothing() {
        // #203: `feat` is checked out in the workspace, with b.txt edited.
        let (_t, work) = repo();
        let a = start_inline(
            &work,
            StartRequest {
                mode: Mode::Revise,
                ..req("Tweak b", "printf 'feat 2\\n' > b.txt")
            },
        );
        let before = Window::open(&work).unwrap().branch_tip("feat").unwrap();
        fs::write(work.join("b.txt"), "mine\n").unwrap();
        let e = land(&work, &a.id).unwrap_err();
        assert_eq!(e.code(), "dirty_worktree", "{e}");
        assert!(e.to_string().contains("b.txt"), "{e}");
        assert_eq!(
            Window::open(&work).unwrap().branch_tip("feat").unwrap(),
            before
        );
        assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "mine\n");
        let b = show(&work, &a.id).unwrap().agent;
        assert_eq!(b.state, AgentState::Ready);
        assert_eq!(
            git(&b.worktree, &["symbolic-ref", "--short", "HEAD"]),
            a.branch
        );
        // Changes to other files are no obstacle.
        git(&work, &["checkout", "--", "b.txt"]);
        fs::write(work.join("a.txt"), "local\n").unwrap();
        let (l, _) = land(&work, &a.id).unwrap();
        assert_eq!(l.state, AgentState::Landed);
        assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "feat 2\n");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "local\n");
    }

    #[test]
    fn a_landing_of_several_branches_can_be_put_back() {
        // What `land` does when a later part of a stack of reviews fails.
        let (_t, work) = repo();
        git(&work, &["branch", "x", "feat"]);
        git(&work, &["branch", "y", "feat"]);
        let ws = work.to_string_lossy().into_owned();
        let mark = workspace::undo_mark(&work, &ws).unwrap();
        for (b, p) in [("x", "feat"), ("y", "x")] {
            let op = Op::Adopt {
                branch: b.into(),
                parent: p.into(),
                base: None,
            };
            workspace::edit(&work, &ws, op, None, false).unwrap();
        }
        assert!(Window::open(&work).unwrap().tracks("y"));
        workspace::undo_since(&work, &ws, mark).unwrap();
        let w = Window::open(&work).unwrap();
        assert!(!w.tracks("x") && !w.tracks("y"));
        assert!(w.tracks("feat"));
        // Nothing more to put back.
        workspace::undo_since(&work, &ws, mark).unwrap();
        assert!(Window::open(&work).unwrap().tracks("feat"));
    }

    #[test]
    fn a_queued_landing_waits_as_landing_and_lands_when_the_queue_runs() {
        let (_t, work) = repo();
        let a = start_inline(&work, req("Add c", "printf 'c\\n' > c.txt"));
        workspace::set_activity(&work, workspace::Activity::AgentRunning, Some("agent:x")).unwrap();
        let (l, out) = land(&work, &a.id).unwrap();
        assert_eq!(out.outcome, RequestStatus::Queued);
        assert_eq!(l.state, AgentState::Landing);
        assert!(l.worktree.join("c.txt").exists(), "kept until it lands");
        // Not again, and no follow-ups, while it waits.
        assert_eq!(land(&work, &a.id).unwrap_err().code(), "not_ready");
        assert_eq!(
            reply(&work, &a.id, "more", Path::new("true"))
                .unwrap_err()
                .code(),
            "landing_queued"
        );
        assert_eq!(discard(&work, &a.id).unwrap_err().code(), "landing_queued");
        assert!(!Window::open(&work).unwrap().tracks(&a.branch));
        // The workspace goes idle: the queue runs and the agent lands.
        workspace::set_activity(&work, workspace::Activity::Idle, None).unwrap();
        let b = show(&work, &a.id).unwrap().agent;
        assert_eq!(b.state, AgentState::Landed, "{b:?}");
        assert_eq!(b.landed.as_ref().unwrap().outcome, RequestStatus::Applied);
        assert!(!b.worktree.exists());
        assert!(Window::open(&work).unwrap().tracks(&a.branch));
    }

    #[test]
    fn a_queued_landing_that_fails_puts_the_agent_back() {
        let (_t, work) = repo();
        let a = start_inline(&work, req("Add c", "printf 'c\\n' > c.txt"));
        // An agent works in the workspace's own checkout: the landing waits.
        workspace::set_activity(&work, workspace::Activity::AgentRunning, Some("agent:x")).unwrap();
        let (l, _) = land(&work, &a.id).unwrap();
        assert_eq!(l.state, AgentState::Landing);
        let landing = l.landed.unwrap();
        assert_eq!(landing.outcome, RequestStatus::Queued);
        // The request fails when it runs.
        let w = Window::open(&work).unwrap();
        let path = w
            .git_dir
            .join("agentvc")
            .join("requests")
            .join(format!("{}.json", landing.request_id));
        let mut r: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        r["status"] = json!("failed");
        r["reason"] = json!("restack conflict in b.txt");
        fs::write(&path, r.to_string()).unwrap();
        let b = show(&work, &a.id).unwrap().agent;
        assert_eq!(b.state, AgentState::Ready, "{b:?}");
        assert!(b.landed.is_none());
        assert_eq!(b.land_error.as_deref(), Some("restack conflict in b.txt"));
        assert!(b.worktree.join("c.txt").exists());
        assert_eq!(
            git(&b.worktree, &["symbolic-ref", "--short", "HEAD"]),
            a.branch
        );
    }

    #[test]
    fn failed_runner_reply_and_discard() {
        let (_t, work) = repo();
        let a = start_inline(&work, req("Break", "echo boom; exit 3"));
        assert_eq!(a.state, AgentState::Failed);
        assert!(
            a.error.as_deref().unwrap().contains("exited with 3"),
            "{:?}",
            a.error
        );
        assert!(matches!(
            land(&work, &a.id),
            Err(Error::Stack {
                code: "nothing_to_land",
                ..
            })
        ));
        // A reply starts another turn with the reply as the prompt.
        let dir = agent_dir(&work, &a.id).unwrap();
        update(&dir, |a| {
            a.command = Some("printf '%s\\n' \"$AGENTVC_AGENT_PROMPT\" > reply.txt".into());
            Ok(())
        })
        .unwrap();
        let r = reply(&work, &a.id, "try again", Path::new("true")).unwrap();
        assert_eq!(r.state, AgentState::Queued);
        let b = work_inline(&dir);
        assert_eq!(b.state, AgentState::Ready, "{b:?}");
        assert_eq!(
            fs::read_to_string(b.worktree.join("reply.txt")).unwrap(),
            "try again\n"
        );
        let d = discard(&work, &a.id).unwrap();
        assert_eq!(d.state, AgentState::Discarded);
        assert!(Window::open(&work).unwrap().branch_tip(&a.branch).is_none());
    }

    #[test]
    fn questions_wait_for_answers() {
        let (_t, work) = repo();
        let a = start(
            &work,
            &StartRequest {
                runner: None,
                permissions: None,
                exe: PathBuf::from("true"),
                ..req("Ask", "true")
            },
        );
        assert_eq!(a.unwrap().state, AgentState::Queued);
        let dir = agent_dir(&work, "ag1").unwrap();
        std::env::set_var(ENV_DIR, &dir);
        let d2 = dir.clone();
        let asker = std::thread::spawn(move || {
            let _ = d2;
            ask("Tabs or commas?").unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while read_agent(&dir).unwrap().question.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let q = read_agent(&dir).unwrap();
        assert_eq!(q.state, AgentState::Asking);
        assert_eq!(q.compute_urgency(), Some(1));
        assert!(matches!(
            answer(&work, "ag1", None, Some(true)),
            Err(Error::Stack {
                code: "reply_required",
                ..
            })
        ));
        answer(&work, "ag1", Some("Both"), None).unwrap();
        let said = read_agent(&agent_dir(&work, "ag1").unwrap())
            .unwrap()
            .messages;
        assert!(said.last().is_some_and(|m| m.answer && m.text == "Both"));
        assert_eq!(asker.join().unwrap(), "Both");

        let d3 = dir.clone();
        let approver = std::thread::spawn(move || {
            let _ = d3;
            approve("Bash", &json!({"command": "rm -rf build"})).unwrap()
        });
        while read_agent(&dir).unwrap().question.is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let q = read_agent(&dir).unwrap();
        assert_eq!(q.state, AgentState::NeedsApproval);
        assert_eq!(q.question.unwrap().text, "Bash rm -rf build");
        answer(&work, "ag1", Some("not now"), Some(false)).unwrap();
        let v = approver.join().unwrap();
        assert_eq!(v["behavior"], "deny");
        assert_eq!(v["message"], "not now");
        std::env::remove_var(ENV_DIR);
    }

    /// Git commands as an agent runs them (raw git, no identity needed).
    const GIT: &str = "git -c user.name=a -c user.email=a@a";

    #[test]
    fn branches_made_with_plain_git_land_as_a_stack() {
        let (_t, work) = repo();
        // What an agent asked for "a stack of PRs" did before it knew better.
        let script = format!(
            "{GIT} checkout -q -b one && echo 1 > one.txt && {GIT} add . && {GIT} commit -qm one && \
             {GIT} checkout -q -b two && echo 2 > two.txt && {GIT} add . && {GIT} commit -qm two && \
             {GIT} checkout -q -b three && echo 3 > three.txt"
        );
        let a = start_inline(&work, req("Three reviews", &script));
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        // The leftover change is committed on the branch it was made on.
        assert_eq!(a.stack, vec!["one", "two", "three"]);
        assert_eq!(a.result.as_ref().unwrap().files, 3);

        let (landed, _) = land(&work, &a.id).unwrap();
        assert_eq!(landed.landed.as_ref().unwrap().branch, "three");
        let w = Window::open(&work).unwrap();
        let parent = |b: &str| {
            w.state
                .branches
                .iter()
                .find(|t| t.name == b)
                .map(|t| t.parent.clone())
        };
        assert_eq!(parent("one").as_deref(), Some("feat"));
        assert_eq!(parent("two").as_deref(), Some("one"));
        assert_eq!(parent("three").as_deref(), Some("two"));
        // Its own branch never got a commit: gone, not left behind.
        assert!(w.branch_tip(&a.branch).is_none());
    }

    #[test]
    fn commit_review_stacks_reviews_and_discard_removes_them() {
        let (_t, work) = repo();
        let a = start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Two reviews", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, &a.id).unwrap();
        prepare_worktree(&dir, &a).unwrap();
        let wt = a.worktree.clone();
        let err = |r: Result<Review>| r.unwrap_err().code();
        assert_eq!(
            err(commit_review_in(&dir, "first", "First")),
            "nothing_to_commit"
        );
        fs::write(wt.join("x.txt"), "x\n").unwrap();
        assert_eq!(
            err(commit_review_in(&dir, "first", " ")),
            "message_required"
        );
        assert_eq!(
            err(commit_review_in(&dir, "feat", "Clash")),
            "branch_exists"
        );
        let r = commit_review_in(&dir, "First review", "Add x").unwrap();
        assert_eq!(r.branch, "first-review");
        assert_eq!(r.stack, vec!["first-review"]);
        fs::write(wt.join("y.txt"), "y\n").unwrap();
        let r = commit_review_in(&dir, "second", "Add y").unwrap();
        assert_eq!(r.stack, vec!["first-review", "second"]);
        assert_eq!(read_agent(&dir).unwrap().stack, r.stack);
        let msg = git(&wt, &["log", "-1", "--format=%B"]);
        assert!(msg.starts_with("Add y") && msg.contains(&a.id), "{msg}");

        let d = discard(&work, &a.id).unwrap();
        assert_eq!(d.state, AgentState::Discarded);
        let w = Window::open(&work).unwrap();
        for b in ["first-review", "second", a.branch.as_str()] {
            assert!(w.branch_tip(b).is_none(), "{b} left behind");
        }
    }

    #[test]
    fn a_working_agent_shows_its_time_and_changes_so_far() {
        let (_t, work) = repo();
        let a = start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Live", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, &a.id).unwrap();
        // The start returns before the worktree is there; its worker makes it.
        assert!(!a.worktree.exists());
        prepare_worktree(&dir, &a).unwrap();
        assert_eq!(
            git(&a.worktree, &["symbolic-ref", "--short", "HEAD"]),
            a.branch
        );
        update(&dir, |a| {
            a.state = AgentState::Running;
            a.seconds = 10;
            a.turn_started_at = Some(now() - 5);
            Ok(())
        })
        .unwrap();
        fs::write(a.worktree.join("b.txt"), "feat\nmore\n").unwrap();
        fs::write(a.worktree.join("new.txt"), "1\n2\n3\n").unwrap();
        let d = show(&work, &a.id).unwrap().agent;
        assert!(d.seconds >= 15, "{}", d.seconds);
        let r = d.result.unwrap();
        assert_eq!(r.files, 2, "{r:?}");
        assert_eq!(r.insertions, 4);
        let kinds: Vec<_> = r
            .changes
            .iter()
            .map(|c| (c.path.as_str(), c.kind.as_str()))
            .collect();
        assert!(kinds.contains(&("new.txt", "added")) && kinds.contains(&("b.txt", "modified")));
        assert!(r.changes.iter().all(|c| c.change.is_none()));
        // Committed, each file's change has a name; paths stay as they are.
        fs::write(a.worktree.join("naïve.txt"), "1\n").unwrap();
        let live = changes_of(&a, true);
        assert!(live.paths.contains(&"naïve.txt".to_string()), "{live:?}");
        git(&a.worktree, &["add", "-A"]);
        git(&a.worktree, &["commit", "-q", "-m", "work"]);
        let done = changes_of(&a, false);
        assert!(done.paths.contains(&"naïve.txt".to_string()), "{done:?}");
        assert_eq!((done.files, done.insertions), (3, 5));
        assert!(done.changes.iter().all(|c| c.change.is_some()));
        // Only the turn under way counts on read; the record is unchanged.
        assert_eq!(read_agent(&dir).unwrap().seconds, 10);
    }

    #[test]
    fn the_prompt_sends_stacks_through_agentvc() {
        assert!(SYSTEM_PROMPT.contains("commit_review"));
        assert!(SYSTEM_PROMPT.contains("do not run git commit"));
    }

    /// Start an agent and run its worker on another thread; returns once
    /// its runner (or check) is up, as `child_pid` says.
    fn start_in_background(
        work: &Path,
        req: StartRequest,
        until: impl Fn(&Agent) -> bool,
    ) -> (PathBuf, String, std::thread::JoinHandle<Agent>) {
        let a = start(
            work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req
            },
        )
        .unwrap();
        let dir = agent_dir(work, &a.id).unwrap();
        let d = dir.clone();
        let h = std::thread::spawn(move || work_inline(&d));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let cur = read_agent(&dir).unwrap();
            if cur.child_pid.is_some_and(pid_alive) && until(&cur) {
                break;
            }
            assert!(Instant::now() < deadline, "never started: {cur:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        (dir, a.id, h)
    }

    #[test]
    fn stop_kills_a_runner_that_ignores_sigterm() {
        let (_t, work) = repo();
        std::env::set_var("AGENTVC_AGENT_GRACE_MS", "200");
        let (_dir, id, h) = start_in_background(
            &work,
            req("Stubborn", "trap '' TERM; echo up; sleep 60"),
            |_| true,
        );
        let t = Instant::now();
        stop(&work, &id).unwrap();
        let b = h.join().unwrap();
        assert_eq!(b.state, AgentState::Stopped, "{b:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn a_running_check_can_be_stopped() {
        let (_t, work) = repo();
        let (_dir, id, h) = start_in_background(
            &work,
            StartRequest {
                check: Some("sleep 60".into()),
                ..req("Slow check", "printf 'x\\n' > x.txt")
            },
            |a| {
                a.last_step
                    .as_deref()
                    .is_some_and(|s| s.starts_with("Checking"))
            },
        );
        let t = Instant::now();
        stop(&work, &id).unwrap();
        let b = h.join().unwrap();
        assert_eq!(b.state, AgentState::Stopped, "{b:?}");
        assert!(b.tests.is_none(), "a stopped check is no result");
        assert!(t.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_discarded_agent_stays_discarded() {
        let (_t, work) = repo();
        let (dir, id, h) = start_in_background(&work, req("Doomed", "sleep 60"), |_| true);
        let d = discard(&work, &id).unwrap();
        assert_eq!(d.state, AgentState::Discarded);
        h.join().unwrap();
        let r = read_agent(&dir).unwrap();
        assert_eq!(r.state, AgentState::Discarded);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(r.worker_pid.is_none() && r.child_pid.is_none());
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("30s"), Some(30));
        assert_eq!(parse_duration("15m"), Some(900));
        assert_eq!(parse_duration("15"), Some(900));
        assert_eq!(parse_duration("4h"), Some(14400));
        assert_eq!(parse_duration("14d"), Some(14 * 86400));
        assert_eq!(parse_duration("0"), Some(0));
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(parse_duration("5w"), None);
        assert_eq!(human_duration(5400), "1h 30m");
        assert_eq!(human_duration(2), "2s");
    }

    #[test]
    fn a_quiet_runner_is_marked_stalled() {
        let (_t, work) = repo();
        git(&work, &["config", "agentvc.agents-stall-after", "1s"]);
        let (_dir, id, h) = start_in_background(&work, req("Quiet", "echo up; sleep 60"), |a| {
            a.state == AgentState::Running
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let a = loop {
            let l = list(&work, false).unwrap();
            let a = l.agents.into_iter().find(|a| a.id == id).unwrap();
            if a.stalled || Instant::now() > deadline {
                break a;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        assert!(a.stalled, "{a:?}");
        assert_eq!(a.urgency, Some(2));
        assert!(a.waiting_since.is_some());
        stop(&work, &id).unwrap();
        let b = h.join().unwrap();
        assert_eq!(b.state, AgentState::Stopped);
        // Not running any more: not stalled.
        let l = list(&work, false).unwrap();
        assert!(!l.agents.iter().any(|a| a.stalled));
    }

    #[test]
    fn a_turn_that_runs_too_long_is_stopped() {
        let (_t, work) = repo();
        git(&work, &["config", "agentvc.agents-turn-timeout", "1s"]);
        let (_dir, _id, h) = start_in_background(&work, req("Endless", "sleep 60"), |_| true);
        let t = Instant::now();
        let b = h.join().unwrap();
        assert_eq!(b.state, AgentState::Failed, "{b:?}");
        let e = b.error.unwrap_or_default();
        assert!(e.contains("agentvc.agents-turn-timeout"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    }

    #[test]
    fn closed_agents_move_to_the_archive_and_keep_their_ids() {
        let (_t, work) = repo();
        let (_dir, id, h) = start_in_background(&work, req("Old", "sleep 60"), |_| true);
        discard(&work, &id).unwrap();
        h.join().unwrap();
        assert!(list(&work, true).unwrap().agents.iter().any(|a| a.id == id));
        git(&work, &["config", "agentvc.agents-archive-after", "1s"]);
        std::thread::sleep(Duration::from_millis(2100));
        assert!(!list(&work, true).unwrap().agents.iter().any(|a| a.id == id));
        let dir = agent_dir(&work, &id).unwrap();
        assert!(
            dir.parent().unwrap().ends_with(ARCHIVE),
            "{}",
            dir.display()
        );
        assert_eq!(show(&work, &id).unwrap().agent.state, AgentState::Discarded);
        // A new agent does not reuse the archived one's id.
        let root = dir.parent().unwrap().parent().unwrap();
        let (next, _) = new_agent_dir(root, &[]).unwrap();
        assert!(parse_agent_id(&next).unwrap() > parse_agent_id(&id).unwrap());
    }

    #[test]
    fn machine_slots_count_live_workers_only() {
        let t = tempfile::tempdir().unwrap();
        let slots = t.path();
        let me = std::process::id();
        let mine = format!("{me}-ag1-0000000000000001");
        let other = Slot::take(slots, &format!("{me}-ag2-0000000000000002")).unwrap();
        // A worker that died long ago (pids this high are not handed out).
        fs::write(slots.join("4194303999-ag3-0000000000000003"), b"").unwrap();
        fs::write(slots.join("agent.lock"), b"").unwrap();
        assert_eq!(machine_busy(slots, &mine), 1);
        assert!(!slots.join("4194303999-ag3-0000000000000003").exists());
        drop(other);
        assert_eq!(machine_busy(slots, &mine), 0);
        assert!(slot_name(Path::new("/r/agents/ag7")).starts_with(&format!("{me}-ag7-")));
        assert_ne!(
            slot_name(Path::new("/r/agents/ag7")),
            slot_name(Path::new("/s/agents/ag7"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dead_workers_runner_is_killed_and_a_reply_starts_clean() {
        use std::os::unix::process::CommandExt;
        let (_t, work) = repo();
        let a = start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Orphan", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, &a.id).unwrap();
        // A runner whose worker was killed with -9: still running.
        let mut runner = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut gone = Command::new("true").spawn().unwrap();
        let dead = gone.id() as i64;
        gone.wait().unwrap();
        update(&dir, |r| {
            r.state = AgentState::Running;
            r.worker_pid = Some(dead);
            r.child_pid = Some(runner.id() as i64);
            Ok(())
        })
        .unwrap();
        let l = list(&work, false).unwrap();
        assert_eq!(l.agents[0].state, AgentState::Failed);
        let deadline = Instant::now() + Duration::from_secs(5);
        while runner.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the orphaned runner is still running"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn steps_reads_only_the_end_it_needs() {
        let (_t, work) = repo();
        let a = start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Chatty", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, &a.id).unwrap();
        for i in 0..3000 {
            add_step(&dir, "line", &format!("step {i} {}", "x".repeat(40)));
        }
        let all = steps(&dir, 0);
        let last = steps(&dir, 5);
        assert_eq!(last.len(), 5);
        assert_eq!(last.last().unwrap().text, all.last().unwrap().text);
        assert_eq!(last[0].text, all[all.len() - 5].text);
        // More than one 64 KiB window holds.
        let many = steps(&dir, 2500);
        assert_eq!(many.len(), 2500);
        assert_eq!(many[0].text, all[all.len() - 2500].text);
    }

    #[test]
    fn stream_json_updates_the_record() {
        let (_t, work) = repo();
        let script = r#"printf '%s\n' "$@" > "$AGENTVC_AGENT_DIR/args.txt"
echo '{"type":"system","subtype":"init","session_id":"s-1","permissionMode":"auto"}'
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/x.rs"}}]}}'
echo '{"type":"result","total_cost_usd":0.25,"num_turns":3,"is_error":false,"result":"Done: added x"}'"#;
        let a = start(
            &work,
            &StartRequest {
                runner: None,
                permissions: None,
                effort: Some("high".into()),
                exe: PathBuf::from("true"),
                ..req("Stream", "true")
            },
        );
        assert!(a.is_ok());
        let dir = agent_dir(&work, "ag1").unwrap();
        // Pretend to be Claude Code: a fake `claude` that prints stream-json.
        let fake = dir.join("fake-claude");
        fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
        update(&dir, |a| {
            a.runner = "claude".into();
            a.command = None;
            Ok(())
        })
        .unwrap();
        std::env::set_var(ENV_CLAUDE, &fake);
        let b = work_inline(&dir);
        std::env::remove_var(ENV_CLAUDE);
        assert_eq!(b.state, AgentState::Ready, "{b:?}");
        assert_eq!(b.session_id.as_deref(), Some("s-1"));
        assert_eq!(
            b.permissions.as_deref(),
            Some("auto"),
            "auto mode by default"
        );
        assert_eq!(b.claude_mode.as_deref(), Some("auto"));
        let args = fs::read_to_string(dir.join("args.txt")).unwrap();
        let args: Vec<&str> = args.lines().collect();
        let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
        assert_eq!(after("--permission-mode"), "auto");
        assert_eq!(after("--effort"), "high");
        let settings: Value = serde_json::from_str(after("--settings")).unwrap();
        assert!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("agent guard"));
        assert!(settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .contains(&json!("Bash(git push:*)")));
        assert_eq!(b.cost_usd, 0.25);
        assert_eq!(b.turns, 3);
        assert_eq!(b.last_step.as_deref(), Some("Edit src/x.rs"));
        assert_eq!(b.messages.last().unwrap().text, "Done: added x");
        let s = steps(&dir, 0);
        assert!(s.iter().any(|s| s.kind == "tool"));
        assert!(args.contains(&"--include-partial-messages"));
    }

    /// Settings of the workspace at `work` with these env files and setup.
    fn set_up_with(work: &Path, env_files: &[&str], setup: &str) {
        let new = AgentSettings {
            env_files: Some(env_files.iter().map(|s| s.to_string()).collect()),
            setup: Some(setup.into()),
            ..Default::default()
        };
        set_settings(work, None, new).unwrap();
    }

    fn started(work: &Path, prompt: &str, command: &str) -> PathBuf {
        let r = StartRequest {
            exe: PathBuf::from("true"),
            ..req(prompt, command)
        };
        let a = start(work, &r).unwrap();
        agent_dir(work, &a.id).unwrap()
    }

    /// `.env` files are ignored on the branch the agents start from.
    fn ignore_env(work: &Path) {
        fs::write(work.join(".gitignore"), ".env*\n*.key\n/out\n").unwrap();
        fs::create_dir_all(work.join("web")).unwrap();
        fs::write(work.join("web/index.html"), "hi\n").unwrap();
        git(work, &["add", "."]);
        git(work, &["commit", "--quiet", "-m", "ignore"]);
    }

    #[test]
    fn a_fresh_worktree_gets_local_files_its_setup_and_ports() {
        let (_t, work) = repo();
        ignore_env(&work);
        fs::write(work.join(".env"), "KEY=1\n").unwrap();
        fs::write(work.join("web/.env.local"), "WEB=1\n").unwrap();
        fs::create_dir_all(work.join("out")).unwrap();
        fs::write(work.join("out/.env"), "stale\n").unwrap();
        // Not ignored: it must not come along, or it would be committed.
        fs::write(work.join("local.properties"), "sdk=1\n").unwrap();
        set_up_with(
            &work,
            &[],
            "echo $AGENTVC_PORT > .env.port; test -d \"$AGENTVC_WORKSPACE_DIR/web\"",
        );
        let show = "cat .env web/.env.local > seen.txt; cat .env.port >> seen.txt; echo $AGENTVC_PORT >> seen.txt";
        let one = started(&work, "One", show);
        let two = started(&work, "Two", show);
        let a = work_inline(&one);
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        let p = a.port.unwrap();
        assert_eq!(
            fs::read_to_string(a.worktree.join("seen.txt")).unwrap(),
            format!("KEY=1\nWEB=1\n{p}\n{p}\n")
        );
        assert_eq!(a.result.unwrap().paths, vec!["seen.txt".to_string()]);
        assert!(!a.worktree.join("out").exists());
        let b = work_inline(&two);
        assert!(b.port.unwrap().abs_diff(p) >= PORTS);

        // The next turn neither sets up again nor changes ports.
        fs::remove_file(a.worktree.join(".env.port")).unwrap();
        reply(&work, &a.id, "more", Path::new("true")).unwrap();
        let a = work_inline(&one);
        assert_eq!(a.port, Some(p));
        assert!(!a.worktree.join(".env.port").exists());
    }

    #[test]
    fn a_failing_setup_stops_the_agent_until_a_reply_tries_again() {
        let (_t, work) = repo();
        ignore_env(&work);
        fs::write(work.join(".env"), "KEY=1\n").unwrap();
        fs::write(work.join("a.key"), "k\n").unwrap();
        let ok = work.parent().unwrap().join("ok");
        let setup = format!("echo no registry >&2; test -e '{}'", ok.display());
        set_up_with(&work, &["*.key", "a.txt2"], &setup);
        let dir = started(&work, "Go", "echo ran > ran.txt");
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Failed);
        let e = a.error.clone().unwrap();
        assert!(
            e.contains("setup failed") && e.contains("no registry"),
            "{e}"
        );
        assert!(!a.worktree.join("ran.txt").exists());
        assert!(a.child_pid.is_none() && a.worker_pid.is_none());
        // Named files replace the usual ones.
        assert!(a.worktree.join("a.key").exists() && !a.worktree.join(".env").exists());
        fs::write(&ok, "").unwrap();
        reply(&work, &a.id, "try again", Path::new("true")).unwrap();
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert!(a.worktree.join("ran.txt").exists());

        set_up_with(&work, &["none"], "sleep 30");
        let dir = started(&work, "Stop me", "echo ran > ran.txt");
        let d = dir.clone();
        let h = std::thread::spawn(move || work_inline(&d));
        let t = Instant::now();
        while read_agent(&dir).unwrap().child_pid.is_none() {
            assert!(t.elapsed() < Duration::from_secs(20), "never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let id = read_agent(&dir).unwrap().id;
        stop(&work, &id).unwrap();
        let a = h.join().unwrap();
        assert_eq!(a.state, AgentState::Stopped, "{a:?}");
        assert!(t.elapsed() < Duration::from_secs(20));
        assert!(!a.worktree.join("a.key").exists() && !a.worktree.join("ran.txt").exists());
        let bad = AgentSettings {
            env_files: Some(vec!["../x".into()]),
            ..Default::default()
        };
        assert_eq!(
            set_settings(&work, None, bad).unwrap_err().code(),
            "bad_setting"
        );
    }

    /// Settings where `review` is what the reviewer runs and `work` the
    /// agent, both given the prompt on stdin or in the environment.
    fn reviewed_with(work: &Path, agent: &str, review: &str) {
        let new = AgentSettings {
            runner: Some("command".into()),
            command: Some(format!(
                "if [ -n \"$AGENTVC_REVIEW\" ]; then {review}; else {agent}; fi"
            )),
            review: Some("agent".into()),
            ..Default::default()
        };
        set_settings(work, None, new).unwrap();
    }

    fn start_reviewed(work: &Path) -> PathBuf {
        let r = StartRequest {
            exe: PathBuf::from("true"),
            command: None,
            auto_land: Some(true),
            ..req("Write c", "")
        };
        let a = start(work, &r).unwrap();
        assert_eq!(a.reviewer.as_ref().unwrap().runner, "command");
        agent_dir(work, &a.id).unwrap()
    }

    #[test]
    fn a_second_agent_reviews_and_the_first_fixes_before_it_lands() {
        let (_t, work) = repo();
        reviewed_with(
            &work,
            // The first turn is wrong; given the comment, it is right.
            "case \"$AGENTVC_AGENT_PROMPT\" in *'should be good'*) echo good > c.txt;; *) echo bad > c.txt;; esac",
            r#"if grep -q good c.txt; then echo '{"summary":"Fine now.","settled":["c1"],"comments":[{"path":"c.txt","line":1,"minor":true,"body":"short"}]}'; else echo '{"comments":[{"path":"c.txt","line":1,"body":"should be good"}]}'; fi"#,
        );
        let dir = start_reviewed(&work);
        let a = work_inline(&dir);
        // The comment went back to the agent; nothing landed yet.
        assert_eq!(a.state, AgentState::Queued, "{a:?}");
        assert_eq!(a.messages.last().unwrap().from, "reviewer");
        assert_eq!(a.review_rounds, 1);
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Landed, "{a:?}");
        use crate::comments::{self, State, Target};
        assert_eq!(comments::get(&work, "c1").unwrap().state, State::Resolved);
        // What is small doesn't hold it up, and is on the branch it landed on.
        let on = Target::branch(&a.workspace, &a.landed.unwrap().branch);
        let small = comments::get(&work, "c2").unwrap();
        assert_eq!((small.state, &small.target), (State::Open, &on));
        assert_eq!(small.current.unwrap().start, 1);
        let r = comments::ai_review(&work, &on).unwrap().unwrap();
        assert_eq!(r.summary.as_deref(), Some("Fine now."));
    }

    #[test]
    fn work_the_reviewer_is_not_happy_with_waits_for_a_person() {
        let (_t, work) = repo();
        reviewed_with(
            &work,
            "echo x >> c.txt",
            r#"echo '{"comments":[{"path":"c.txt","line":1,"body":"no"}]}'"#,
        );
        let dir = start_reviewed(&work);
        for _ in 0..MAX_REVIEW_ROUNDS {
            assert_eq!(work_inline(&dir).state, AgentState::Queued);
        }
        let a = work_inline(&dir);
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert!(a.land_error.as_deref().unwrap().contains("still sees 3"));
        assert_eq!(a.compute_urgency(), Some(4));
        // A person's word starts the count again.
        let a = reply(&work, &a.id, "never mind the reviewer", Path::new("true")).unwrap();
        assert_eq!(a.review_rounds, 0);

        // No review is not a good review.
        reviewed_with(&work, "echo x > c.txt", "exit 3");
        let a = work_inline(&start_reviewed(&work));
        assert_eq!(a.state, AgentState::Ready);
        assert!(a.land_error.as_deref().unwrap().contains("not reviewed"));

        // Stopping while it is reviewed.
        reviewed_with(&work, "echo x > c.txt", "sleep 30");
        let dir = start_reviewed(&work);
        let d = dir.clone();
        let h = std::thread::spawn(move || work_inline(&d));
        let t = Instant::now();
        loop {
            let a = read_agent(&dir).unwrap();
            if a.child_pid.is_some() && a.last_step.is_some_and(|s| s.starts_with(IN_REVIEW)) {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "never reviewed");
            std::thread::sleep(Duration::from_millis(20));
        }
        stop(&work, &read_agent(&dir).unwrap().id).unwrap();
        let a = h.join().unwrap();
        assert_eq!(a.state, AgentState::Stopped, "{a:?}");
        assert!(t.elapsed() < Duration::from_secs(20));
    }

    /// Start `command` and run its worker in a thread until its runner is up.
    fn running(work: &Path, command: &str) -> (PathBuf, std::thread::JoinHandle<Agent>) {
        start(
            work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Steer me", command)
            },
        )
        .unwrap();
        let dir = agent_dir(work, "ag1").unwrap();
        let d = dir.clone();
        let h = std::thread::spawn(move || work_inline(&d));
        let deadline = Instant::now() + Duration::from_secs(20);
        while read_agent(&dir).unwrap().child_pid.is_none() {
            assert!(Instant::now() < deadline, "never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        (dir, h)
    }

    #[test]
    fn a_message_now_interrupts_the_turn_and_it_goes_on_with_it() {
        let (_t, work) = repo();
        let (dir, h) = running(&work, "echo x > x.txt; sleep 30");
        let t = Instant::now();
        let a = reply_with(
            &work,
            "ag1",
            "wrong file, stop that",
            Path::new("true"),
            true,
        )
        .unwrap();
        assert_eq!(a.messages.last().unwrap().text, "wrong file, stop that");
        let b = h.join().unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(15),
            "the runner was interrupted"
        );
        // Not failed, not stopped: queued for the next turn with the message.
        assert_eq!(b.state, AgentState::Queued, "{b:?}");
        assert_eq!(b.pending_reply.as_deref(), Some("wrong file, stop that"));
        assert!(!b.steer && b.error.is_none());
        // What it did so far is kept.
        assert!(b
            .result
            .as_ref()
            .is_some_and(|r| r.paths.contains(&"x.txt".to_string())));
        let _ = dir;
    }

    #[test]
    fn a_message_while_it_works_waits_for_the_end_of_the_turn() {
        let (_t, work) = repo();
        let (dir, h) = running(&work, "sleep 1; echo done > y.txt");
        reply(&work, "ag1", "then add tests", Path::new("true")).unwrap();
        let b = h.join().unwrap();
        assert_eq!(b.state, AgentState::Queued, "{b:?}");
        assert_eq!(b.pending_reply.as_deref(), Some("then add tests"));
        assert!(b
            .result
            .as_ref()
            .is_some_and(|r| r.paths.contains(&"y.txt".to_string())));
        // Stop drops a message still waiting for its turn.
        stop(&work, "ag1").unwrap();
        let c = work_inline(&dir);
        assert_eq!(c.state, AgentState::Stopped, "{c:?}");
        assert_eq!(c.pending_reply, None);
    }

    #[test]
    fn tool_calls_keep_their_whole_command_and_output() {
        let (_t, work) = repo();
        // A long heredoc command and a long output, which the steps list
        // shortens and `tool_call` gives in full.
        let long = "x".repeat(10_000);
        let call = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu1","name":"Bash",
            "input":{"command": format!("cat > a.py <<'EOF'\n{long}\nEOF"), "description":"Write the probe"}}]}});
        let out = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","is_error":true,
            "content":[{"type":"text","text": format!("{long}\nexit=1")}]}]}});
        start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                ..req("Tools", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, "ag1").unwrap();
        let mut st = Stream::default();
        on_stream_line(&dir, &call.to_string(), &mut st);
        on_stream_line(&dir, &out.to_string(), &mut st);
        let d = show(&work, "ag1").unwrap();
        let t = d.steps.iter().find(|s| s.kind == "tool").unwrap();
        assert_eq!(t.tool.as_deref(), Some("Bash"));
        assert_eq!(t.id.as_deref(), Some("tu1"));
        assert!(t.cut, "a 10 KB command is shortened in the list");
        let o = d.steps.iter().find(|s| s.kind == "output").unwrap();
        assert!(o.error && o.cut && o.text.ends_with("exit=1"), "{o:?}");
        assert!(o.text.len() < 4000);
        let full = tool_call(&work, "ag1", "tu1").unwrap();
        let cmd = full.call.unwrap().input.unwrap()["command"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(cmd.contains(&long) && cmd.ends_with("EOF"));
        assert_eq!(full.output.unwrap().text, format!("{long}\nexit=1"));
        assert_eq!(
            tool_call(&work, "ag1", "nope").unwrap_err().code(),
            "no_tool_call"
        );
    }

    #[test]
    fn replies_stream_in_and_each_text_joins_the_conversation() {
        let (_t, work) = repo();
        // Two texts around a tool call, streamed in pieces; the result
        // repeats the last one. Halfway, the stream is copied for the test.
        let script = r###"d="$AGENTVC_AGENT_DIR"
echo '{"type":"system","subtype":"init","session_id":"s-2"}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Looking "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"first."}}}'
echo '{"type":"stream_event","event":{"type":"content_block_stop","index":0}}'
sleep 0.2; cp "$d/live.md" "$d/seen.md"
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Looking first."}]}}'
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.txt"}}]}}'
echo '{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[{"type":"text","text":"subagent chatter"}]}}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"## Done"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_stop","index":0}}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"## Done"}]}}'
echo '{"type":"result","total_cost_usd":0.1,"num_turns":2,"is_error":false,"result":"## Done"}'"###;
        start(
            &work,
            &StartRequest {
                runner: None,
                exe: PathBuf::from("true"),
                ..req("Stream", "true")
            },
        )
        .unwrap();
        let dir = agent_dir(&work, "ag1").unwrap();
        let fake = dir.join("fake-claude");
        fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
        update(&dir, |a| {
            a.runner = "claude".into();
            a.command = None;
            Ok(())
        })
        .unwrap();
        std::env::set_var(ENV_CLAUDE, &fake);
        let b = work_inline(&dir);
        std::env::remove_var(ENV_CLAUDE);
        assert_eq!(b.state, AgentState::Ready, "{b:?}");
        assert_eq!(
            fs::read_to_string(dir.join("seen.md")).unwrap(),
            "Looking first."
        );
        let said: Vec<(&str, &str)> = b
            .messages
            .iter()
            .map(|m| (m.from.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("you", "Stream"),
                ("agent", "Looking first."),
                ("agent", "## Done")
            ]
        );
        assert!(live_text(&dir).is_none(), "nothing streams once it stopped");
    }

    /// A workspace with an ignored `target/` holding a build output.
    fn with_build_folder(work: &Path) {
        let exclude = PathBuf::from(git(work, &["rev-parse", "--git-common-dir"]).trim());
        let exclude = if exclude.is_absolute() {
            exclude
        } else {
            work.join(exclude)
        }
        .join("info");
        fs::create_dir_all(&exclude).unwrap();
        fs::write(exclude.join("exclude"), "target/\n").unwrap();
        fs::create_dir_all(work.join("target/debug")).unwrap();
        fs::write(work.join("target/debug/app"), "built\n").unwrap();
    }

    fn seed_with(work: &Path, mode: &str) {
        set_settings(
            work,
            None,
            AgentSettings {
                seed: Some(mode.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn agent_worktrees_start_with_the_workspaces_build_folders() {
        let (_t, work) = repo();
        with_build_folder(&work);
        seed_with(&work, "copy");
        let a = start_inline(
            &work,
            req("Warm", "test -f target/debug/app && echo warm > w.txt"),
        );
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert_eq!(
            fs::read_to_string(a.worktree.join("w.txt")).unwrap(),
            "warm\n"
        );
        // The build output is the agent's own copy, never committed.
        assert_eq!(a.result.as_ref().unwrap().files, 1);
        fs::write(a.worktree.join("target/debug/app"), "rebuilt\n").unwrap();
        assert_eq!(
            fs::read_to_string(work.join("target/debug/app")).unwrap(),
            "built\n"
        );
        let dir = agent_dir(&work, &a.id).unwrap();
        let said: Vec<String> = steps(&dir, 50).into_iter().map(|s| s.text).collect();
        assert!(
            said.iter().any(|t| t.starts_with("Seeded target")),
            "{said:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hardlink_seeding_shares_files_and_off_seeds_nothing() {
        use std::os::unix::fs::MetadataExt;
        let (_t, work) = repo();
        with_build_folder(&work);
        seed_with(&work, "hardlink");
        let a = start_inline(&work, req("Linked", "true"));
        let ino = |p: &Path| fs::metadata(p).unwrap().ino();
        let theirs = a.worktree.join("target/debug/app");
        // A copy-on-write filesystem clones instead; either way it is there.
        assert!(theirs.exists());
        if !crate::view::reflinks_supported(&a.worktree).is_ok() && !cfg!(target_os = "macos") {
            assert_eq!(ino(&theirs), ino(&work.join("target/debug/app")));
        }

        seed_with(&work, "off");
        let b = start_inline(&work, req("Cold", "true"));
        assert!(!b.worktree.join("target").exists());
        assert_eq!(
            set_settings(
                &work,
                None,
                AgentSettings {
                    seed_paths: Some(vec!["../elsewhere".into()]),
                    ..Default::default()
                }
            )
            .unwrap_err()
            .code(),
            "bad_setting"
        );
    }

    #[cfg(unix)]
    #[test]
    fn with_the_build_lock_on_checks_wait_and_build_tools_are_wrapped() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                build_lock: Some(true),
                build_commands: Some(vec!["mytool".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        // The runner sees a shim for its build tool first on PATH, and the
        // guard hook hears which tools take the lock.
        let a = start(
            &work,
            &StartRequest {
                exe: PathBuf::from("true"),
                check: Some("echo checked".into()),
                ..req(
                    "Build",
                    "command -v mytool > which.txt; echo \"$AGENTVC_BUILD_TOOLS\" > tools.txt",
                )
            },
        )
        .unwrap();
        assert_eq!(a.build_lock.as_deref(), Some(&["mytool".to_string()][..]));
        let dir = agent_dir(&work, &a.id).unwrap();
        // Someone else is building: the check waits for them.
        let w = Window::open(&work).unwrap();
        let path = crate::buildlock::lock_path(&w);
        let held = crate::buildlock::hold(&path, "someone: make", None, |_, _| {}).unwrap();
        let d = dir.clone();
        let worker = std::thread::spawn(move || work_inline(&d));
        let t = Instant::now();
        loop {
            let now = read_agent(&dir).unwrap();
            if now
                .last_step
                .as_deref()
                .is_some_and(|s| s.starts_with("Waiting for the build lock"))
            {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "{now:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(read_agent(&dir).unwrap().tests.is_none());
        drop(held);
        let a = worker.join().unwrap();
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert!(a.tests.as_ref().unwrap().passed);
        let which = fs::read_to_string(a.worktree.join("which.txt")).unwrap();
        assert_eq!(which.trim(), dir.join("bin/mytool").to_string_lossy());
        assert_eq!(
            fs::read_to_string(a.worktree.join("tools.txt"))
                .unwrap()
                .trim(),
            "mytool"
        );
    }

    #[test]
    fn codex_gets_model_and_reasoning_effort() {
        let t = tempfile::tempdir().unwrap();
        let fake = t.path().join("fake-codex");
        fs::write(&fake, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
        let run = |effort: &str| {
            let out = Command::new("sh")
                .arg("-c")
                .arg(CODEX)
                .env("AGENTVC_CODEX", &fake)
                .env("AGENTVC_AGENT_MODEL", "gpt-5.1-codex")
                .env("AGENTVC_AGENT_EFFORT", effort)
                .env("AGENTVC_AGENT_PROMPT", "do it")
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(
            run("high").lines().collect::<Vec<_>>(),
            [
                "exec",
                "--full-auto",
                "-m",
                "gpt-5.1-codex",
                "-c",
                "model_reasoning_effort=\"high\"",
                "do it"
            ]
        );
        assert!(!run("").contains("model_reasoning_effort"));
    }

    #[test]
    fn effort_must_be_a_known_level() {
        let bad = AgentSettings {
            effort: Some("ultra".into()),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let ok = AgentSettings {
            effort: Some("xhigh".into()),
            ..Default::default()
        };
        assert!(ok.validate().is_ok());
    }

    /// `feat` also changes a.txt, and origin/main changes the same line.
    fn conflicting(work: &Path) -> crate::stack::HandOff {
        fs::write(work.join("a.txt"), "feat\n").unwrap();
        git(work, &["commit", "--quiet", "-am", "edit a on feat"]);
        let t = work.parent().unwrap();
        let other = t.join("other");
        git(
            t,
            &[
                "clone",
                "--quiet",
                t.join("origin.git").to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        fs::write(other.join("a.txt"), "main\n").unwrap();
        git(&other, &["commit", "--quiet", "-am", "edit a on main"]);
        git(&other, &["push", "--quiet", "origin", "main"]);
        git(work, &["fetch", "--quiet", "origin"]);
        let mut w = Window::open(work).unwrap();
        let old = w.branch_tip("feat").unwrap();
        w.hand_off = true;
        let r = w.restack(None, false).unwrap();
        assert!(r.conflict.is_none());
        assert_eq!(r.handed_off.len(), 1, "{r:?}");
        let h = r.handed_off[0].clone();
        assert_eq!(h.branch, "feat");
        assert_eq!(h.old, old);
        assert_eq!(h.paths, vec!["a.txt"]);
        assert_eq!(h.subject, "edit a on feat");
        // Nothing moved: the branch waits for its resolution.
        assert_eq!(Window::open(work).unwrap().branch_tip("feat").unwrap(), old);
        h
    }

    fn resolve_inline(work: &Path, h: &crate::stack::HandOff) -> Agent {
        let ws = workspace::find_local(&Window::open(work).unwrap(), &work.to_string_lossy())
            .unwrap()
            .record
            .id;
        let a = start_resolve(work, &ws, h, Path::new("true")).unwrap();
        assert_eq!(a.mode, Mode::Resolve);
        // The same conflict again reuses the agent.
        assert_eq!(
            start_resolve(work, &ws, h, Path::new("true")).unwrap().id,
            a.id
        );
        let text = fs::read_to_string(a.worktree.join("a.txt")).unwrap();
        assert!(
            text.contains("<<<<<<< ") && text.contains(">>>>>>> "),
            "{text}"
        );
        assert!(a.prompt.contains("a.txt") && a.prompt.contains("edit a on feat"));
        work_inline(&agent_dir(work, &a.id).unwrap())
    }

    #[test]
    fn a_resolve_agent_finishes_the_restack_once_landed() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("printf 'main and feat\\n' > a.txt".into()),
                check: Some("grep -q feat a.txt".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let h = conflicting(&work);
        let a = resolve_inline(&work, &h);
        assert_eq!(a.state, AgentState::Ready, "{a:?}");
        assert!(a.markers_left.is_empty());
        assert!(a.tests.as_ref().unwrap().passed);
        assert!(!list(&work, false).unwrap().agents[0].stale);

        let (landed, out) = land(&work, &a.id).unwrap();
        assert_eq!(out.outcome, RequestStatus::Applied, "{out:?}");
        assert_eq!(landed.state, AgentState::Landed);
        let w = Window::open(&work).unwrap();
        let tip = w.branch_tip("feat").unwrap();
        let main = w.repo.rev("origin/main").unwrap();
        // Both commits on the new main, the resolved one with its message.
        assert_eq!(git(&work, &["rev-parse", &format!("{tip}~2")]), main);
        assert_eq!(
            git(&work, &["log", "-1", "--format=%s", &tip]),
            "edit a on feat"
        );
        assert_eq!(
            git(&work, &["show", &format!("{tip}:a.txt")]),
            "main and feat"
        );
        assert_eq!(w.state.branches[0].parent_rev, main);
        assert!(w.branch_tip(&a.branch).is_none());
    }

    #[test]
    fn markers_left_fail_the_resolution_and_a_moved_branch_is_refused() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("true".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let h = conflicting(&work);
        let a = resolve_inline(&work, &h);
        assert_eq!(a.state, AgentState::Failed);
        assert_eq!(a.markers_left, vec!["a.txt"]);
        let e = land(&work, &a.id).unwrap_err();
        assert_eq!(e.code(), "unresolved_conflicts");

        // A resolution for a branch that moved on is refused.
        fs::write(a.worktree.join("a.txt"), "fixed\n").unwrap();
        git(&a.worktree, &["commit", "--quiet", "-am", "fix"]);
        fs::write(work.join("c.txt"), "more\n").unwrap();
        git(&work, &["add", "c.txt"]);
        git(&work, &["commit", "--quiet", "-m", "more"]);
        assert!(list(&work, false).unwrap().agents[0].stale);
        let e = land(&work, &a.id).unwrap_err();
        assert_eq!(e.code(), "branch_moved");
    }

    #[test]
    fn resolve_edits_start_agents_unless_conflicts_are_manual() {
        let (_t, work) = repo();
        set_settings(
            &work,
            None,
            AgentSettings {
                runner: Some("command".into()),
                command: Some("true".into()),
                conflicts: Some("manual".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let _ = conflicting(&work);
        let ws = work.to_string_lossy().into_owned();
        // Manual: stops in the workspace, as keep_conflicts.
        let out = workspace::edit_full(
            &work,
            &ws,
            Op::Restack { branch: None },
            None,
            false,
            workspace::OnConflict::Resolve,
        )
        .unwrap();
        let v = out.result.unwrap();
        assert_eq!(v["conflict"]["branch"], "feat", "{v}");
        assert!(v.get("resolving").is_none());
        workspace::finish(&work, &ws, true).unwrap();

        // Agent (the default): the branch is handed to an agent.
        let mut s = settings(&work, None).unwrap().settings;
        s.conflicts = None;
        set_settings(&work, None, s).unwrap();
        assert!(resolves_conflicts(&Window::open(&work).unwrap()));
        let out = workspace::edit_full(
            &work,
            &ws,
            Op::Restack { branch: None },
            None,
            false,
            workspace::OnConflict::Resolve,
        )
        .unwrap();
        let v = out.result.unwrap();
        assert!(v["conflict"].is_null(), "{v}");
        assert_eq!(v["resolving"][0]["branch"], "feat", "{v}");
        let id = v["resolving"][0]["agent"].as_str().unwrap().to_string();
        let a = read_agent(&agent_dir(&work, &id).unwrap()).unwrap();
        assert_eq!(a.mode, Mode::Resolve);
        let _ = discard(&work, &id);
        // Settings refuse anything else.
        let bad = set_settings(
            &work,
            None,
            AgentSettings {
                conflicts: Some("sometimes".into()),
                ..Default::default()
            },
        );
        assert_eq!(bad.unwrap_err().code(), "bad_setting");
    }
}
