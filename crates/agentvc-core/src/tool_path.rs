//! Where the coding tools agents run with are installed: one lookup shared
//! by the model catalog ([`crate::model_catalog`]) and the agent runner, so
//! the model menu never offers a tool the runner then cannot start.
//!
//! For each runner: its env override (`AGENTVC_CLAUDE`, `AGENTVC_CODEX`,
//! `AGENTVC_CURSOR`) names the program (a path, or a name to look up), else
//! its usual name; a name is looked up on `PATH`, then in the folders the
//! tools' installers use (a daemon started by an editor may not have them on
//! its `PATH`).

use std::path::{Path, PathBuf};

/// The runners whose program is looked up: runner, env override, program.
pub const TOOLS: &[(&str, &str, &str)] = &[
    ("claude", crate::agent::ENV_CLAUDE, "claude"),
    ("codex", "AGENTVC_CODEX", "codex"),
    ("cursor", "AGENTVC_CURSOR", "cursor-agent"),
];

/// The env var naming another program for `runner`, and its usual program.
pub fn tool_names(runner: &str) -> Option<(&'static str, &'static str)> {
    TOOLS
        .iter()
        .find(|(r, ..)| *r == runner)
        .map(|(_, env, prog)| (*env, *prog))
}

/// The program `runner` (`claude`, `codex`, `cursor`) runs, when found.
pub fn resolve_tool(runner: &str) -> Option<PathBuf> {
    resolve_tool_with(runner, &|k| std::env::var(k).ok())
}

/// [`resolve_tool`] with the environment given (`PATH` and `HOME` are read
/// from it too).
pub fn resolve_tool_with(runner: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let (key, default) = tool_names(runner)?;
    let program = env(key)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.to_string());
    which_with(&program, env)
}

/// The program a runner would ask for when not found: its override or usual
/// name, for messages.
pub fn program_name(runner: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let Some((key, default)) = tool_names(runner) else {
        return runner.to_string();
    };
    env(key)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// `program` as a path: as given when it has a slash, else found on `PATH`
/// or in the usual install folders.
pub fn which(program: &str) -> Option<PathBuf> {
    which_with(program, &|k| std::env::var(k).ok())
}

fn which_with(program: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut dirs: Vec<PathBuf> = env("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    dirs.extend(extra_dirs(
        env("HOME").filter(|h| !h.is_empty()).map(PathBuf::from),
    ));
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

/// Where the tools' installers put them, after `PATH`.
fn extra_dirs(home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(h) = home {
        for d in [
            ".local/bin",
            ".claude/local",
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
            ".cargo/bin",
        ] {
            dirs.push(h.join(d));
        }
        if let Some(n) = newest_nvm_node(&h.join(".nvm/versions/node")) {
            dirs.push(n.join("bin"));
        }
    }
    dirs.push("/opt/homebrew/bin".into());
    dirs.push("/usr/local/bin".into());
    dirs
}

/// The newest `vX.Y.Z` folder in nvm's node versions.
fn newest_nvm_node(root: &Path) -> Option<PathBuf> {
    let version = |name: &str| -> Option<Vec<u64>> {
        name.strip_prefix('v')?
            .split('.')
            .map(|p| p.parse().ok())
            .collect()
    };
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let v = version(&e.file_name().to_string_lossy())?;
            Some((v, e.path()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_path_then_path_then_install_folders() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let bin = t.path().join("bin");
        let nvm = home.join(".nvm/versions/node");
        for d in [&bin, &nvm.join("v9.0.0/bin"), &nvm.join("v20.1.0/bin")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(nvm.join("v20.1.0/bin/codex"), "").unwrap();
        std::fs::write(nvm.join("v9.0.0/bin/cursor-agent"), "").unwrap();
        std::fs::write(bin.join("claude"), "").unwrap();
        let vars = |extra: Option<(&'static str, String)>| {
            let home = home.display().to_string();
            let path = bin.display().to_string();
            move |k: &str| match k {
                "HOME" => Some(home.clone()),
                "PATH" => Some(path.clone()),
                _ => extra
                    .as_ref()
                    .filter(|(n, _)| *n == k)
                    .map(|(_, v)| v.clone()),
            }
        };
        let env = vars(None);
        assert_eq!(resolve_tool_with("claude", &env), Some(bin.join("claude")));
        assert_eq!(
            resolve_tool_with("codex", &env),
            Some(nvm.join("v20.1.0/bin/codex"))
        );
        // Only the newest node's folder is looked at.
        assert_eq!(resolve_tool_with("cursor", &env), None);
        let missing = t.path().join("nope/claude").display().to_string();
        let env = vars(Some(("AGENTVC_CLAUDE", missing)));
        assert_eq!(resolve_tool_with("claude", &env), None);
        assert_eq!(resolve_tool_with("command", &env), None);
    }
}
