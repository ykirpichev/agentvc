//! The models each runner's installed tool offers, asked from the tool itself
//! so the start composer's model menu matches it (no hardcoded list to go
//! stale).
//!
//! - Claude Code: the `initialize` control request of `claude -p
//!   --input-format stream-json` answers with the models its own `/model`
//!   menu lists for this account (aliases like `opus`, with what each runs
//!   now and the effort levels it takes). No prompt is sent, so it costs no
//!   tokens.
//! - Codex: `model/list` of `codex app-server` (the picker's models, with
//!   their reasoning efforts and which one is the default).
//! - Cursor: `cursor-agent --list-models`, one model per line.
//!
//! Asking takes a few seconds, so answers are cached on disk
//! (`$XDG_CACHE_HOME/agentvc/models.json`, else `~/.cache/agentvc/...`) for
//! [`TTL`], and again whenever the tool's program changes (an upgrade). A
//! tool that is not installed or does not answer gets no catalog, and the UI
//! falls back to its own short list.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// How long a discovered list is used before asking the tool again.
pub const TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// How long one tool may take to answer.
pub const TIMEOUT: Duration = Duration::from_secs(20);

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
}

/// What one tool offers and when it was asked.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCatalog {
    pub models: Vec<ModelChoice>,
    /// The tool's own default when the list has no entry for it, e.g.
    /// Claude Code's `Default (currently Opus 5.5)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_detail: Option<String>,
    /// How it was asked: `claude (initialize)`, `codex app-server`, ...
    pub source: String,
    /// Seconds since the epoch.
    pub fetched_at: u64,
    /// The program asked, and its modification time, to notice upgrades.
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub program_mtime: u64,
}

/// The runners whose tools can be asked, and the env var naming another
/// program for each (the same ones the agent runner uses).
const TOOLS: &[(&str, &str, &str)] = &[
    ("claude", crate::agent::ENV_CLAUDE, "claude"),
    ("codex", "AGENTVC_CODEX", "codex"),
    ("cursor", "AGENTVC_CURSOR", "cursor-agent"),
];

static LOCK: Mutex<()> = Mutex::new(());

/// The model catalogs of every installed tool, keyed by runner: cached ones
/// while fresh, else asked again (all tools at once). `refresh` asks again
/// regardless. A tool that fails keeps its last good catalog.
pub fn catalogs(refresh: bool) -> BTreeMap<String, ToolCatalog> {
    let env = |k: &str| std::env::var(k).ok();
    catalogs_with(refresh, &env, cache_path())
}

/// [`catalogs`] with the environment and cache file given.
pub fn catalogs_with(
    refresh: bool,
    env: &dyn Fn(&str) -> Option<String>,
    path: Option<PathBuf>,
) -> BTreeMap<String, ToolCatalog> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache: BTreeMap<String, ToolCatalog> = path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let now = now_secs();
    let mut asks = Vec::new();
    for (runner, env_key, default) in TOOLS {
        let program = env(env_key)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default.to_string());
        let Some(found) = which(&program) else {
            cache.remove(*runner);
            continue;
        };
        let mtime = mtime_secs(&found);
        let fresh = cache.get(*runner).is_some_and(|c| {
            c.program == found.display().to_string()
                && c.program_mtime == mtime
                && now.saturating_sub(c.fetched_at) < TTL.as_secs()
        });
        if fresh && !refresh {
            continue;
        }
        let runner = runner.to_string();
        asks.push(std::thread::spawn(move || {
            let got = match runner.as_str() {
                "claude" => ask_claude(&found),
                "codex" => ask_codex(&found),
                _ => ask_cursor(&found),
            };
            (runner, found, mtime, got)
        }));
    }
    let mut changed = false;
    for h in asks {
        let Ok((runner, found, mtime, got)) = h.join() else {
            continue;
        };
        if let Some(mut c) = got.filter(|c| !c.models.is_empty()) {
            c.fetched_at = now;
            c.program = found.display().to_string();
            c.program_mtime = mtime;
            cache.insert(runner, c);
            changed = true;
        }
    }
    if changed {
        if let Some(p) = &path {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(t) = serde_json::to_string_pretty(&cache) {
                let tmp = p.with_extension("json.tmp");
                if std::fs::write(&tmp, t).is_ok() {
                    let _ = std::fs::rename(&tmp, p);
                }
            }
        }
    }
    cache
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

