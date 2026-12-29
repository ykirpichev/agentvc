//! An agent writes the PR description.
//!
//! On `stack submit`, each PR's summary section (between
//! [`crate::prdesc::SUMMARY_BEGIN`] and `END`) is written by the workspace's
//! agent runner (Claude Code by default, headless): it gets the diff, the
//! commits, what the agent that did the work was asked and answered, and
//! its check results, may read the repository (read-only tools), and
//! answers with a title and a structured description. agentvc adds the
//! files and commits as folded lists under it.
//!
//! The section remembers what it was written from (a fingerprint of the
//! diff, commits and conversation) and a hash of its own text:
//!
//! - same fingerprint: nothing is rewritten, no agent runs;
//! - the text no longer matches its hash: a person edited it, and it is
//!   left alone (until `stack submit --describe agent|plain` asks again);
//! - no runner, or it fails or times out: agentvc's own summary
//!   ([`crate::prdesc::render`]) is used, and the next submit tries again.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::agent::{Agent, AgentSettings, CheckResult};
use crate::prdesc::{CommitText, FileStat, Turn, SUMMARY_BEGIN, SUMMARY_END};

/// The meta comment's prefix inside a summary section.
const META: &str = "<!-- agentvc:summary ";
/// Bumped when the layout of written descriptions changes.
const FORMAT_VERSION: &[u8] = b"layout 2\x1e";
/// Most diff text sent to the agent; the rest is listed by file.
const DIFF_MAX: usize = 200_000;
/// Most of one file's diff, so one big file can't crowd out the others.
const FILE_DIFF_MAX: usize = 48_000;
const REPORT_MAX: usize = 8_000;
const ASKED_MAX: usize = 2_000;
/// Environment variable: seconds the writer may take (default 300).
pub const ENV_TIMEOUT: &str = "AGENTVC_PR_WRITER_TIMEOUT";
const DEFAULT_TIMEOUT: u64 = 300;
/// Environment variable: who writes descriptions when no setting says
/// (`agent`, `plain` or `off`; default `agent`).
pub const ENV_DEFAULT: &str = "AGENTVC_PR_DESCRIPTIONS";

const SYSTEM: &str = "You write GitHub pull request descriptions for agentvc. You are given the diff, the commit \
messages and, when an AI agent did the work, what it was asked and what it reported. You may read files in the \
repository for context (read-only), for example a file whose diff was cut, but the diff you are given is \
authoritative: the checkout may be on another branch. Do not run commands, edit files or ask questions. Answer with the title and description only, in the \
exact format asked for.";

/// Everything one PR's description is written from.
#[derive(Clone, Debug, Default)]
pub struct Material {
    pub branch: String,
    /// The PR's base: the parent branch or the trunk.
    pub base: String,
    pub trunk: String,
    /// Branches of the stack below and above this one (names only).
    pub below: Vec<String>,
    pub above: Vec<String>,
    pub commits: Vec<CommitText>,
    pub files: Vec<FileStat>,
    /// `git diff base..tip`.
    pub diff: String,
    pub agents: Vec<(Agent, Vec<Turn>)>,
}

impl Material {
    /// What the description depends on: when it changes, it is rewritten.
    pub fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        // The layout's version: a new one rewrites descriptions agentvc
        // wrote (not ones a person edited) on the next submit.
        h.update(FORMAT_VERSION);
        h.update(self.diff.as_bytes());
        for c in &self.commits {
            h.update(b"\x1ec");
            h.update(c.subject.as_bytes());
            h.update(b"\x1f");
            h.update(c.body.as_bytes());
        }
        for (a, turns) in &self.agents {
            h.update(b"\x1ea");
            h.update(a.id.as_bytes());
            for t in turns {
                h.update(b"\x1f");
                h.update(t.asked.as_bytes());
                h.update(b"\x1f");
                h.update(t.report.as_deref().unwrap_or_default().as_bytes());
            }
            if let Some(c) = &a.tests {
                h.update(format!("\x1et{}{}", c.command, c.passed).as_bytes());
            }
        }
        short_hash(&hex::encode(h.finalize()))
    }

    fn checks(&self) -> Vec<&CheckResult> {
        self.agents
            .iter()
            .filter_map(|(a, _)| a.tests.as_ref())
            .collect()
    }
}

