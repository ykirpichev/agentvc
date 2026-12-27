//! Agents open in the person's editor: Claude Code sessions in a VS Code or
//! Cursor window, working in a workspace of the stack (not agents the
//! control center started).
//!
//! Their hooks (`agentvc hook ...`, installed by `agentvc hooks` or the
//! Claude Code plugin) report each session here: `SessionStart` and `Stop`
//! mark it idle, `UserPromptSubmit` and each tool call mark it working,
//! `SessionEnd` removes it. While a session is idle, `agentvc hook watch`
//! (an `asyncRewake` hook started at `SessionStart` and at each `Stop`)
//! waits in the background, and when feedback arrives for its branch it
//! exits with code 2, which wakes the session with the feedback as its
//! next message.
//!
//! Feedback is review comments sent to an agent (the comments store) and
//! failing PR checks (notes here). A branch whose checks fail while such a
//! session works on it gets a note instead of a headless fix agent
//! ([`crate::agent::auto_fix_checks`]); when the session has not taken the
//! note after a while (`agentvc.agent-editor-wait`, minutes), a headless
//! agent starts after all.
//!
//! The file is `$AGENTVC_HOME/spaces/<space id>/editor-agents.json` (next
//! to `comments.json`), or `<git common dir>/agentvc/editor-agents.json`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, IoContext, Result};
use crate::space::now;
use crate::stack::Window;

const STORE_VERSION: u32 = 1;
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// A working session that sent nothing for this long is gone (seconds).
const WORKING_FRESH: i64 = 30 * 60;
/// An idle session without a watcher counts this long (seconds).
const IDLE_FRESH: i64 = 10 * 60;
/// Records nobody heard from in this long are dropped (seconds).
const FORGET: i64 = 24 * 3600;
/// How long a failing-checks note waits for its session by default
/// (minutes) before a headless agent takes over.
pub const DEFAULT_WAIT_MINUTES: i64 = 10;
/// How long `agentvc hook watch` waits at most (seconds); the hook's
/// timeout is a little longer.
pub const WATCH_SECS: u64 = 12 * 3600 - 120;
/// The timeout written into the watch hook's settings (seconds).
pub const WATCH_TIMEOUT: u64 = 12 * 3600;

/// What a session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Working,
    Idle,
}

/// One agent session open in an editor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorAgent {
    /// The client's session id.
    pub session: String,
    /// `claude-code` or `cursor`.
    pub client: String,
    /// The workspace it works in (id).
    pub workspace: String,
    /// The workspace's folder.
    pub path: PathBuf,
    /// The branch checked out there when it was last heard from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub state: SessionState,
    pub started_at: i64,
    pub seen_at: i64,
    /// The pid of `agentvc hook watch` waiting to wake it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watcher: Option<i64>,
}

impl EditorAgent {
    /// Whether the session is still there: its watcher waits, or it was
    /// heard from lately.
    pub fn live(&self, at: i64) -> bool {
        if self.watcher.is_some_and(crate::run::pid_alive) {
            return true;
        }
        let fresh = match self.state {
            SessionState::Working => WORKING_FRESH,
            SessionState::Idle => IDLE_FRESH,
        };
        at - self.seen_at < fresh
    }

    /// Whether feedback can wake it now (it waits idle with a watcher) or
    /// it gets it at its next step (it works).
    pub fn reachable(&self) -> bool {
        self.state == SessionState::Working || self.watcher.is_some_and(crate::run::pid_alive)
    }

    /// The branch checked out in its folder now, else the one last heard.
    pub fn current_branch(&self) -> Option<String> {
        Window::open(&self.path)
            .ok()
            .and_then(|w| w.current_branch())
            .or_else(|| self.branch.clone())
    }

    /// How to name it to a person.
    pub fn label(&self) -> String {
        match self.client.as_str() {
            "cursor" => "the Cursor agent".into(),
            _ => "the Claude Code session".into(),
        }
    }
}

/// Feedback for a session that is not a review comment: failing checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// `nN`.
    pub id: String,
    pub workspace: String,
    pub branch: String,
    /// `checks`.
    pub kind: String,
    /// What the session is told.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The session it went to.
    pub session: String,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    /// `hook` (a tool call), `stop` (end of a turn), `wake` (woke it while
    /// idle), `prompt` (with the person's next message) or `mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_via: Option<String>,
    /// Handed to a headless agent instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
}

impl Note {
    pub fn pending(&self) -> bool {
        self.delivered_at.is_none() && !self.withdrawn
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    version: u32,
    #[serde(default)]
    next_note: u64,
    #[serde(default)]
    sessions: Vec<EditorAgent>,
    #[serde(default)]
    notes: Vec<Note>,
}

fn err(code: &'static str, message: impl Into<String>) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: None,
    }
}

