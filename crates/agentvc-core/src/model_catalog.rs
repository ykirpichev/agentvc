//! The models each runner's installed tool offers, asked from the tool itself
//! so the start composer's model menu matches it (no hardcoded list to go
//! stale).
//!
//! - Claude Code: the `initialize` control request of `claude -p
//!   --input-format stream-json` answers with the models its own `/model`
//!   menu lists for this account (aliases like `opus`, with what each runs
//!   now and the effort levels it takes), and whether it is signed in. No
//!   prompt is sent, so it costs no tokens.
//! - Codex: `model/list` of `codex app-server` (the picker's models, with
//!   their reasoning efforts and which one is the default).
//! - Cursor: `cursor-agent --list-models`, one model per line.
//!
//! Asking takes a few seconds, so answers are cached on disk
//! (`$XDG_CACHE_HOME/agentvc/models.json`, else `~/.cache/agentvc/...`) for
//! [`TTL`], and asked again whenever the tool's program changes (an upgrade)
//! or the environment that changes its answer does (e.g.
//! `ANTHROPIC_BASE_URL`, `CODEX_HOME`). A failed ask is remembered too, and
//! tried again after [`BACKOFF`].
//!
//! [`catalogs_now`] never waits for a tool: it answers with the cache as it
//! stands and asks in the background (one ask per tool at a time), calling
//! back when an answer is in. [`catalogs`] waits for those asks. Every runner
//! is always in the answer, with its [`Status`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::tool_path::{resolve_tool_with, TOOLS};

/// How long a discovered list is used before asking the tool again.
pub const TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// How long after a failed ask the tool is asked again (unless refreshed).
pub const BACKOFF: Duration = Duration::from_secs(10 * 60);
/// How long one tool may take to answer.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Version of the cache file; another one is ignored.
const CACHE_VERSION: u32 = 2;

/// One model a tool's own menu offers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelChoice {
    /// What `--model` takes: `opus`, `gpt-6-astra`, ...
    pub id: String,
    /// How the tool names it: `Opus`, `GPT-6 Astra`.
    pub label: String,
    /// One line on it: `Opus 5.5 · Best for everyday, complex tasks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Effort levels it takes, when the tool says (empty: unknown).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    /// The one the tool runs when given no `--model`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    /// The model it runs now, when the tool says (Claude Code:
    /// `opus` -> `claude-opus-5-5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

/// Where a tool's catalog stands.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// It answered (its models may be old while `refreshing`).
    Ok,
    /// Its program was not found.
    NotInstalled,
    /// The latest ask failed (`error`); `models` may hold the last good list.
    Failed,
    /// Never answered yet; an ask is running or about to.
    #[default]
    Asking,
}

/// What one tool offers and when it was asked.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCatalog {
    pub models: Vec<ModelChoice>,
    /// The tool's own default when the list has no entry for it, e.g.
    /// Claude Code's `Default (currently Opus 5.5)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_detail: Option<String>,
    /// How it was asked: `claude (initialize)`, `codex app-server`, ...
    #[serde(default)]
    pub source: String,
    /// Seconds since the epoch of the last good answer (0: none).
    #[serde(default)]
    pub fetched_at: u64,
    /// The program asked, and its modification time, to notice upgrades.
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub program_mtime: u64,
    #[serde(default)]
    pub status: Status,
    /// Why the latest ask failed, one short line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// An ask of this tool is running now.
    #[serde(default)]
    pub refreshing: bool,
    /// Seconds since the epoch of the latest failed ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<u64>,
    /// Claude Code: whether it is signed in (unknown: left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    /// Claude Code: the model its default runs now (`claude-opus-5-5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Hash of the environment that changes the tool's answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
}

/// Every runner's catalog (`claude`, `codex`, `cursor`, always all three).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Catalogs {
    pub tools: BTreeMap<String, ToolCatalog>,
    /// Some tool is being asked now.
    pub refreshing: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    #[serde(default)]
    tools: BTreeMap<String, ToolCatalog>,
}

/// Called when a background ask has finished and the cache is written.
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// How [`catalogs_with`] asks.
pub struct Options<'a> {
    /// Ask every installed tool now, whatever the cache says.
    pub refresh: bool,
    /// Wait for the asks (started now or already running) to finish.
    pub wait: bool,
    /// The environment (program overrides, `PATH`, `HOME`, the variables
    /// that change a tool's answer).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The cache file (`None`: kept in memory).
    pub path: Option<PathBuf>,
    /// How long one tool may take.
    pub timeout: Duration,
    pub on_change: Option<OnChange>,
}