/// `program` as a path: as given when it has a slash, else found on `PATH`
/// (and the usual install folders, which a daemon started by an editor may
/// not have on its `PATH`).
pub fn which(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".claude/local"));
        dirs.push(h.join(".npm-global/bin"));
    }
    dirs.push("/opt/homebrew/bin".into());
    dirs.push("/usr/local/bin".into());
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd"]
    } else {
        &[""]
    };
    dirs.iter().find_map(|d| {
        exts.iter()
            .map(|e| d.join(format!("{program}{e}")))
            .find(|c| c.is_file())
    })
}

/// A child process whose stdout lines arrive on a channel, killed on drop.
struct Talk {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Talk {
    fn start(mut cmd: Command) -> Option<Talk> {
        // A temporary folder: no project hooks or MCP servers start.
        let dir = std::env::temp_dir();
        let mut child = cmd
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let out = child.stdout.take()?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Some(Talk { child, lines: rx })
    }

    fn send(&mut self, v: &Value) -> Option<()> {
        let stdin = self.child.stdin.as_mut()?;
        writeln!(stdin, "{v}").ok()?;
        stdin.flush().ok()
    }

    /// The first JSON line `pick` accepts, within `TIMEOUT` of `start`.
    fn wait<T>(&self, start: SystemTime, mut pick: impl FnMut(&Value) -> Option<T>) -> Option<T> {
        loop {
            let left = TIMEOUT.checked_sub(start.elapsed().unwrap_or(TIMEOUT))?;
            let line = self.lines.recv_timeout(left).ok()?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(t) = pick(&v) {
                return Some(t);
            }
        }
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ask_claude(program: &Path) -> Option<ToolCatalog> {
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
    let start = SystemTime::now();
    let mut t = Talk::start(cmd)?;
    t.send(&json!({
        "type": "control_request",
        "request_id": "agentvc-models",
        "request": { "subtype": "initialize" },
    }))?;
    let models = t.wait(start, |v| {
        (v["type"] == "control_response" && v["response"]["request_id"] == "agentvc-models")
            .then(|| v["response"]["response"]["models"].clone())
    })?;
    Some(parse_claude(&models))
}

/// Claude Code's `initialize` answer: `[{value, displayName, description,
/// supportedEffortLevels}]`. Its `default` entry becomes `default_detail`.
pub fn parse_claude(models: &Value) -> ToolCatalog {
    let mut out = ToolCatalog {
        models: Vec::new(),
        default_detail: None,
        source: "Claude Code's /model list".into(),
        fetched_at: 0,
        program: String::new(),
        program_mtime: 0,
    };
    for m in models.as_array().into_iter().flatten() {
        let Some(id) = m["value"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let description = m["description"].as_str().map(short_detail);
        if id == "default" {
            out.default_detail = description;
            continue;
        }
        out.models.push(ModelChoice {
            id: id.to_string(),
            label: m["displayName"].as_str().unwrap_or(id).to_string(),
            detail: description,
            efforts: strings(&m["supportedEffortLevels"]),
            default: false,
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

fn ask_codex(program: &Path) -> Option<ToolCatalog> {
    let mut cmd = Command::new(program);
    cmd.arg("app-server");
    let start = SystemTime::now();
    let mut t = Talk::start(cmd)?;
    t.send(&json!({
        "method": "initialize",
        "id": 0,
        "params": { "clientInfo": { "name": "agentvc", "title": "agentvc", "version": env!("CARGO_PKG_VERSION") } },
    }))?;
    t.wait(start, |v| (v["id"] == 0).then_some(()))?;
    t.send(&json!({ "method": "initialized", "params": {} }))?;
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    for id in 1..=10 {
        let mut params = json!({ "limit": 100, "includeHidden": false });
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        t.send(&json!({ "method": "model/list", "id": id, "params": params }))?;
        let page = t.wait(start, |v| (v["id"] == id).then(|| v.clone()))?;
        let result = page.get("result")?.clone();
        cursor = result["nextCursor"].as_str().map(str::to_string);
        pages.push(result);
        if cursor.is_none() {
            break;
        }
    }
    Some(parse_codex(&pages))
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
            });
        }
    }
    ToolCatalog {
        models,
        default_detail: None,
        source: "Codex's model picker (app-server)".into(),
        fetched_at: 0,
        program: String::new(),
        program_mtime: 0,
    }
}

fn ask_cursor(program: &Path) -> Option<ToolCatalog> {
    let mut cmd = Command::new(program);
    cmd.arg("--list-models");
    let start = SystemTime::now();
    let t = Talk::start(cmd)?;
    let mut text = String::new();
    loop {
        let left = TIMEOUT.checked_sub(start.elapsed().unwrap_or(TIMEOUT))?;
        match t.lines.recv_timeout(left) {
            Ok(l) => {
                text.push_str(&l);
                text.push('\n');
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => return None,
        }
    }
    Some(parse_cursor(&text))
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
        });
    }
    ToolCatalog {
        models,
        default_detail: None,
        source: "cursor-agent --list-models".into(),
        fetched_at: 0,
        program: String::new(),
        program_mtime: 0,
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
        let v = json!([
            {"value":"default","displayName":"Default (recommended)","description":"Use the default model (currently Opus 5.5) · $4/$20 per Mtok","supportedEffortLevels":["low","high"]},
            {"value":"opus","displayName":"Opus","description":"Opus 5.5 · Best for everyday, complex tasks · $4/$20 per Mtok","supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"fable","displayName":"Fable","description":"Fable 5.2 · Most capable for your hardest and longest-running tasks · $8/$40 per Mtok"},
            {"displayName":"broken"}
        ]);
        let c = parse_claude(&v);
        assert_eq!(c.default_detail.as_deref(), Some("Opus 5.5"));
        assert_eq!(c.models.len(), 2);
        assert_eq!(c.models[0].id, "opus");
        assert_eq!(c.models[0].label, "Opus");
        assert_eq!(
            c.models[0].detail.as_deref(),
            Some("Opus 5.5 · Best for everyday, complex tasks")
        );
        assert_eq!(c.models[0].efforts.len(), 5);
        assert!(c.models[1].efforts.is_empty());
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

    #[cfg(unix)]
    #[test]
    fn asks_fake_tools_and_caches() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let p = t.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let claude = script(
            "claude",
            r#"read line; echo '{"type":"system"}'; echo '{"type":"control_response","response":{"request_id":"agentvc-models","response":{"models":[{"value":"sonnet","displayName":"Sonnet","description":"Sonnet 5.5"}]}}}'; sleep 30"#,
        );
        let codex = script(
            "codex",
            r#"read a; echo '{"id":0,"result":{}}'; read b; read c; echo '{"method":"note"}'; echo '{"id":1,"result":{"data":[{"model":"gpt-6-astra","displayName":"GPT-6 Astra","isDefault":true}],"nextCursor":null}}'; sleep 30"#,
        );
        let cursor = script("cursor-agent", "echo 'auto - Auto'");
        let cache = t.path().join("models.json");
        let vars: BTreeMap<String, String> = [
            (crate::agent::ENV_CLAUDE, &claude),
            ("AGENTVC_CODEX", &codex),
            ("AGENTVC_CURSOR", &cursor),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.display().to_string()))
        .collect();
        let env = |k: &str| vars.get(k).cloned();
        let run = |refresh| catalogs_with(refresh, &env, Some(cache.clone()));
        let got = run(false);
        assert_eq!(got["claude"].models[0].id, "sonnet");
        assert_eq!(got["codex"].models[0].id, "gpt-6-astra");
        assert_eq!(got["cursor"].models[0].label, "Auto");
        assert!(cache.is_file());
        // Fresh cache: a broken tool is not asked again.
        assert_eq!(run(false)["claude"].models[0].id, "sonnet");
        // Asked again and failing: the last good list stays.
        std::fs::write(&claude, "#!/bin/sh\nexit 1\n").unwrap();
        assert_eq!(run(true)["claude"].models[0].id, "sonnet");
        // Not installed any more: dropped.
        std::fs::remove_file(&cursor).unwrap();
        assert!(!run(false).contains_key("cursor"));
    }
}