/// The editor-agents file of the space `w` belongs to.
pub fn store_path(w: &Window) -> PathBuf {
    if let (Some(sp), Some(home)) = (crate::checkouts::describe(w), crate::checkouts::home()) {
        return home.join("spaces").join(sp.id).join("editor-agents.json");
    }
    w.common_dir.join("agentvc").join("editor-agents.json")
}

fn read_store(file: &Path) -> Result<Store> {
    match fs::read_to_string(file) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| {
            err(
                "bad_editor_file",
                format!("{} is not an editor-agents file: {e}", file.display()),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store {
            version: STORE_VERSION,
            ..Default::default()
        }),
        Err(e) => Err(e).at(file),
    }
}

fn change<T>(file: &Path, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let dir = file.parent().expect("has a parent");
    fs::create_dir_all(dir).at(dir)?;
    let lock = dir.join("editor-agents.lock");
    let _held = match crate::filelock::acquire(&lock, LOCK_WAIT, Duration::from_millis(20))? {
        Ok(l) => l,
        Err(_) => {
            return Err(err(
                "editor_locked",
                format!("{} is locked by another command; try again", lock.display()),
            ))
        }
    };
    let mut s = read_store(file)?;
    let out = f(&mut s)?;
    s.version = STORE_VERSION;
    let tmp = dir.join(format!(".editor-agents.json.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(&s).expect("serializes") + "\n";
    fs::write(&tmp, text).at(&tmp)?;
    fs::rename(&tmp, file).at(file)?;
    Ok(out)
}

/// Whether this process runs inside an agent agentvc started (control
/// center or `agentvc run`): those are not editor sessions.
fn inside_headless_agent() -> bool {
    std::env::var_os(crate::agent::ENV_DIR).is_some()
        || std::env::var("AGENTVC_AGENT").is_ok_and(|v| !v.is_empty())
}

fn session_of(input: &Value) -> Option<String> {
    input
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

fn cwd_of(input: &Value, fallback: &Path) -> PathBuf {
    input
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

/// Record what a hook event says about the editor session it came from.
/// `client` is `claude-code` or `cursor`. Sessions of headless agents,
/// and folders that are not a workspace, record nothing. Returns the
/// session as recorded (`None` when it ended or is not one).
pub fn observe(
    event: &str,
    input: &Value,
    fallback_cwd: &Path,
    client: &str,
) -> Result<Option<EditorAgent>> {
    if inside_headless_agent() {
        return Ok(None);
    }
    let Some(session) = session_of(input) else {
        return Ok(None);
    };
    let state = match event {
        "session-start" | "stop" => SessionState::Idle,
        "user-prompt-submit" | "post-tool-use" => SessionState::Working,
        "session-end" => {
            let cwd = cwd_of(input, fallback_cwd);
            let Ok(w) = Window::open(&cwd) else {
                return Ok(None);
            };
            let file = store_path(&w);
            if !file.exists() {
                return Ok(None);
            }
            change(&file, |s| {
                s.sessions.retain(|x| x.session != session);
                Ok(())
            })?;
            return Ok(None);
        }
        _ => return Ok(None),
    };
    let cwd = cwd_of(input, fallback_cwd);
    let w = match Window::open(&cwd) {
        Ok(w) => w,
        Err(Error::NotGitRepo(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let file = store_path(&w);
    let at = now();
    let known = read_store(&file)
        .ok()
        .and_then(|s| s.sessions.into_iter().find(|x| x.session == session));
    let (workspace, path) = match &known {
        Some(k) if crate::stack::canon(&k.path) == crate::stack::canon(w.path()) => {
            (k.workspace.clone(), k.path.clone())
        }
        _ => {
            // New here: a workspace, and not a control-center agent's worktree.
            let top = crate::stack::canon(w.path());
            let Ok(l) = crate::workspace::find_local(&w, &top.to_string_lossy()) else {
                return Ok(None);
            };
            if crate::comments::targets_at(&cwd).0.is_some() {
                return Ok(None);
            }
            (l.record.id, top)
        }
    };
    let branch = w.current_branch();
    change(&file, |s| {
        s.sessions.retain(|x| {
            x.session == session
                || at - x.seen_at < FORGET
                || x.watcher.is_some_and(crate::run::pid_alive)
        });
        let rec = match s.sessions.iter_mut().find(|x| x.session == session) {
            Some(r) => r,
            None => {
                s.sessions.push(EditorAgent {
                    session: session.clone(),
                    client: client.to_string(),
                    workspace: workspace.clone(),
                    path: path.clone(),
                    branch: None,
                    state,
                    started_at: at,
                    seen_at: at,
                    watcher: None,
                });
                s.sessions.last_mut().expect("just pushed")
            }
        };
        rec.workspace = workspace;
        rec.path = path;
        rec.branch = branch;
        rec.state = state;
        rec.seen_at = at;
        Ok(Some(rec.clone()))
    })
}

/// The live editor sessions of the space `w` belongs to, newest first.
pub fn list(w: &Window) -> Result<Vec<EditorAgent>> {
    let at = now();
    let mut out: Vec<EditorAgent> = read_store(&store_path(w))?
        .sessions
        .into_iter()
        .filter(|s| s.live(at))
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.seen_at));
    Ok(out)
}

/// The editor session working on `branch` of `workspace` that feedback
/// can reach (see [`EditorAgent::reachable`]), newest first. `w` is any
/// window of the space.
pub fn attached(w: &Window, workspace: &str, branch: &str) -> Option<EditorAgent> {
    list(w).ok()?.into_iter().find(|s| {
        s.workspace == workspace && s.reachable() && s.current_branch().as_deref() == Some(branch)
    })
}

/// Queue failing checks of `branch` for editor session `session`.
#[allow(clippy::too_many_arguments)]
pub fn queue_checks(
    w: &Window,
    workspace: &str,
    branch: &str,
    pr: u64,
    head: &str,
    text: String,
    session: &str,
) -> Result<Note> {
    change(&store_path(w), |s| {
        // An older note about the same branch is superseded.
        for n in s
            .notes
            .iter_mut()
            .filter(|n| n.workspace == workspace && n.branch == branch && n.pending())
        {
            n.withdrawn = true;
        }
        s.next_note += 1;
        let n = Note {
            id: format!("n{}", s.next_note),
            workspace: workspace.to_string(),
            branch: branch.to_string(),
            kind: "checks".into(),
            text,
            pr: Some(pr),
            head: Some(head.to_string()),
            session: session.to_string(),
            at: now(),
            delivered_at: None,
            delivered_via: None,
            withdrawn: false,
        };
        // Keep the file small.
        let keep = s.notes.len().saturating_sub(200);
        s.notes.drain(..keep);
        s.notes.push(n.clone());
        Ok(n)
    })
}

/// Note `id` as stored.
pub fn note(w: &Window, id: &str) -> Option<Note> {
    read_store(&store_path(w))
        .ok()?
        .notes
        .into_iter()
        .find(|n| n.id == id)
}

/// Take note `id` back (a headless agent gets it). Returns whether it was
/// still pending.
pub fn withdraw(w: &Window, id: &str) -> Result<bool> {
    change(&store_path(w), |s| {
        Ok(match s.notes.iter_mut().find(|n| n.id == id) {
            Some(n) if n.pending() => {
                n.withdrawn = true;
                true
            }
            _ => false,
        })
    })
}

/// Minutes a failing-checks note waits for its session
/// (`git config agentvc.agent-editor-wait`).
pub fn wait_minutes(w: &Window) -> i64 {
    crate::agent::config_value(w, "agentvc.agent-editor-wait")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_WAIT_MINUTES)
}

/// Whether a note waited for its session longer than it may.
pub fn overdue(w: &Window, n: &Note, at: i64) -> bool {
    n.pending() && at - n.at >= wait_minutes(w) * 60
}

/// Everything waiting for the agent working in `cwd` that it has not got:
/// review comments sent to it and notes for its branch, as one text,
/// marked delivered (`via`). `None` when there is nothing.
pub fn take(cwd: &Path, via: &str) -> Result<Option<String>> {
    let comments = crate::comments::inbox(cwd, via)?;
    let notes = take_notes(cwd, via)?;
    Ok(match (notes, comments) {
        (None, None) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
    })
}

/// What [`take`] would hand over, without marking anything.
pub fn peek(cwd: &Path) -> Result<Option<String>> {
    let mut parts = Vec::new();
    if let Some((w, ws, branch)) = here(cwd) {
        let file = store_path(&w);
        for n in read_store(&file)?.notes {
            if n.pending() && n.workspace == ws && n.branch == branch {
                parts.push(n.text);
            }
        }
    }
    let threads = crate::comments::waiting(cwd)?;
    if !threads.is_empty() {
        parts.push(crate::comments::format_review(&threads));
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

/// The window, workspace id and checked-out branch at `cwd`.
fn here(cwd: &Path) -> Option<(Window, String, String)> {
    let w = Window::open(cwd).ok()?;
    let branch = w.current_branch()?;
    let top = crate::stack::canon(w.path());
    let ws = crate::workspace::find_local(&w, &top.to_string_lossy()).ok()?;
    Some((w, ws.record.id, branch))
}

/// The notes for the branch checked out in `cwd`, marked delivered.
pub fn take_notes(cwd: &Path, via: &str) -> Result<Option<String>> {
    let Some((w, ws, branch)) = here(cwd) else {
        return Ok(None);
    };
    let file = store_path(&w);
    if !file.exists() {
        return Ok(None);
    }
    let here = |n: &Note| n.pending() && n.workspace == ws && n.branch == branch;
    if !read_store(&file)?.notes.iter().any(here) {
        return Ok(None);
    }
    let at = now();
    let texts = change(&file, |s| {
        let mut out = Vec::new();
        for n in s.notes.iter_mut().filter(|n| here(n)) {
            n.delivered_at = Some(at);
            n.delivered_via = Some(via.to_string());
            out.push(n.text.clone());
        }
        Ok(out)
    })?;
    Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
}

/// What `agentvc hook watch` saw.
#[derive(Debug, PartialEq, Eq)]
pub enum Watched {
    /// Feedback arrived while the session was idle: wake it with this.
    Wake(String),
    /// Another watcher took over, the session ended, or time ran out.
    Done,
}

/// How long [`watch`] trusts unchanged files before it looks anyway.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Wait in the background for feedback for the idle editor session that
/// `input` (the hook's JSON) names; see the module docs. Gives up after
/// `max` and checks every `poll`.
pub fn watch(input: &Value, fallback_cwd: &Path, max: Duration, poll: Duration) -> Result<Watched> {
    if inside_headless_agent() {
        return Ok(Watched::Done);
    }
    let Some(session) = session_of(input) else {
        return Ok(Watched::Done);
    };
    let cwd = cwd_of(input, fallback_cwd);
    let Ok(w) = Window::open(&cwd) else {
        return Ok(Watched::Done);
    };
    let file = store_path(&w);
    let me = std::process::id() as i64;
    // The Stop hook that records the session may run alongside: give it
    // a moment to write the record.
    let mut found = false;
    for _ in 0..50 {
        if read_store(&file)?
            .sessions
            .iter()
            .any(|s| s.session == session)
        {
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !found {
        return Ok(Watched::Done);
    }
    let claimed = change(&file, |s| {
        Ok(match s.sessions.iter_mut().find(|x| x.session == session) {
            Some(r) => {
                r.watcher = Some(me);
                true
            }
            None => false,
        })
    })?;
    if !claimed {
        return Ok(Watched::Done);
    }
    let comments = crate::comments::store_path(&cwd).ok();
    let stamp = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let start = std::time::Instant::now();
    let mut looked = start;
    let mut last: Option<(Option<std::time::SystemTime>, Option<std::time::SystemTime>)> = None;
    let release = || {
        let _ = change(&file, |s| {
            if let Some(r) = s
                .sessions
                .iter_mut()
                .find(|x| x.session == session && x.watcher == Some(me))
            {
                r.watcher = None;
            }
            Ok(())
        });
    };
    loop {
        let s = read_store(&file)?;
        let Some(rec) = s.sessions.iter().find(|x| x.session == session) else {
            return Ok(Watched::Done);
        };
        if rec.watcher != Some(me) {
            return Ok(Watched::Done);
        }
        if rec.state == SessionState::Idle {
            // Only look again when one of the stores changed, or after a
            // while: two writes in one clock tick have the same stamp.
            let now_stamp = (stamp(&file), comments.as_deref().and_then(stamp));
            if last.as_ref() != Some(&now_stamp) || looked.elapsed() >= LOOK_AGAIN {
                if let Some(text) = take(&rec.path, "wake")? {
                    release();
                    return Ok(Watched::Wake(text));
                }
                // The stamp from before the look: feedback written while
                // `take` ran is newer than it, and is found next time.
                last = Some(now_stamp);
                looked = std::time::Instant::now();
            }
        }
        if start.elapsed() >= max {
            release();
            return Ok(Watched::Done);
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: SessionState, seen_at: i64) -> EditorAgent {
        EditorAgent {
            session: "s".into(),
            client: "claude-code".into(),
            workspace: "w1".into(),
            path: PathBuf::from("/nonexistent"),
            branch: Some("feat".into()),
            state,
            started_at: 0,
            seen_at,
            watcher: None,
        }
    }

    #[test]
    fn liveness_and_reach() {
        let at = 100_000;
        assert!(rec(SessionState::Working, at - 60).live(at));
        assert!(!rec(SessionState::Working, at - WORKING_FRESH - 1).live(at));
        assert!(rec(SessionState::Idle, at - 60).live(at));
        assert!(!rec(SessionState::Idle, at - IDLE_FRESH - 1).live(at));
        // An idle session without a watcher can't be woken.
        assert!(!rec(SessionState::Idle, at).reachable());
        assert!(rec(SessionState::Working, at).reachable());
        let mut r = rec(SessionState::Idle, 0);
        r.watcher = Some(std::process::id() as i64);
        // A waiting watcher is seen by its pid (`run::pid_alive`, Unix only).
        if cfg!(unix) {
            assert!(r.live(at) && r.reachable());
        }
        assert_eq!(r.current_branch().as_deref(), Some("feat"));
    }
}
