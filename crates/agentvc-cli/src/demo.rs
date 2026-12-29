//! `agentvc demo`: a throwaway repo to try agentvc on.
//!
//! Three workspaces with their own stacks, agents in every state and review
//! comments, made by the scripts the project's own screenshots come from.
//! The agents are shell scripts, so nothing is spent and no account is
//! needed. Everything, agentvc's own state included, is in one folder;
//! `agentvc demo --stop` deletes it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

const SCRIPTS: [(&str, &str); 3] = [
    (
        "demo-space.sh",
        include_str!("../../../integrations/vscode/scripts/demo-space.sh"),
    ),
    (
        "demo-workspaces.sh",
        include_str!("../../../integrations/vscode/scripts/demo-workspaces.sh"),
    ),
    (
        "demo-agents.sh",
        include_str!("../../../integrations/vscode/scripts/demo-agents.sh"),
    ),
];
/// Says a folder is a demo, so that only a demo is ever deleted.
const MARKER: &str = ".agentvc-demo";

#[derive(clap::Args)]
pub struct DemoArgs {
    /// Where to put it. Defaults to `agentvc-demo` in the temp folder.
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Port of its review UI. Defaults to a free one.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Stop it and delete everything it made.
    #[arg(long)]
    stop: bool,
}

fn fail(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    agentvc_core::Error::Stack {
        code,
        message: message.into(),
        details: None,
    }
    .into()
}

pub fn run(a: &DemoArgs) -> anyhow::Result<(Value, String)> {
    if cfg!(windows) {
        return Err(fail(
            "demo_unsupported",
            "the demo is made by bash scripts and runs on macOS and Linux only",
        ));
    }
    let dir = match &a.dir {
        Some(d) => std::path::absolute(d)?,
        None => std::env::temp_dir().join("agentvc-demo"),
    };
    let exists = dir.join(MARKER).is_file();
    if a.stop {
        if !exists {
            return Err(fail(
                "no_demo",
                format!("there is no demo at {}", dir.display()),
            ));
        }
        remove(&dir)?;
        return Ok((
            json!({ "stopped": dir }),
            format!("stopped the demo and deleted {}", dir.display()),
        ));
    }
    if exists {
        remove(&dir)?;
    } else if dir.read_dir().is_ok_and(|mut d| d.next().is_some()) {
        return Err(fail(
            "folder_not_empty",
            format!("{} has files in it; name another --dir", dir.display()),
        ));
    }
    let bin = std::env::current_exe()?
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    std::fs::create_dir_all(dir.join("scripts"))?;
    std::fs::write(dir.join(MARKER), "Made by `agentvc demo`.\n")?;
    for (name, text) in SCRIPTS {
        std::fs::write(dir.join("scripts").join(name), text)?;
    }
    eprintln!("Making a demo repo with stacks and agents (about 20 seconds)...");
    // The scripts start from an empty folder of their own.
    let files = dir.join("files");
    script(&dir, "demo-workspaces.sh", &files, &bin, &["--no-daemon"])?;
    script(&dir, "demo-agents.sh", &files, &bin, &[])?;

    let repo = files.join("invoices");
    let out = tool(&dir, &bin.join("agentvcd"))
        .args(["start", "--json", "--pr-poll-secs", "0", "--port"])
        .arg(a.port.to_string())
        .current_dir(&repo)
        .output()
        .map_err(|e| fail("demo_failed", format!("cannot start agentvcd: {e}")))?;
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let Some(url) = v["url"].as_str().filter(|_| out.status.success()) else {
        return Err(fail(
            "demo_failed",
            format!(
                "agentvcd did not start: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    };
    let stop = match &a.dir {
        Some(_) => format!("agentvc demo --stop --dir {}", dir.display()),
        None => "agentvc demo --stop".into(),
    };
    let text = format!(
        "\nThe demo is at {url}

  1. \"Needs you\": answer the agent that asks, approve the one that wants to run a command.
  2. Open the branch csv-docs: read its diff, comment on a line.
  3. Drag one branch onto another to restack; the arrow beside Sync undoes it.

Its agents are scripts: nothing is spent, and nothing leaves this machine.
The repo is {}
When you are done: {stop}",
        repo.display()
    );
    Ok((json!({ "url": url, "dir": dir, "repo": repo }), text))
}

/// `program` with the demo's own agentvc home, away from your settings and
/// your git config (signing, hooks).
fn tool(dir: &Path, program: &Path) -> Command {
    let mut c = Command::new(program);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("AGENTVC_") {
            c.env_remove(k);
        }
    }
    c.env("AGENTVC_HOME", dir.join("home"))
        .env("GIT_CONFIG_GLOBAL", dir.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null());
    c
}

fn script(dir: &Path, name: &str, to: &Path, bin: &Path, more: &[&str]) -> anyhow::Result<()> {
    let out = tool(dir, Path::new("bash"))
        .arg(dir.join("scripts").join(name))
        .arg(to)
        .arg(bin)
        .args(more)
        .current_dir(dir)
        .output()
        .map_err(|e| {
            fail(
                "demo_needs_bash",
                format!("the demo is made by a bash script, and bash did not start: {e}"),
            )
        })?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last: Vec<&str> = err.lines().rev().take(5).collect();
    Err(fail(
        "demo_failed",
        format!(
            "{name} failed: {}",
            last.into_iter().rev().collect::<Vec<_>>().join("\n")
        ),
    ))
}

/// Stop the demo's daemon and agents, and delete its folder.
fn remove(dir: &Path) -> anyhow::Result<()> {
    let repo = dir.join("files").join("invoices");
    if repo.is_dir() {
        let bin = std::env::current_exe()?;
        let _ = tool(dir, &bin.with_file_name("agentvcd"))
            .arg("stop")
            .current_dir(&repo)
            .output();
        // As commands of their own, so that nothing of the demo gets into
        // this process's agentvc home.
        let agents = |args: &[&str]| -> Value {
            tool(dir, &bin)
                .args(args)
                .arg("--json")
                .current_dir(&repo)
                .output()
                .ok()
                .and_then(|o| serde_json::from_slice(&o.stdout).ok())
                .unwrap_or(Value::Null)
        };
        let list = agents(&["agent", "ls"]);
        for id in list["agents"].as_array().into_iter().flatten() {
            if let Some(id) = id["id"].as_str() {
                agents(&["agent", "stop", id]);
            }
        }
        // Their workers write a last record.
        std::thread::sleep(std::time::Duration::from_millis(800));
    }
    std::fs::remove_dir_all(dir).map_err(|e| {
        fail(
            "demo_failed",
            format!("cannot delete {}: {e}", dir.display()),
        )
    })
}