/// What the writer answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub title: Option<String>,
    pub body: String,
    /// Who wrote it, for the footer: `claude`, `codex`, ...
    pub by: String,
}

/// What the summary section of a body says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// `agent` or `plain`.
    pub writer: String,
    pub fingerprint: String,
    /// Hash of the section's text after the meta line.
    pub text: String,
    /// Hash of the title the agent gave, when it gave one.
    pub title: Option<String>,
}

/// The summary section of `body`: its meta, and whether its text is still
/// what agentvc wrote. `None`: there is none, or it predates the meta.
pub fn section_of(body: &str) -> Option<(Meta, bool)> {
    let a = body.find(SUMMARY_BEGIN)?;
    let b = body.find(SUMMARY_END)?;
    if b < a {
        return None;
    }
    let inner = &body[a + SUMMARY_BEGIN.len()..b];
    let start = inner.find(META)?;
    let end = start + inner[start..].find("-->")? + 3;
    let mut meta = Meta::default();
    for kv in inner[start + META.len()..end - 3].split_whitespace() {
        match kv.split_once('=') {
            Some(("writer", v)) => meta.writer = v.into(),
            Some(("from", v)) => meta.fingerprint = v.into(),
            Some(("text", v)) => meta.text = v.into(),
            Some(("title", v)) => meta.title = Some(v.into()),
            _ => {}
        }
    }
    let unedited = text_hash(&inner[end..]) == meta.text;
    Some((meta, unedited))
}

/// A summary section around `text`, with its meta.
pub fn section(text: &str, writer: &str, fingerprint: &str, title: Option<&str>) -> String {
    let text = format!("\n{}\n", text.trim());
    let title = title
        .map(|t| format!(" title={}", text_hash(t)))
        .unwrap_or_default();
    format!(
        "{SUMMARY_BEGIN}\n{META}writer={writer} from={fingerprint} text={}{title} -->{text}{SUMMARY_END}",
        text_hash(&text)
    )
}

/// The hash of a PR title, as the meta keeps it.
pub fn title_hash(title: &str) -> String {
    text_hash(title)
}

fn text_hash(text: &str) -> String {
    // GitHub may turn \n into \r\n when a person saves the body.
    let norm: String = text.replace("\r\n", "\n").trim().to_string();
    short_hash(&hex::encode(Sha256::digest(norm.as_bytes())))
}

fn short_hash(h: &str) -> String {
    h[..12.min(h.len())].to_string()
}

/// The text of a section an agent wrote: its description, then the files
/// and commits folded, then who wrote it.
pub fn agent_text(w: &Written, m: &Material) -> String {
    let mut s = w.body.trim().to_string();
    s += "\n\n";
    s += &files_details(&m.files);
    let subjects = distinct(m.commits.iter().map(|c| c.subject.as_str()));
    if !subjects.is_empty() {
        s += &format!(
            "\n<details><summary>Commits ({})</summary>\n\n",
            subjects.len()
        );
        for sub in subjects {
            s += &format!("- {}\n", sub.replace('<', "&lt;"));
        }
        s += "\n</details>\n";
    }
    let agents: Vec<&str> = m.agents.iter().map(|(a, _)| a.id.as_str()).collect();
    s += &format!(
        "\n<sub>Written by {} from the diff{}{} on `agentvc stack submit`; rewritten when the code changes, kept once you edit it.</sub>",
        w.by,
        match (m.commits.len(), agents.is_empty()) {
            (1, true) => " and the commit".to_string(),
            (n, true) => format!(" and {n} commits"),
            (1, false) => ", the commit".to_string(),
            (n, false) => format!(", {n} commits"),
        },
        if agents.is_empty() {
            String::new()
        } else {
            format!(" and agent {}'s conversation", agents.join(", "))
        }
    );
    s
}

