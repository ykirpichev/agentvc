//! The build lock: one build or check at a time per space on this machine.
//!
//! Some build systems can't run twice at once (one output tree, one daemon,
//! or simply not enough cores and memory for two monorepo builds), so a
//! workspace can ask its agents to take turns. The lock is an OS file lock
//! ([`crate::filelock`]) at `$AGENTVC_HOME/build-locks/<space id>.lock`, so
//! it holds across every checkout and agent worktree of the space on this
//! machine, and the kernel lets go when the holder dies.
//!
//! Who takes it:
//!
//! - `agentvc build-lock -- <command>` runs a command holding it (people and
//!   scripts can use it too);
//! - an agent's check command runs holding it;
//! - inside an agent's worktree, the build tools named by the workspace's
//!   `build_commands` setting (cargo, make, bazel, ... by default) are
//!   wrapped by small shims on `PATH` ([`write_shims`]) that call
//!   `agentvc build-lock`, so the agent's own builds take turns too, whatever
//!   runner it uses.
//!
//! A command run under the lock gets `AGENTVC_BUILD_LOCK_HELD=1`, so nested
//! build tools (`make` running `cargo`) don't wait for themselves.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;

use crate::error::{Error, IoContext, Result};
use crate::filelock::{self, FileLock, Holder};
use crate::stack::Window;

/// Set in the environment of a command that runs holding the lock.
pub const ENV_HELD: &str = "AGENTVC_BUILD_LOCK_HELD";
/// The agent's shim directory, taken off `PATH` before the real tool runs.
pub const ENV_SHIMS: &str = "AGENTVC_BUILD_SHIMS";
/// Build tools wrapped when a workspace turns the lock on and names none.
/// Package managers and dev servers are left out: a long-running `npm run
/// dev` would hold the lock for hours.
pub const DEFAULT_COMMANDS: &[&str] = &[
    "cargo",
    "make",
    "gmake",
    "bazel",
    "bazelisk",
    "buck2",
    "gradle",
    "mvn",
    "ninja",
    "xcodebuild",
];
const POLL: Duration = Duration::from_millis(250);
/// How often a waiter says it is still waiting.
const SAY_EVERY: Duration = Duration::from_secs(30);

/// The lock file of the space `w` belongs to.
pub fn lock_path(w: &Window) -> PathBuf {
    let id = crate::checkouts::describe(w).map(|s| s.id);
    match (crate::checkouts::home(), id) {
        (Some(h), Some(id)) => h.join("build-locks").join(format!("{id}.lock")),
        // No home or no space: this clone's worktrees still share it.
        _ => w.common_dir.join("agentvc").join("build.lock"),
    }
}

/// Whether the build lock is free, and who holds it if not.
#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub path: PathBuf,
    pub held: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder: Option<Holder>,
}

/// Who holds the build lock of the space containing `cwd`.
pub fn status(cwd: &Path) -> Result<Status> {
    let w = Window::open(cwd)?;
    let path = lock_path(&w);
    if !path.exists() {
        return Ok(Status {
            path,
            held: false,
            holder: None,
        });
    }
    let probe = filelock::acquire(&path, Duration::ZERO, POLL)?;
    Ok(match probe {
        Ok(_free) => Status {
            path,
            held: false,
            holder: None,
        },
        Err(holder) => Status {
            path,
            held: true,
            holder,
        },
    })
}

fn busy(path: &Path, holder: Option<&Holder>, waited: Duration) -> Error {
    Error::Stack {
        code: "build_lock_busy",
        message: format!(
            "the build lock is still held after {}s{}",
            waited.as_secs(),
            holder
                .map(|h| format!(" by {}", h.describe()))
                .unwrap_or_default()
        ),
        details: Some(json!({ "path": path, "holder": holder })),
    }
}

/// Take the lock at `path` as `label`, waiting up to `wait` (forever when
/// `None`). `on_wait` hears who holds it when the wait starts, then every
/// half minute.
pub fn hold(
    path: &Path,
    label: &str,
    wait: Option<Duration>,
    mut on_wait: impl FnMut(Option<&Holder>, Duration),
) -> Result<FileLock> {
    let start = Instant::now();
    let mut said: Option<Instant> = None;
    loop {
        match filelock::acquire_as(path, Duration::ZERO, POLL, Some(label))? {
            Ok(l) => return Ok(l),
            Err(holder) => {
                let waited = start.elapsed();
                if let Some(max) = wait {
                    if waited >= max {
                        return Err(busy(path, holder.as_ref(), waited));
                    }
                }
                if said.is_none_or(|t| t.elapsed() >= SAY_EVERY) {
                    on_wait(holder.as_ref(), waited);
                    said = Some(Instant::now());
                }
                std::thread::sleep(POLL);
            }
        }
    }
}

/// `PATH` without the agent's shim directory, so the real tool runs.
fn path_without_shims() -> Option<OsString> {
    let shims = std::env::var_os(ENV_SHIMS).filter(|s| !s.is_empty())?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&path)
        .filter(|p| p.as_os_str() != shims.as_os_str())
        .collect();
    std::env::join_paths(kept).ok()
}

