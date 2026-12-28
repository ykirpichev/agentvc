//! Google Antigravity integration: `agentvc integrate antigravity` writes
//! the MCP server config and an always-on rule describing the stack
//! workflow, for the Antigravity IDE and CLI (`agy`), which read the same
//! `.agents/` folder. `--remove` reverts both.
//!
//! Formats: <https://www.antigravity.google/docs/cli/mcp>,
//! <https://antigravity.google/docs/rules>.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cursor::{
    obj, remove_json, remove_rule, strip_mcp, write_json, write_text, IntegrateResult, WORKFLOW,
};
use crate::error::Result;

pub fn mcp_path(root: &Path) -> PathBuf {
    root.join(".agents/mcp_config.json")
}
pub fn rule_path(root: &Path) -> PathBuf {
    root.join(".agents/rules/agentvc.md")
}

fn rule() -> String {
    format!(
        "---\ntrigger: always_on\n---\n<!-- written by agentvc integrate antigravity -->\n{WORKFLOW}"
    )
}

/// Write (or with `remove`, revert) Antigravity's config for the checkout at
/// `root`. `exe` is an absolute path: started from the Dock, Antigravity
/// does not have the shell's `PATH`. So is the checkout, for want of a
/// documented variable for it, which makes the MCP config this folder's own.
pub fn integrate(root: &Path, exe: &str, remove: bool) -> Result<IntegrateResult> {
    let files = if remove {
        vec![
            remove_json(&mcp_path(root), strip_mcp)?,
            remove_rule(&rule_path(root))?,
        ]
    } else {
        vec![
            write_json(&mcp_path(root), |v| {
                let servers = obj(v).entry("mcpServers").or_insert_with(|| json!({}));
                obj(servers).insert(
                    "agentvc".into(),
                    json!({ "command": exe, "args": ["mcp", "--space", root] }),
                );
            })?,
            write_text(&rule_path(root), &rule())?,
        ]
    };
    if remove {
        // Directories we created, once nothing else is in them.
        for d in [root.join(".agents/rules"), root.join(".agents")] {
            let _ = fs::remove_dir(d);
        }
    }
    Ok(IntegrateResult {
        editor: "antigravity",
        removed: remove,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::FileAction;
    use serde_json::Value;

    #[test]
    fn writes_the_mcp_server_and_rule_and_remove_reverts_them() {
        let tmp = crate::testutil::tempdir();
        let root = tmp.path();
        let r = integrate(root, "/opt/agentvc", false).unwrap();
        assert!(r.files.iter().all(|f| f.action == FileAction::Created));
        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(mcp_path(root)).unwrap()).unwrap();
        let s = &mcp["mcpServers"]["agentvc"];
        assert_eq!(s["command"], "/opt/agentvc");
        assert_eq!(s["args"], json!(["mcp", "--space", root]));
        let rule = fs::read_to_string(rule_path(root)).unwrap();
        assert!(rule.starts_with("---\ntrigger: always_on\n---\n"), "{rule}");
        assert!(rule.contains("stack_create"));

        let r = integrate(root, "/opt/agentvc", true).unwrap();
        assert!(r.files.iter().all(|f| f.action == FileAction::Removed));
        assert!(!root.join(".agents").exists());
    }

    #[test]
    fn keeps_the_users_own_servers_and_rules() {
        let tmp = crate::testutil::tempdir();
        let root = tmp.path();
        fs::create_dir_all(root.join(".agents/rules")).unwrap();
        fs::write(
            mcp_path(root),
            r#"{"mcpServers":{"github":{"command":"gh-mcp"}}}"#,
        )
        .unwrap();
        fs::write(root.join(".agents/rules/style.md"), "be nice").unwrap();
        integrate(root, "/opt/agentvc", false).unwrap();
        integrate(root, "/opt/agentvc", true).unwrap();
        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(mcp_path(root)).unwrap()).unwrap();
        assert_eq!(
            mcp,
            json!({ "mcpServers": { "github": { "command": "gh-mcp" } } })
        );
        assert!(root.join(".agents/rules/style.md").exists());
    }
}