fn files_details(files: &[FileStat]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let ins: usize = files.iter().filter_map(|f| f.insertions).sum();
    let del: usize = files.iter().filter_map(|f| f.deletions).sum();
    let mut s = format!(
        "<details><summary>{} file{} changed, +{ins} −{del}</summary>\n\n| File | + | − |\n|---|--:|--:|\n",
        files.len(),
        if files.len() == 1 { "" } else { "s" }
    );
    for f in files.iter().take(100) {
        let (a, d) = match (f.insertions, f.deletions) {
            (Some(a), Some(d)) => (a.to_string(), d.to_string()),
            _ => ("binary".into(), String::new()),
        };
        s += &format!("| `{}` | {a} | {d} |\n", f.path.replace(['`', '|'], "'"));
    }
    if files.len() > 100 {
        s += &format!("| and {} more | | |\n", files.len() - 100);
    }
    s += "\n</details>\n";
    s
}

fn distinct<'a>(it: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = std::collections::HashSet::new();
    it.filter(|s| !s.is_empty() && seen.insert(*s)).collect()
}

/// The prompt the writer gets.
pub fn prompt(m: &Material) -> String {
    let mut p = String::new();
    p += "Write the title and description of the GitHub pull request for the change below.\n\n";
    p += &format!(
        "Branch `{}`, into `{}` (trunk `{}`).",
        m.branch, m.base, m.trunk
    );
    if !m.below.is_empty() || !m.above.is_empty() {
        p += " It is part of a stack of PRs:";
        if !m.below.is_empty() {
            p += &format!(" below it {}", m.below.join(", "));
        }
        if !m.above.is_empty() {
            p += &format!(
                "{} above it {}",
                if m.below.is_empty() { "" } else { ";" },
                m.above.join(", ")
            );
        }
        p += ". Describe only what this PR changes; the stack list is added separately.";
    }
    p += "\n\n";

    for (a, turns) in &m.agents {
        p += &format!(
            "## The AI agent that did the work ({}, {} runner)\n\n",
            a.id, a.runner
        );
        for (i, t) in turns.iter().enumerate() {
            p += &format!("### Turn {}: the person asked\n\n", i + 1);
            p += &clip(&t.asked, ASKED_MAX);
            p += "\n\n";
            if let Some(r) = &t.report {
                p += "### The agent reported\n\n";
                p += &clip(r, REPORT_MAX);
                p += "\n\n";
            }
        }
    }
    let checks = m.checks();
    if !checks.is_empty() {
        p += "## Checks the agent ran when it finished\n\n";
        for c in checks {
            p += &format!(
                "- `{}`: {} (exit {}, {}s)\n",
                c.command,
                if c.passed { "passed" } else { "FAILED" },
                c.exit_code
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "none".into()),
                c.duration_ms / 1000
            );
            if !c.passed && !c.tail.is_empty() {
                p += "  last lines:\n";
                for l in c.tail.iter().rev().take(10).rev() {
                    p += &format!("    {l}\n");
                }
            }
        }
        p += "\n";
    }

    p += &format!("## Commits ({}, oldest first)\n\n", m.commits.len());
    for c in &m.commits {
        p += &format!("- {}\n", c.subject);
        if !c.body.is_empty() {
            for l in clip(&c.body, ASKED_MAX).lines() {
                p += &format!("  {l}\n");
            }
        }
    }
    p += "\n## Files changed\n\n";
    for f in &m.files {
        match (f.insertions, f.deletions) {
            (Some(a), Some(d)) => p += &format!("- {} +{a} -{d}\n", f.path),
            _ => p += &format!("- {} (binary)\n", f.path),
        }
    }
    p += "\n## Diff\n\n```diff\n";
    p += &clip_diff(&m.diff);
    p += "\n```\n\n";
    p += FORMAT;
    p
}

const FORMAT: &str = r#"## What to write

Answer in exactly this shape, nothing before or after it:

TITLE: <the PR title: imperative, specific, at most 72 characters, no trailing period, no "PR:" prefix>
---
## Summary

<2 to 4 sentences: what this PR does and the outcome, for someone who has not seen the work.>

## Why

<The problem or motivation, concretely. Use what the person asked the agent and what the commits say; do not invent requirements.>