/// What [`run`] did.
#[derive(Clone, Debug, Serialize)]
pub struct Ran {
    /// The command's exit code (128 + the signal when a signal ended it).
    pub exit_code: i32,
    /// How long it waited for the lock.
    pub waited_ms: u128,
    /// Whether it took the lock (false when its caller already held it).
    pub locked: bool,
    pub path: PathBuf,
}

/// Run `argv` holding the build lock of the space containing `cwd`. Inside
/// a command that already holds it, just runs it. `say` hears waiting
/// messages (for stderr).
pub fn run(
    cwd: &Path,
    argv: &[OsString],
    wait: Option<Duration>,
    mut say: impl FnMut(&str),
) -> Result<Ran> {
    let (program, args) = argv.split_first().ok_or_else(|| Error::Stack {
        code: "command_required",
        message: "give the command to run after --".into(),
        details: None,
    })?;
    let path = lock_path(&Window::open(cwd)?);
    let nested = std::env::var_os(ENV_HELD).is_some_and(|v| !v.is_empty());
    let shown = argv
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let start = Instant::now();
    let _held = if nested {
        None
    } else {
        let label = match std::env::var("AGENTVC_AGENT") {
            Ok(a) if !a.is_empty() => format!("{a}: {shown}"),
            _ => shown.clone(),
        };
        Some(hold(&path, &label, wait, |h, waited| {
            say(&format!(
                "agentvc: waiting for the build lock{}{}",
                h.map(|h| format!(" (held by {})", h.describe()))
                    .unwrap_or_default(),
                if waited.as_secs() > 0 {
                    format!(", {}s so far", waited.as_secs())
                } else {
                    String::new()
                }
            ))
        })?)
    };
    let waited_ms = start.elapsed().as_millis();
    let mut cmd = Command::new(program);
    cmd.args(args).env(ENV_HELD, "1");
    if let Some(p) = path_without_shims() {
        cmd.env("PATH", p);
    }
    let status = cmd.status().map_err(|e| Error::Stack {
        code: "command_failed",
        message: format!("could not run {}: {e}", program.to_string_lossy()),
        details: Some(json!({ "command": shown })),
    })?;
    Ok(Ran {
        exit_code: exit_code(&status),
        waited_ms,
        locked: !nested,
        path,
    })
}

fn exit_code(s: &std::process::ExitStatus) -> i32 {
    if let Some(c) = s.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return 128 + sig;
        }
    }
    1
}

/// Whether `name` can be a shim: a bare program name.
fn shimmable(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
        && name != "."
        && name != ".."
}

/// Write one shim per build tool in `commands` into `dir`, each running the
/// real tool through `exe build-lock`. Put `dir` first on the agent's `PATH`
/// and in [`ENV_SHIMS`]. Returns the tools wrapped. Unix only (elsewhere
/// only the check command takes the lock).
pub fn write_shims(dir: &Path, exe: &Path, commands: &[String]) -> Result<Vec<String>> {
    let mut made = Vec::new();
    if !cfg!(unix) {
        return Ok(made);
    }
    std::fs::create_dir_all(dir).at(dir)?;
    let exe = exe.to_string_lossy().replace('\'', r"'\''");
    for name in commands.iter().map(|c| c.trim()) {
        if !shimmable(name) || made.iter().any(|m| m == name) {
            continue;
        }
        let file = dir.join(name);
        let script = format!(
            "#!/bin/sh\n# agentvc build lock: one build at a time in this space (agentvc build-lock --help)\n\
             exec '{exe}' build-lock -- {name} \"$@\"\n"
        );
        std::fs::write(&file, script).at(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).at(&file)?;
        }
        made.push(name.to_string());
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shims_only_for_bare_names() {
        assert!(shimmable("cargo"));
        assert!(shimmable("buck2"));
        assert!(!shimmable("./gradlew"));
        assert!(!shimmable("rm -rf"));
        assert!(!shimmable(".."));
    }

    #[cfg(unix)]
    #[test]
    fn shims_call_build_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let made = write_shims(
            tmp.path(),
            Path::new("/opt/agent vc/agentvc"),
            &["cargo".into(), "cargo".into(), "./x".into(), "make".into()],
        )
        .unwrap();
        assert_eq!(made, vec!["cargo", "make"]);
        let s = std::fs::read_to_string(tmp.path().join("cargo")).unwrap();
        assert!(s.contains("exec '/opt/agent vc/agentvc' build-lock -- cargo \"$@\""));
    }

    #[test]
    fn hold_waits_then_gives_up_with_the_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("b.lock");
        let first = hold(
            &path,
            "agent ag1: cargo build",
            Some(Duration::ZERO),
            |_, _| {},
        )
        .unwrap();
        let mut heard = Vec::new();
        let e = hold(&path, "ag2", Some(Duration::from_millis(300)), |h, _| {
            heard.push(h.map(|h| h.command.clone()))
        })
        .unwrap_err();
        assert_eq!(e.code(), "build_lock_busy");
        #[cfg(unix)]
        assert_eq!(heard, vec![Some("agent ag1: cargo build".to_string())]);
        drop(first);
        hold(&path, "ag2", Some(Duration::ZERO), |_, _| {}).unwrap();
    }
}