/// The catalogs, waiting for any tool that has to be asked (for the CLI).
/// `refresh` asks every installed tool again.
pub fn catalogs(refresh: bool) -> Catalogs {
    let env = |k: &str| std::env::var(k).ok();
    catalogs_with(&Options {
        refresh,
        wait: true,
        env: &env,
        path: cache_path(),
        timeout: TIMEOUT,
        on_change: None,
    })
}

/// The catalogs as cached, at once; tools that are due are asked in the
/// background and `on_change` is called as each answers (for the daemon).
pub fn catalogs_now(refresh: bool, on_change: Option<OnChange>) -> Catalogs {
    let env = |k: &str| std::env::var(k).ok();
    catalogs_with(&Options {
        refresh,
        wait: false,
        env: &env,
        path: cache_path(),
        timeout: TIMEOUT,
        on_change,
    })
}

/// Asks running now, by cache file and runner; `DONE` is signalled as each
/// finishes.
static IN_FLIGHT: Mutex<BTreeSet<(Option<PathBuf>, &'static str)>> = Mutex::new(BTreeSet::new());
static DONE: Condvar = Condvar::new();
/// Held while the cache file is read, merged and written.
static LOCK: Mutex<()> = Mutex::new(());
/// The cache when there is no file to keep it in.
static MEMORY: Mutex<BTreeMap<String, ToolCatalog>> = Mutex::new(BTreeMap::new());

/// [`catalogs`] / [`catalogs_now`] with everything given.
pub fn catalogs_with(o: &Options) -> Catalogs {
    let now = now_secs();
    let cache = read_cache(o.path.as_deref());
    let mut found: Vec<(&'static str, Option<PathBuf>)> = Vec::new();
    for (runner, ..) in TOOLS {
        let Some(program) = resolve_tool_with(runner, o.env) else {
            found.push((runner, None));
            continue;
        };
        let mtime = mtime_secs(&program);
        let fp = fingerprint(runner, o.env);
        let due = o.refresh
            || cache
                .get(*runner)
                .is_none_or(|c| due(c, &program, mtime, &fp, now));
        if due {
            start_ask(Ask {
                path: o.path.clone(),
                runner,
                program: program.clone(),
                mtime,
                fingerprint: fp,
                timeout: o.timeout,
                on_change: o.on_change.clone(),
            });
        }
        found.push((runner, Some(program)));
    }
    if o.wait {
        wait_for(o.path.as_ref(), o.timeout + Duration::from_secs(5));
    }
    let cache = read_cache(o.path.as_deref());
    let flying = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut out = Catalogs::default();
    for (runner, program) in found {
        let c = match program {
            None => ToolCatalog {
                status: Status::NotInstalled,
                ..ToolCatalog::default()
            },
            Some(p) => {
                let mut c = cache.get(runner).cloned().unwrap_or_else(|| ToolCatalog {
                    program: p.display().to_string(),
                    ..ToolCatalog::default()
                });
                c.refreshing = flying.contains(&(o.path.clone(), runner));
                out.refreshing |= c.refreshing;
                c
            }
        };
        out.tools.insert(runner.to_string(), c);
    }
    out
}

/// Whether a cached catalog should be asked again.
fn due(c: &ToolCatalog, program: &Path, mtime: u64, fp: &str, now: u64) -> bool {
    if c.program != program.display().to_string() || c.program_mtime != mtime || c.fingerprint != fp
    {
        return true;
    }
    match c.status {
        Status::Failed => now.saturating_sub(c.failed_at.unwrap_or(0)) >= BACKOFF.as_secs(),
        Status::Ok => now.saturating_sub(c.fetched_at) >= TTL.as_secs(),
        Status::NotInstalled | Status::Asking => true,
    }
}

/// The variables that change what a runner's tool answers.
fn fingerprint_vars(runner: &str) -> &'static [&'static str] {
    match runner {
        "claude" => &[
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "ANTHROPIC_MODEL",
            "CLAUDE_CONFIG_DIR",
        ],
        "codex" => &["CODEX_HOME"],
        _ => &[],
    }
}

/// A hash (FNV-1a, stable across builds) of those variables' values.
fn fingerprint(runner: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for k in fingerprint_vars(runner) {
        let Some(v) = env(k) else { continue };
        for b in format!("{k}={v}\0").bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

struct Ask {
    path: Option<PathBuf>,
    runner: &'static str,
    program: PathBuf,
    mtime: u64,
    fingerprint: String,
    timeout: Duration,
    on_change: Option<OnChange>,
}

/// Takes the ask out of [`IN_FLIGHT`] however its thread ends.
struct Flying((Option<PathBuf>, &'static str));

impl Drop for Flying {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
        DONE.notify_all();
    }
}

/// Ask in the background unless this tool is being asked already.
fn start_ask(a: Ask) {
    let key = (a.path.clone(), a.runner);
    if !IN_FLIGHT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone())
    {
        return;
    }
    let flying = Flying(key);
    std::thread::spawn(move || {
        let got = match a.runner {
            "claude" => ask_claude(&a.program, a.timeout),
            "codex" => ask_codex(&a.program, a.timeout),
            _ => ask_cursor(&a.program, a.timeout),
        };
        record(&a, got);
        drop(flying);
        if let Some(f) = &a.on_change {
            f();
        }
    });
}

/// Wait until no ask for this cache file runs, or `limit` passes.
fn wait_for(path: Option<&PathBuf>, limit: Duration) {
    let end = Instant::now() + limit;
    let mut g = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    while g.iter().any(|(p, _)| p.as_ref() == path) {
        let Some(left) = end.checked_duration_since(Instant::now()) else {
            return;
        };
        g = DONE
            .wait_timeout(g, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Put an ask's outcome in the cache (re-read first, so another process's
/// answers for other tools are kept).
fn record(a: &Ask, got: Result<ToolCatalog, String>) {
    let now = now_secs();
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = read_cache(a.path.as_deref());
    let mut c = match got {
        Ok(mut c) if !c.models.is_empty() => {
            c.status = Status::Ok;
            c.fetched_at = now;
            c.error = None;
            c.failed_at = None;
            c
        }
        failed => {
            let error = failed
                .err()
                .unwrap_or_else(|| "answer had no models".into());
            let mut c = cache.remove(a.runner).unwrap_or_default();
            c.status = Status::Failed;
            c.error = Some(error);
            c.failed_at = Some(now);
            c
        }
    };
    c.program = a.program.display().to_string();
    c.program_mtime = a.mtime;
    c.fingerprint = a.fingerprint.clone();
    c.refreshing = false;
    cache.insert(a.runner.to_string(), c);
    write_cache(a.path.as_deref(), cache);
}

fn read_cache(path: Option<&Path>) -> BTreeMap<String, ToolCatalog> {
    let Some(p) = path else {
        return MEMORY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    };
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str::<CacheFile>(&t).ok())
        .filter(|f| f.version == CACHE_VERSION)
        .map(|f| f.tools)
        .unwrap_or_default()
}

fn write_cache(path: Option<&Path>, tools: BTreeMap<String, ToolCatalog>) {
    let Some(p) = path else {
        *MEMORY.lock().unwrap_or_else(|e| e.into_inner()) = tools;
        return;
    };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let file = CacheFile {
        version: CACHE_VERSION,
        tools,
    };
    if let Ok(t) = serde_json::to_string_pretty(&file) {
        let tmp = p.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, t).is_ok() && std::fs::rename(&tmp, p).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn cache_path() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("AGENTVC_MODEL_CACHE") {
        return Some(PathBuf::from(d));
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("agentvc").join("models.json"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn mtime_secs(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `program` as a path (see [`crate::tool_path::which`]).
pub fn which(program: &str) -> Option<PathBuf> {
    crate::tool_path::which(program)
}

/// What a tool wrote to stderr: its first non-empty line, once known.
#[derive(Default)]
struct Stderr {
    first: Option<String>,
    done: bool,
}

/// A child process whose stdout lines arrive on a channel, killed on drop.
struct Talk {
    child: Child,
    lines: mpsc::Receiver<String>,
    stderr: Arc<Mutex<Stderr>>,
    start: Instant,
    timeout: Duration,
}

/// The first non-empty line of `bytes`, at most 200 characters.
fn first_line(bytes: &[u8]) -> Option<String> {
    let text = strip_ansi(&String::from_utf8_lossy(bytes));
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut s: String = line.chars().take(200).collect();
    if line.chars().count() > 200 {
        s.push('…');
    }
    Some(s)
}

impl Talk {
    fn start(mut cmd: Command, timeout: Duration) -> Result<Talk, String> {
        // A temporary folder: no project hooks or MCP servers start.
        let dir = std::env::temp_dir();
        let mut child = cmd
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start: {e}"))?;
        let out = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Stderr::default()));
        if let Some(mut err) = child.stderr.take() {
            let st = stderr.clone();
            std::thread::spawn(move || {
                // Keep the first 4 KiB to find its first line; drain the rest.
                let mut kept = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match err.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if kept.len() < 4096 {
                                kept.extend_from_slice(&buf[..n.min(4096 - kept.len())]);
                            }
                        }
                    }
                    let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                    if s.first.is_none() && kept.contains(&b'\n') {
                        s.first = first_line(&kept);
                    }
                }
                let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                if s.first.is_none() {
                    s.first = first_line(&kept);
                }
                s.done = true;
            });
        }
        Ok(Talk {
            child,
            lines: rx,
            stderr,
            start: Instant::now(),
            timeout,
        })
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        let ok = self
            .child
            .stdin
            .as_mut()
            .is_some_and(|stdin| writeln!(stdin, "{v}").is_ok() && stdin.flush().is_ok());
        if ok {
            Ok(())
        } else {
            Err(self.ended())
        }
    }

    fn left(&self) -> Option<Duration> {
        self.timeout.checked_sub(self.start.elapsed())
    }

    fn no_answer(&self) -> String {
        let t = self.timeout;
        if t >= Duration::from_secs(1) {
            format!("no answer within {} s", t.as_secs())
        } else {
            format!("no answer within {} ms", t.as_millis())
        }
    }

    /// The first JSON line `pick` accepts, within the timeout of `start`.
    fn wait<T>(&mut self, mut pick: impl FnMut(&Value) -> Option<T>) -> Result<T, String> {
        loop {
            let left = self.left().ok_or_else(|| self.no_answer())?;
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(t) = pick(&v) {
                        return Ok(t);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(self.no_answer()),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.ended()),
            }
        }
    }

    /// Its exit status, waiting a moment for it to exit.
    fn exit_status(&mut self) -> Option<ExitStatus> {
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            if let Ok(Some(s)) = self.child.try_wait() {
                return Some(s);
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Why it stopped talking: how it exited, and the first line it wrote
    /// to stderr.
    fn ended(&mut self) -> String {
        let status = self.exit_status();
        let end = Instant::now() + Duration::from_millis(300);
        let first = loop {
            let s = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
            if s.done || Instant::now() >= end {
                break s.first.clone();
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(10));
        };
        let how = match status {
            Some(s) if s.success() => "exited without answering".to_string(),
            Some(s) => match s.code() {
                Some(c) => format!("exited with status {c}"),
                None => "was killed by a signal".to_string(),
            },
            None => "closed its output without answering".to_string(),
        };
        match first {
            Some(l) => format!("{how}: {l}"),
            None => how,
        }
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ask_claude(program: &Path, timeout: Duration) -> Result<ToolCatalog, String> {
    let mut cmd = Command::new(program);
    cmd.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--strict-mcp-config",
    ]);
    let mut t = Talk::start(cmd, timeout)?;
    t.send(&json!({
        "type": "control_request",
        "request_id": "agentvc-models",
        "request": { "subtype": "initialize" },
    }))?;
    let response = t.wait(|v| {
        (v["type"] == "control_response" && v["response"]["request_id"] == "agentvc-models")
            .then(|| v["response"].clone())
    })?;
    if response["subtype"] == "error" {
        let e = response["error"].as_str().unwrap_or("unknown error");
        return Err(format!(
            "answered with an error: {}",
            first_line(e.as_bytes()).unwrap_or_default()
        ));
    }
    Ok(parse_claude(&response["response"]))
}

/// Claude Code's `initialize` answer: `{models: [{value, displayName,
/// description, supportedEffortLevels, resolvedModel}], account: {tokenSource,
/// apiProvider}}` (or just the models). Its `default` entry becomes
/// `default_detail` and `default_model`.
pub fn parse_claude(answer: &Value) -> ToolCatalog {
    let models = if answer.is_array() {
        answer
    } else {
        &answer["models"]
    };
    let mut out = ToolCatalog {
        source: "Claude Code's /model list".into(),
        signed_in: answer["account"]["tokenSource"]
            .as_str()
            .map(|s| s != "none"),
        ..ToolCatalog::default()
    };
    for m in models.as_array().into_iter().flatten() {
        let Some(id) = m["value"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let description = m["description"].as_str().map(short_detail);
        let resolved = m["resolvedModel"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if id == "default" {
            out.default_detail = description;
            out.default_model = resolved;
            continue;
        }
        out.models.push(ModelChoice {
            id: id.to_string(),
            label: m["displayName"].as_str().unwrap_or(id).to_string(),
            detail: description,
            efforts: strings(&m["supportedEffortLevels"]),
            default: false,
            resolved,
        });
    }
    out
}

/// Without prices: `Opus 5.5 · Best for everyday, complex tasks · $4/$20 per
/// Mtok` -> `Opus 5.5 · Best for everyday, complex tasks`.
fn short_detail(s: &str) -> String {
    s.split(" · ")
        .filter(|p| !p.contains("per Mtok"))
        .collect::<Vec<_>>()
        .join(" · ")
        .replace("Use the default model (currently ", "")
        .trim_end_matches(')')
        .trim()
        .to_string()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.as_str()
                .or_else(|| e["reasoningEffort"].as_str())
                .map(str::to_string)
        })
        .collect()
}

fn ask_codex(program: &Path, timeout: Duration) -> Result<ToolCatalog, String> {
    let mut cmd = Command::new(program);
    cmd.arg("app-server");
    let mut t = Talk::start(cmd, timeout)?;
    t.send(&json!({
        "method": "initialize",
        "id": 0,
        "params": { "clientInfo": { "name": "agentvc", "title": "agentvc", "version": env!("CARGO_PKG_VERSION") } },
    }))?;
    t.wait(|v| (v["id"] == 0).then_some(()))?;
    t.send(&json!({ "method": "initialized", "params": {} }))?;
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    for id in 1..=10 {
        let mut params = json!({ "limit": 100, "includeHidden": false });
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        t.send(&json!({ "method": "model/list", "id": id, "params": params }))?;
        let page = t.wait(|v| (v["id"] == id).then(|| v.clone()))?;
        let Some(result) = page.get("result").cloned() else {
            let e = page["error"]["message"].as_str().unwrap_or("no result");
            return Err(format!(
                "model/list failed: {}",
                first_line(e.as_bytes()).unwrap_or_default()
            ));
        };
        cursor = result["nextCursor"].as_str().map(str::to_string);
        pages.push(result);
        if cursor.is_none() {
            break;
        }
    }
    Ok(parse_codex(&pages))
}

/// Codex's `model/list` pages: `{data: [{model, displayName, description?,
/// hidden, isDefault, supportedReasoningEfforts}]}`.
pub fn parse_codex(pages: &[Value]) -> ToolCatalog {
    let mut models = Vec::new();
    for page in pages {
        for m in page["data"].as_array().into_iter().flatten() {
            if m["hidden"].as_bool() == Some(true) {
                continue;
            }
            let Some(id) = m["model"]
                .as_str()
                .or_else(|| m["id"].as_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if models.iter().any(|c: &ModelChoice| c.id == id) {
                continue;
            }
            models.push(ModelChoice {
                id: id.to_string(),
                label: m["displayName"].as_str().unwrap_or(id).to_string(),
                detail: m["description"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                efforts: strings(&m["supportedReasoningEfforts"]),
                default: m["isDefault"].as_bool() == Some(true),
                resolved: None,
            });
        }
    }
    ToolCatalog {
        models,
        source: "Codex's model picker (app-server)".into(),
        ..ToolCatalog::default()
    }
}

fn ask_cursor(program: &Path, timeout: Duration) -> Result<ToolCatalog, String> {
    let mut cmd = Command::new(program);
    cmd.arg("--list-models");
    let mut t = Talk::start(cmd, timeout)?;
    let mut text = String::new();
    loop {
        let left = t.left().ok_or_else(|| t.no_answer())?;
        match t.lines.recv_timeout(left) {
            Ok(l) => {
                text.push_str(&l);
                text.push('\n');
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(t.no_answer()),
        }
    }
    if t.exit_status().is_some_and(|s| !s.success()) {
        return Err(t.ended());
    }
    Ok(parse_cursor(&text))
}

/// `cursor-agent --list-models`: one model per line, `id` or `id - Label`,
/// maybe marked `(current)` / `(default)`; headers and tips are skipped.
pub fn parse_cursor(text: &str) -> ToolCatalog {
    let mut models: Vec<ModelChoice> = Vec::new();
    for raw in text.lines() {
        let line = strip_ansi(raw);
        let line = line
            .trim()
            .trim_start_matches(['-', '*', '•', '›', '>'])
            .trim();
        if line.is_empty() || line.ends_with(':') {
            continue;
        }
        let mut default = false;
        let mut rest = line.to_string();
        for mark in ["(current)", "(default)", "(selected)", "✓"] {
            if rest.contains(mark) {
                default = true;
                rest = rest.replace(mark, "");
            }
        }
        let (id, label) = match rest.split_once(" - ") {
            Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
            None => (rest.trim().to_string(), String::new()),
        };
        let ok = !id.is_empty()
            && !id.contains(' ')
            && id.chars().any(|c| c.is_ascii_alphabetic())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-[]:/".contains(c));
        if !ok || models.iter().any(|m| m.id == id) {
            continue;
        }
        models.push(ModelChoice {
            label: if label.is_empty() { id.clone() } else { label },
            id,
            detail: None,
            efforts: Vec::new(),
            default,
            resolved: None,
        });
    }
    ToolCatalog {
        models,
        source: "cursor-agent --list-models".into(),
        ..ToolCatalog::default()
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_initialize_answer() {
        let v = json!({
            "models": [
                {"value":"default","displayName":"Default (recommended)","description":"Use the default model (currently Opus 5.5) · $4/$20 per Mtok","supportedEffortLevels":["low","high"],"resolvedModel":"claude-opus-5-5"},
                {"value":"opus","displayName":"Opus","description":"Opus 5.5 · Best for everyday, complex tasks · $4/$20 per Mtok","supportedEffortLevels":["low","medium","high","xhigh","max"],"resolvedModel":"claude-opus-5-5"},
                {"value":"fable","displayName":"Fable","description":"Fable 5.2 · Most capable for your hardest and longest-running tasks · $8/$40 per Mtok"},
                {"displayName":"broken"}
            ],
            "account": {"tokenSource": "none", "apiProvider": "firstParty"}
        });
        let c = parse_claude(&v);
        assert_eq!(c.default_detail.as_deref(), Some("Opus 5.5"));
        assert_eq!(c.default_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(c.signed_in, Some(false));
        assert_eq!(c.models.len(), 2);
        assert_eq!(c.models[0].id, "opus");
        assert_eq!(c.models[0].label, "Opus");
        assert_eq!(c.models[0].resolved.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(c.models[1].resolved, None);
        assert_eq!(
            c.models[0].detail.as_deref(),
            Some("Opus 5.5 · Best for everyday, complex tasks")
        );
        assert_eq!(c.models[0].efforts.len(), 5);
        assert!(c.models[1].efforts.is_empty());
        let signed = parse_claude(&json!({"models": [], "account": {"tokenSource": "claude.ai"}}));
        assert_eq!(signed.signed_in, Some(true));
        assert_eq!(parse_claude(&json!({"models": []})).signed_in, None);
    }

    #[test]
    fn codex_model_list_pages() {
        let pages = [
            json!({"data":[
                {"id":"gpt-6-astra","model":"gpt-6-astra","displayName":"GPT-6 Astra","hidden":false,"isDefault":true,
                 "supportedReasoningEfforts":[{"reasoningEffort":"low","description":"fast"},{"reasoningEffort":"high","description":"deep"}]},
                {"id":"old","model":"old","displayName":"Old","hidden":true}
            ],"nextCursor":"2"}),
            json!({"data":[{"model":"gpt-6-astra-mini","displayName":"GPT-6 Astra Mini","description":"Cheaper"}],"nextCursor":null}),
        ];
        let c = parse_codex(&pages);
        let ids: Vec<_> = c.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-6-astra", "gpt-6-astra-mini"]);
        assert!(c.models[0].default);
        assert_eq!(c.models[0].efforts, ["low", "high"]);
        assert_eq!(c.models[1].detail.as_deref(), Some("Cheaper"));
    }

    #[test]
    fn cursor_list_lines() {
        let text = "\u{1b}[1mAvailable models:\u{1b}[0m\n\n  auto - Auto (current)\n  sonnet-5.5 - Sonnet 5.5\n  gpt-6-astra\n\nTip: use --model <id> to pick one\n";
        let c = parse_cursor(text);
        let ids: Vec<_> = c.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["auto", "sonnet-5.5", "gpt-6-astra"]);
        assert!(c.models[0].default);
        assert_eq!(c.models[0].label, "Auto");
        assert_eq!(c.models[2].label, "gpt-6-astra");
    }

    /// Fake tools in a temporary folder, and the environment naming them.
    #[cfg(unix)]
    struct Fakes {
        t: tempfile::TempDir,
        vars: Mutex<BTreeMap<String, String>>,
        cache: PathBuf,
        /// One line per run of a fake, its name.
        runs: PathBuf,
    }

    #[cfg(unix)]
    impl Fakes {
        fn new() -> Fakes {
            let t = tempfile::tempdir().unwrap();
            let cache = t.path().join("cache/models.json");
            let runs = t.path().join("runs");
            let vars = [
                ("PATH", t.path().join("nobin")),
                ("HOME", t.path().join("nohome")),
                (crate::agent::ENV_CLAUDE, t.path().join("claude")),
                ("AGENTVC_CODEX", t.path().join("codex")),
                ("AGENTVC_CURSOR", t.path().join("cursor-agent")),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.display().to_string()))
            .collect();
            Fakes {
                t,
                vars: Mutex::new(vars),
                cache,
                runs,
            }
        }

        /// A fake tool that notes each run, then runs `body`.
        fn tool(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let p = self.t.path().join(name);
            let runs = self.runs.display();
            // A new file renamed over the old one: a running fake keeps its
            // text, and the program counts as changed.
            let tmp = self.t.path().join(format!("{name}.new"));
            std::fs::write(&tmp, format!("#!/bin/sh\necho {name} >> {runs}\n{body}\n")).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, &p).unwrap();
        }

        fn runs(&self, name: &str) -> usize {
            std::fs::read_to_string(&self.runs)
                .unwrap_or_default()
                .lines()
                .filter(|l| *l == name)
                .count()
        }

        fn set(&self, k: &str, v: &str) {
            self.vars.lock().unwrap().insert(k.into(), v.into());
        }

        fn get_with(&self, refresh: bool, wait: bool, on_change: Option<OnChange>) -> Catalogs {
            let vars = self.vars.lock().unwrap().clone();
            let env = |k: &str| vars.get(k).cloned();
            catalogs_with(&Options {
                refresh,
                wait,
                env: &env,
                path: Some(self.cache.clone()),
                timeout: Duration::from_millis(1500),
                on_change,
            })
        }

        fn get(&self, refresh: bool, wait: bool) -> Catalogs {
            self.get_with(refresh, wait, None)
        }

        fn standard(&self) {
            self.tool(
                "claude",
                r#"read line; echo '{"type":"system"}'; echo '{"type":"control_response","response":{"request_id":"agentvc-models","subtype":"success","response":{"models":[{"value":"default","resolvedModel":"claude-sonnet-5-5"},{"value":"sonnet","displayName":"Sonnet","description":"Sonnet 5.5","resolvedModel":"claude-sonnet-5-5"}],"account":{"tokenSource":"none"}}}}'; exec sleep 30"#,
            );
            self.tool(
                "codex",
                r#"read a; echo '{"id":0,"result":{}}'; read b; read c; echo '{"method":"note"}'; echo '{"id":1,"result":{"data":[{"model":"gpt-6-astra","displayName":"GPT-6 Astra","isDefault":true}],"nextCursor":null}}'; exec sleep 30"#,
            );
            self.tool("cursor-agent", "echo 'auto - Auto'");
        }
    }

    #[cfg(unix)]
    #[test]
    fn asks_fake_tools_and_caches() {
        let f = Fakes::new();
        f.standard();
        let got = f.get(false, true);
        assert!(!got.refreshing);
        let claude = &got.tools["claude"];
        assert_eq!(claude.status, Status::Ok);
        assert_eq!(claude.models[0].id, "sonnet");
        assert_eq!(
            claude.models[0].resolved.as_deref(),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(claude.default_model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(claude.signed_in, Some(false));
        assert_eq!(got.tools["codex"].models[0].id, "gpt-6-astra");
        assert_eq!(got.tools["cursor"].models[0].label, "Auto");
        assert!(f.cache.is_file());
        // Fresh cache: not asked again.
        assert_eq!(f.get(false, false), got);
        assert_eq!(f.runs("claude"), 1);
        // Asked again and failing: the last good list stays, with why.
        f.tool("claude", "echo 'Error: bad things\nmore' >&2; exit 3");
        let c = &f.get(true, true).tools["claude"];
        assert_eq!(c.status, Status::Failed);
        assert_eq!(c.models[0].id, "sonnet");
        assert_eq!(
            c.error.as_deref(),
            Some("exited with status 3: Error: bad things")
        );
        assert!(c.failed_at.is_some());
        // Not installed any more: says so, with no models.
        std::fs::remove_file(f.t.path().join("cursor-agent")).unwrap();
        let c = &f.get(false, false).tools["cursor"];
        assert_eq!(c.status, Status::NotInstalled);
        assert!(c.models.is_empty());
        // The JSON carries every runner and its status.
        let v = serde_json::to_value(f.get(false, false)).unwrap();
        assert_eq!(v["tools"]["cursor"]["status"], "not_installed");
        assert_eq!(v["tools"]["claude"]["status"], "failed");
        assert_eq!(v["tools"]["codex"]["status"], "ok");
        assert_eq!(v["refreshing"], false);
    }

    #[cfg(unix)]
    #[test]
    fn hung_tool_does_not_block_and_fails_with_backoff() {
        let f = Fakes::new();
        f.standard();
        f.tool("codex", "exec sleep 30");
        let t0 = Instant::now();
        let got = f.get(false, false);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "{:?}",
            t0.elapsed()
        );
        assert!(got.refreshing);
        let c = &got.tools["codex"];
        assert_eq!((c.status, c.refreshing), (Status::Asking, true));
        // The blocking call waits for the asks already running.
        let got = f.get(false, true);
        let c = &got.tools["codex"];
        assert_eq!(c.status, Status::Failed);
        assert!(!c.refreshing);
        assert_eq!(c.error.as_deref(), Some("no answer within 1 s"));
        assert_eq!(got.tools["claude"].status, Status::Ok);
        assert_eq!(f.runs("codex"), 1);
        // Within the backoff: not asked again, and no wait.
        let t0 = Instant::now();
        let got = f.get(false, true);
        assert!(t0.elapsed() < Duration::from_millis(500));
        assert_eq!(got.tools["codex"].status, Status::Failed);
        assert_eq!(f.runs("codex"), 1);
        // A refresh asks every tool again.
        f.get(true, true);
        assert_eq!(f.runs("codex"), 2);
        assert_eq!(f.runs("claude"), 2);
    }

    #[cfg(unix)]
    #[test]
    fn env_change_asks_again_and_old_cache_is_ignored() {
        let f = Fakes::new();
        // An old (version 1) file: a bare map of catalogs.
        std::fs::create_dir_all(f.cache.parent().unwrap()).unwrap();
        std::fs::write(
            &f.cache,
            r#"{"claude":{"models":[{"id":"old","label":"Old"}],"source":"x","fetched_at":99999999999}}"#,
        )
        .unwrap();
        f.standard();
        let got = f.get(false, true);
        assert_eq!(got.tools["claude"].models[0].id, "sonnet");
        assert_eq!(f.runs("claude"), 1);
        f.get(false, true);
        assert_eq!(f.runs("claude"), 1);
        // Another endpoint: Claude is asked again, the others are not.
        f.set("ANTHROPIC_BASE_URL", "https://proxy.example");
        f.get(false, true);
        assert_eq!((f.runs("claude"), f.runs("codex")), (2, 1));
        f.set("CODEX_HOME", "/tmp/elsewhere");
        f.get(false, true);
        assert_eq!((f.runs("claude"), f.runs("codex")), (2, 2));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f.cache).unwrap()).unwrap();
        assert_eq!(v["version"], 2);
    }

    #[cfg(unix)]
    #[test]
    fn empty_answer_fails_and_each_answer_calls_back() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let f = Fakes::new();
        f.standard();
        f.tool("cursor-agent", "echo 'Available models:'");
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        f.get_with(
            false,
            true,
            Some(Arc::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            })),
        );
        let c = &f.get(false, false).tools["cursor"];
        assert_eq!(c.status, Status::Failed);
        assert_eq!(c.error.as_deref(), Some("answer had no models"));
        // The callback runs just after the ask leaves the in-flight set.
        let end = Instant::now() + Duration::from_secs(2);
        while calls.load(Ordering::SeqCst) < 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