## Changes

### <Area, e.g. a module, a command, the UI>

- <What changed and how, naming files, functions, commands or flags in `backticks`. Group related edits; one idea per bullet. Explain what each change does and why, not every line of code.>

<more ### areas as needed; one area is fine for a small change>

## Testing

- <What the author of the change ran and the result, from the checks, the agent's reports and the commits above. Name new or changed tests. If no results were recorded, say "No test results were recorded with this change." and list what a reviewer should run.>

## Risks and review notes

- <Behaviour changes, compatibility, data or migration concerns, performance, anything left undone, and where a reviewer should look first. If the risk is low, say why in one line.>

Rules: be specific and accurate to the diff; no filler, no marketing words, no emoji; keep it as long as the change needs and no longer (a one-line fix gets a short description); GitHub Markdown only; never hard-wrap: GitHub shows every newline as a line break, so write each paragraph and each bullet on one line; do not list every file (a file table is added for you); write about the change, not about yourself (never "I"); do not mention agentvc's process, the agent's turns, or that you are an AI; no attribution, signature or "Generated with" lines.
"#;

/// The diff, each file's part capped, the whole capped, and what was cut
/// listed.
pub(crate) fn clip_diff(diff: &str) -> String {
    let mut out = String::new();
    let mut cut: Vec<String> = Vec::new();
    for part in split_files(diff) {
        let name = part
            .lines()
            .next()
            .and_then(|l| l.rsplit(" b/").next())
            .unwrap_or("?")
            .to_string();
        if out.len() + part.len().min(FILE_DIFF_MAX) > DIFF_MAX {
            cut.push(name);
            continue;
        }
        if part.len() > FILE_DIFF_MAX {
            let mut end = FILE_DIFF_MAX;
            while !part.is_char_boundary(end) {
                end -= 1;
            }
            out += &part[..end];
            out += &format!(
                "\n... ({} more bytes of this file not shown)\n",
                part.len() - end
            );
        } else {
            out += part;
        }
    }
    if !cut.is_empty() {
        out += &format!(
            "\n... diff not shown for {} more file(s): {}\n",
            cut.len(),
            cut.join(", ")
        );
    }
    out.replace("```", "`\u{200b}``")
}

fn split_files(diff: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = diff.match_indices("diff --git ").map(|(i, _)| i).collect();
    starts.retain(|&i| i == 0 || diff.as_bytes()[i - 1] == b'\n');
    if starts.is_empty() {
        return if diff.is_empty() { vec![] } else { vec![diff] };
    }
    let mut v = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let e = starts.get(k + 1).copied().unwrap_or(diff.len());
        v.push(&diff[s..e]);
    }
    v
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} …", &text[..end])
}

/// Parse the writer's answer.
pub fn parse(out: &str, by: &str) -> Option<Written> {
    let mut t = out.trim();
    // A whole answer in a code fence.
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or("");
        if let Some(inner) = rest.trim_end().strip_suffix("```") {
            t = inner.trim();
        }
    }
    let mut title = None;
    let mut body = t;
    if let Some(i) = t.find("TITLE:") {
        // Allow a short preamble before it.
        if i < 200 {
            let after = &t[i + "TITLE:".len()..];
            let (line, rest) = after.split_once('\n').unwrap_or((after, ""));
            let line = line.trim().trim_matches('"').trim_end_matches('.').trim();
            if !line.is_empty() {
                let mut l = line.to_string();
                if l.chars().count() > 100 {
                    l = l.chars().take(100).collect();
                }
                title = Some(l);
            }
            let rest = rest.trim_start();
            body = rest.strip_prefix("---").unwrap_or(rest).trim();
        }
    }
    // GitHub shows every newline as a line break: no hard wraps.
    let body = crate::prdesc::unwrap(&strip_attribution(body));
    let body = body.as_str();
    if body.len() < 20 || !body.contains('#') {
        return None;
    }
    Some(Written {
        title,
        body: body.to_string(),
        by: by.to_string(),
    })
}

/// Lines some agent CLIs add to what they write (a "Generated with" line,
/// a session link), at the end.
fn strip_attribution(body: &str) -> String {
    let mut lines: Vec<&str> = body.trim_end().lines().collect();
    while let Some(l) = lines.last() {
        let t = l.trim();
        let attribution = t.is_empty()
            || t == "---"
            || t.contains("Generated with")
            || t.starts_with("Co-Authored-By:")
            || (t.starts_with("https://") && !t.contains(' ') && t.contains("/session"));
        if !attribution {
            break;
        }
        lines.pop();
    }
    lines.join("\n")
}

/// The program that writes descriptions for `settings` (the workspace's
/// effective agent settings), run in `cwd`: `None` when the settings say
/// not to use an agent.
#[derive(Clone, Debug)]
pub struct Writer {
    pub runner: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub command: Option<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

impl Writer {
    pub fn new(settings: &AgentSettings, cwd: &Path) -> Writer {
        let timeout = std::env::var(ENV_TIMEOUT)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_TIMEOUT);
        Writer {
            runner: settings.runner.clone().unwrap_or_else(|| "claude".into()),
            model: settings.model.clone(),
            effort: settings.effort.clone(),
            command: settings.command.clone(),
            cwd: cwd.to_path_buf(),
            timeout: Duration::from_secs(timeout.max(5)),
        }
    }

    /// Write one description. `Err`: why there is none (no program, it
    /// failed, timed out or answered something else).
    pub fn write(&self, m: &Material) -> Result<Written, String> {
        let tag = format!("pr-{}-{}", crate::stack::slug(&m.branch), m.fingerprint());
        let env = [("AGENTVC_PR_BRANCH", m.branch.as_str())];
        let out = self.ask(SYSTEM, &prompt(m), &tag, &env, None)?;
        parse(&out, &self.by()).ok_or_else(|| {
            format!(
                "the {} runner answered something that is not a description",
                self.runner
            )
        })
    }

    /// Run the program once with `prompt`, able to read files only, and give
    /// back what it answered. With `on_start` it leads its own process
    /// group, and `on_start` gets its process id.
    pub(crate) fn ask(
        &self,
        system: &str,
        prompt: &str,
        tag: &str,
        env: &[(&str, &str)],
        on_start: Option<&dyn Fn(i64)>,
    ) -> Result<String, String> {
        let out_file =
            std::env::temp_dir().join(format!("agentvc-{}-{tag}.md", std::process::id()));
        let mut cmd = self.command(&out_file, system, prompt);
        cmd.envs(env.iter().copied());
        #[cfg(unix)]
        if on_start.is_some() {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.current_dir(&self.cwd)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start the {} runner: {e}", self.runner))?;
        if let Some(f) = on_start {
            f(child.id() as i64);
        }
        let mut stdin = child.stdin.take();
        let feed = std::thread::spawn({
            let p = prompt.to_string();
            move || {
                if let Some(s) = stdin.as_mut() {
                    let _ = s.write_all(p.as_bytes());
                }
                drop(stdin);
            }
        });
        let mut stdout = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            s
        });
        let mut stderr = child.stderr.take().expect("piped");
        let err_reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if started.elapsed() > self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&out_file);
                    return Err(format!(
                        "the {} runner took longer than {}s",
                        self.runner,
                        self.timeout.as_secs()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(e.to_string()),
            }
        };
        let _ = feed.join();
        let mut out = reader.join().unwrap_or_default();
        let err = err_reader.join().unwrap_or_default();
        if let Ok(s) = std::fs::read_to_string(&out_file) {
            if !s.trim().is_empty() {
                out = s;
            }
        }
        let _ = std::fs::remove_file(&out_file);
        if !status.success() {
            let tail: String = err
                .lines()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" ");
            return Err(format!(
                "the {} runner failed ({status}): {tail}",
                self.runner
            ));
        }
        Ok(out)
    }

    /// The program's name for people, with its model.
    pub(crate) fn by(&self) -> String {
        match (&self.runner[..], &self.model) {
            ("claude", Some(m)) => format!("Claude Code ({m})"),
            ("claude", None) => "Claude Code".into(),
            ("codex", Some(m)) => format!("Codex ({m})"),
            ("codex", None) => "Codex".into(),
            ("cursor", _) => "Cursor".into(),
            _ => "an agent".into(),
        }
    }

    fn command(&self, out_file: &Path, system: &str, prompt: &str) -> Command {
        let sh = |script: &str| {
            let mut c = Command::new("sh");
            c.arg("-c").arg(script);
            c.env("AGENTVC_AGENT_MODEL", self.model.as_deref().unwrap_or(""))
                .env("AGENTVC_AGENT_EFFORT", self.effort.as_deref().unwrap_or(""))
                .env("AGENTVC_PR_OUT", out_file);
            c
        };
        match self.runner.as_str() {
            "codex" => {
                let mut c = sh(CODEX);
                if let Some(p) = crate::resolve_tool("codex") {
                    c.env("AGENTVC_CODEX", p);
                }
                c
            }
            "cursor" => {
                // Cursor's CLI takes the prompt as an argument.
                let mut c = sh(CURSOR);
                if let Some(p) = crate::resolve_tool("cursor") {
                    c.env("AGENTVC_CURSOR", p);
                }
                c.env(
                    "AGENTVC_AGENT_PROMPT",
                    format!("{system}\n\n{}", clip(prompt, 100_000)),
                );
                c
            }
            "command" => sh(self.command.as_deref().unwrap_or("false")),
            _ => {
                let program = crate::resolve_tool("claude").map_or_else(
                    || std::env::var(crate::agent::ENV_CLAUDE).unwrap_or_else(|_| "claude".into()),
                    |p| p.display().to_string(),
                );
                let mut c = Command::new(program);
                c.arg("-p")
                    .args(["--output-format", "text"])
                    .args(["--tools", "Read,Grep,Glob"])
                    .args(["--allowedTools", "Read,Grep,Glob"])
                    .args(["--permission-mode", "default"])
                    .arg("--strict-mcp-config")
                    .arg("--no-session-persistence")
                    // The person's own settings (sign-in, model), not the
                    // project's hooks, which would snapshot each read.
                    .args(["--setting-sources", "user"])
                    .arg("--append-system-prompt")
                    .arg(system);
                if let Some(m) = &self.model {
                    c.arg("--model").arg(m);
                }
                if let Some(e) = &self.effort {
                    c.arg("--effort").arg(e);
                }
                c
            }
        }
    }
}

/// Codex, read-only, prompt on stdin, last message to a file.
const CODEX: &str = r#"exec "${AGENTVC_CODEX:-codex}" exec --sandbox read-only --skip-git-repo-check ${AGENTVC_AGENT_MODEL:+-m "$AGENTVC_AGENT_MODEL"} ${AGENTVC_AGENT_EFFORT:+-c "model_reasoning_effort=\"$AGENTVC_AGENT_EFFORT\""} --output-last-message "$AGENTVC_PR_OUT" -"#;
/// Cursor's CLI in print mode, no file edits.
const CURSOR: &str = r#"exec "${AGENTVC_CURSOR:-cursor-agent}" -p --output-format text ${AGENTVC_AGENT_MODEL:+--model "$AGENTVC_AGENT_MODEL"} "$AGENTVC_AGENT_PROMPT""#;

#[cfg(test)]
mod tests {
    use super::*;

    fn material() -> Material {
        Material {
            branch: "fast-kernel".into(),
            base: "main".into(),
            trunk: "main".into(),
            commits: vec![CommitText {
                subject: "how is it compared to triton?".into(),
                body: String::new(),
            }],
            files: crate::prdesc::parse_numstat("10\t2\tsrc/k.py\n"),
            diff: "diff --git a/src/k.py b/src/k.py\n--- a/src/k.py\n+++ b/src/k.py\n@@ -1 +1 @@\n-a\n+b\n".into(),
            ..Default::default()
        }
    }

    #[test]
    fn answers_parse_into_title_and_body() {
        let w = parse(
            "TITLE: Tile the sparse attention kernel.\n---\n## Summary\n\nTiles the kernel for a 1.8x speedup on long sequences.\n",
            "Claude Code",
        )
        .unwrap();
        assert_eq!(w.title.as_deref(), Some("Tile the sparse attention kernel"));
        assert!(w.body.starts_with("## Summary"), "{}", w.body);
        let fenced = parse(
            "```markdown\nTITLE: X\n---\n## Summary\n\nSomething long enough to count as a body.\n```",
            "c",
        )
        .unwrap();
        assert_eq!(fenced.title.as_deref(), Some("X"));
        assert!(fenced.body.ends_with("body."), "{}", fenced.body);
        assert!(parse("I could not do that.", "c").is_none());
        let signed = parse(
            "TITLE: X\n---\n## Summary\n\nA body long enough.\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\nhttps://claude.ai/code/session_01\n",
            "c",
        )
        .unwrap();
        assert!(signed.body.ends_with("long enough."), "{}", signed.body);
    }

    #[test]
    fn sections_know_when_they_were_edited() {
        let s = section("## Summary\n\nHello there.", "agent", "abc", Some("T"));
        let body = format!("stack\n\n{s}\n\nfooter");
        let (meta, unedited) = section_of(&body).unwrap();
        assert_eq!(meta.writer, "agent");
        assert_eq!(meta.fingerprint, "abc");
        assert_eq!(meta.title, Some(title_hash("T")));
        assert!(unedited);
        // GitHub's \r\n is not an edit; a changed word is.
        assert!(section_of(&body.replace('\n', "\r\n")).unwrap().1);
        assert!(!section_of(&body.replace("Hello", "Hi")).unwrap().1);
        // Sections from before the meta have none.
        assert!(section_of(&format!("{SUMMARY_BEGIN}\nold\n{SUMMARY_END}")).is_none());
    }

    #[test]
    fn the_prompt_carries_the_work_and_the_fingerprint_follows_it() {
        let m = material();
        let p = prompt(&m);
        assert!(p.contains("how is it compared to triton?"), "{p}");
        assert!(p.contains("+b"), "{p}");
        assert!(p.contains("TITLE:"), "{p}");
        let mut other = m.clone();
        assert_eq!(m.fingerprint(), other.fingerprint());
        other.diff.push_str("+c\n");
        assert_ne!(m.fingerprint(), other.fingerprint());
    }

    #[test]
    fn big_diffs_are_cut_per_file_and_listed() {
        let mut d = String::new();
        for i in 0..20 {
            d += &format!("diff --git a/f{i} b/f{i}\n+{}\n", "x".repeat(60_000));
        }
        let c = clip_diff(&d);
        assert!(c.len() < DIFF_MAX + 2_000, "{}", c.len());
        assert!(c.contains("more bytes of this file not shown"));
        assert!(c.contains("diff not shown for"), "{}", &c[c.len() - 200..]);
    }

    #[test]
    fn a_command_runner_writes_the_description() {
        let dir = tempfile::tempdir().unwrap();
        let w = Writer {
            runner: "command".into(),
            model: None,
            effort: None,
            // Reads the prompt from stdin, as an agent CLI would.
            command: Some(
                "grep -q 'triton' && printf 'TITLE: Compare with Triton\\n---\\n## Summary\\n\\nBenchmarks the kernel against Triton.\\n'"
                    .into(),
            ),
            cwd: dir.path().to_path_buf(),
            timeout: Duration::from_secs(20),
        };
        let out = w.write(&material()).unwrap();
        assert_eq!(out.title.as_deref(), Some("Compare with Triton"));
        let text = agent_text(&out, &material());
        assert!(
            text.contains("<summary>1 file changed, +10 −2</summary>"),
            "{text}"
        );
        assert!(text.contains("| `src/k.py` | 10 | 2 |"), "{text}");
        let failing = Writer {
            command: Some("echo nope >&2; exit 3".into()),
            ..w.clone()
        };
        assert!(failing.write(&material()).unwrap_err().contains("nope"));
        let slow = Writer {
            command: Some("sleep 30".into()),
            timeout: Duration::from_secs(1),
            ..w
        };
        assert!(slow.write(&material()).unwrap_err().contains("longer than"));
    }
}
