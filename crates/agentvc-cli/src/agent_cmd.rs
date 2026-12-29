//! `agentvc agent`: start coding agents on a workspace's stack and drive
//! them. See `agentvc_core::agent`.

use std::path::{Path, PathBuf};

use agentvc_core::agent::{self, Agent, AgentState, Mode, StartRequest};
use clap::Subcommand;
use serde_json::{json, Value};

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Start an agent on top of a branch of a workspace's stack. It works in
    /// its own worktree and branch, so the workspace's checkout is never
    /// touched; `land` puts its work on the stack after review.
    Start {
        /// Workspace id, name or directory. Defaults to this one.
        #[arg(long)]
        workspace: Option<String>,
        /// Branch to start from (or the trunk). Defaults to the workspace's
        /// checked-out branch.
        #[arg(long)]
        from: Option<String>,
        /// An older commit of --from to start at.
        #[arg(long)]
        at: Option<String>,
        /// Land as a new version of --from instead of a new branch on top.
        /// Without --revise or --new, the prompt decides: asking to change
        /// the branch itself (squash, reword, fix its review, update its
        /// PR) revises it, anything else is a new branch on top.
        #[arg(long, conflicts_with = "new")]
        revise: bool,
        /// Land as a new branch on top of --from.
        #[arg(long)]
        new: bool,
        #[arg(long)]
        model: Option<String>,
        /// How hard the model thinks: low, medium, high, xhigh or max
        /// (Claude Code); minimal to xhigh (Codex). Defaults to the
        /// workspace's, then the tool's own setting.
        #[arg(long)]
        effort: Option<String>,
        /// Check command run when the agent stops. Defaults to the
        /// workspace's, then `git config agentvc.agent-check`.
        #[arg(long)]
        check: Option<String>,
        /// Run this shell command instead of Claude Code (the prompt is in
        /// $AGENTVC_AGENT_PROMPT).
        #[arg(long)]
        command: Option<String>,
        /// claude, codex, cursor or command. Defaults to the workspace's
        /// (`agentvc workspace agents`).
        #[arg(long)]
        runner: Option<String>,
        /// Claude Code: auto (auto mode, the default), edits, ask or bypass.
        /// Defaults to the workspace's.
        #[arg(long)]
        permissions: Option<String>,
        /// Land its work by itself when it finishes with its checks passing
        /// (the default unless the workspace turns it off).
        #[arg(long, overrides_with = "no_auto_land")]
        auto_land: bool,
        /// Wait for `agentvc agent land` instead.
        #[arg(long)]
        no_auto_land: bool,
        /// What the agent should do. Options may follow it (`--json`); put
        /// `--` before a prompt that starts with `-`.
        #[arg(required = true, num_args = 1..)]
        prompt: Vec<String>,
    },
    /// List agents, newest first: what each works on, its state, and what
    /// needs you.
    Ls {
        /// Include landed and discarded agents.
        #[arg(long)]
        all: bool,
    },
    /// One agent with its conversation and recent steps.
    Show { agent: String },
    /// Reply to an agent: answers its question, or starts another turn
    /// after it stopped. To a working agent it is for its next turn, or
    /// with --now it interrupts the turn and the agent goes on with it.
    Reply {
        /// Working agent: interrupt its turn and go on with this now.
        #[arg(long)]
        now: bool,
        agent: String,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Approve the command an agent is waiting on.
    Approve { agent: String },
    /// Deny the command an agent is waiting on.
    Deny {
        agent: String,
        /// Why, passed to the agent.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Stop an agent; what it did so far is kept.
    Stop { agent: String },
    /// Put the agent's work on its workspace's stack.
    Land { agent: String },
    /// Start an agent that fixes the failing checks of a branch's PR: it
    /// revises the branch, and its fix lands and is pushed to the PR by
    /// itself when its own checks pass. `agentvcd` does this by itself for
    /// each failing PR head unless the workspace's `fix_checks` is manual.
    FixChecks {
        /// The stack branch whose PR fails.
        branch: String,
        /// Workspace id, name or directory. Defaults to this one.
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Throw the agent's work away (its worktree and branch).
    Discard { agent: String },
    /// Feedback waiting for the agent working here (review comments sent to
    /// it, failing PR checks of its branch) that it has not got yet, marked
    /// as got unless --peek (the MCP tool `inbox`). Agents open in the
    /// editor get it by themselves through their hooks; this is for
    /// asking.
    Inbox {
        /// Show it without marking it as got.
        #[arg(long)]
        peek: bool,
    },
    /// The agents open in an editor (Claude Code in VS Code or Cursor) on
    /// this space's workspaces, which review comments and failing checks
    /// go to before a new agent is started.
    Editors,
    /// The models each installed tool offers (Claude Code, Codex, Cursor),
    /// asked from the tool itself and cached for a few hours. These fill the
    /// model menu of the start composer. Each tool's status says whether it
    /// answered, is not installed, did not answer (and why) or is not signed in.
    Models {
        /// Ask the tools again instead of using the cached lists.
        #[arg(long)]
        refresh: bool,
    },
    /// Inside an agent: ask the person one question and wait for the answer
    /// (the MCP tool `ask_human`).
    Ask {
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        question: Vec<String>,
    },
    /// Inside an agent: commit what changed since the last review as one
    /// review on a new branch, stacked on the last one; work continues on
    /// it (the MCP tool `commit_review`).
    Commit {
        /// The new branch's name.
        branch: String,
        /// The commit message: what this review does.
        #[arg(short, long)]
        message: String,
    },
    /// Inside an agent: squash a branch of the workspace's stack into one
    /// commit right away, or reword it with -m (the MCP tool
    /// `squash_branch`). Defaults to the branch the agent started from.
    Squash {
        branch: Option<String>,
        /// The commit message of the squashed commit.
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Inside an agent: fold a branch of the workspace's stack into its
    /// parent right away, so their PRs become one (the MCP tool
    /// `fold_branch`). Defaults to the branch the agent started from.
    Fold { branch: Option<String> },
    /// What agents may do: each workspace's permission level, the Claude
    /// Code setup its agents inherit (settings, allowlists, MCP servers),
    /// the guard rails agentvc adds, and each open agent's mode.
    Permissions,
    /// Inside an agent: the Claude Code `PreToolUse` hook that keeps file
    /// edits inside the agent's worktree. Reads the hook input on stdin.
    #[command(hide = true)]
    Guard,
    /// Inside an agent: ask the person to approve a tool call and wait (the
    /// MCP permission prompt tool `approve`).
    #[command(hide = true)]
    Permission {
        #[arg(long)]
        tool: String,
        /// The tool's input, as JSON.
        #[arg(long)]
        input: String,
    },
}

pub fn state_word(s: AgentState) -> &'static str {
    match s {
        AgentState::Queued => "waiting for a slot",
        AgentState::Running => "working",
        AgentState::Asking => "has a question",
        AgentState::NeedsApproval => "needs your OK",
        AgentState::Ready => "ready to review",
        AgentState::TestsFailing => "tests failing",
        AgentState::Failed => "failed",
        AgentState::Stopped => "stopped",
        AgentState::Landing => "waiting to land",
        AgentState::Landed => "landed",
        AgentState::Discarded => "discarded",
    }
}

fn line(a: &Agent) -> String {
    let mut t = format!(
        "{:<5} {:<18} {}  [{} > {}{}]",
        a.id,
        state_word(a.state),
        a.title,
        a.workspace_name,
        a.start.branch,
        match a.mode {
            Mode::New | Mode::Auto => "",
            Mode::Revise => ", revise",
            Mode::Resolve => ", resolve clash",
        }
    );
    if a.stalled {
        t.push_str("\n      ! no output lately (agentvc.agents-stall-after)");
    }
    if let Some(q) = &a.question {
        t.push_str(&format!("\n      ? {}", q.text));
    } else if let Some(s) = &a.last_step {
        t.push_str(&format!("\n      {s}"));
    }
    if let Some(e) = &a.error {
        t.push_str(&format!("\n      error: {e}"));
    }
    t.push('\n');
    t
}

fn edit_text(r: &Value) -> String {
    let edit = r["edit"].as_str().unwrap_or_default();
    let mut t = if r["outcome"]["outcome"] == "queued" {
        format!(
            "{edit}: waits for the workspace ({})",
            r["outcome"]["reason"].as_str().unwrap_or_default()
        )
    } else {
        format!("{edit}: done")
    };
    if let Some(n) = r["note"].as_str() {
        t.push_str(&format!("\nnote: {n}"));
    }
    t
}

fn exe() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

pub fn run(cwd: &Path, cmd: AgentCmd) -> anyhow::Result<(Value, String)> {
    Ok(match cmd {
        AgentCmd::Start {
            workspace,
            from,
            at,
            revise,
            new,
            model,
            effort,
            check,
            command,
            runner,
            permissions,
            auto_land,
            no_auto_land,
            prompt,
        } => {
            let a = agent::start(
                cwd,
                &StartRequest {
                    workspace,
                    from,
                    at,
                    prompt: prompt.join(" "),
                    mode: match (revise, new) {
                        (true, _) => Mode::Revise,
                        (_, true) => Mode::New,
                        _ => Mode::Auto,
                    },
                    model,
                    effort,
                    check,
                    command,
                    runner,
                    permissions,
                    auto_land: match (auto_land, no_auto_land) {
                        (true, _) => Some(true),
                        (_, true) => Some(false),
                        _ => None,
                    },
                    swarm: None,
                    exe: exe()?,
                },
            )?;
            let text = format!(
                "{} started on {} > {} (branch {}, worktree {})",
                a.id,
                a.workspace_name,
                a.start.branch,
                a.branch,
                a.worktree.display()
            );
            (json!({ "agent": a }), text)
        }
        AgentCmd::Ls { all } => {
            let l = agent::list(cwd, all)?;
            let mut text = format!(
                "{} need you · {} of {} working on {}\n",
                l.needs_you, l.working, l.limit, l.machine
            );
            for a in &l.agents {
                text.push_str(&line(a));
            }
            (json!(l), text)
        }
        AgentCmd::Show { agent: id } => {
            let d = agent::show(cwd, &id)?;
            let mut text = line(&d.agent);
            for m in &d.agent.messages {
                text.push_str(&format!("  {}: {}\n", m.from, m.text));
            }
            if let Some(r) = &d.agent.result {
                text.push_str(&format!(
                    "  changes: {} files, +{} -{}\n",
                    r.files, r.insertions, r.deletions
                ));
            }
            if let Some(why) = &d.agent.land_error {
                text.push_str(&format!("  did not land by itself: {why}\n"));
            }
            if let Some(t) = &d.agent.tests {
                text.push_str(&format!(
                    "  checks: {} ({})\n",
                    if t.passed { "passed" } else { "failed" },
                    t.command
                ));
            }
            (json!(d), text)
        }
        AgentCmd::Reply {
            agent: id,
            text,
            now,
        } => {
            let a = agent::reply_with(cwd, &id, &text.join(" "), &exe()?, now)?;
            let t = format!("{}: {}", a.id, state_word(a.state));
            (json!({ "agent": a }), t)
        }
        AgentCmd::Approve { agent: id } => {
            let a = agent::answer(cwd, &id, None, Some(true))?;
            (json!({ "agent": a }), format!("{id}: approved"))
        }
        AgentCmd::Deny { agent: id, reason } => {
            let a = agent::answer(cwd, &id, reason.as_deref(), Some(false))?;
            (json!({ "agent": a }), format!("{id}: denied"))
        }
        AgentCmd::Stop { agent: id } => {
            let a = agent::stop(cwd, &id)?;
            (json!({ "agent": a }), format!("{id}: stopping"))
        }
        AgentCmd::Inbox { peek } => {
            let text = if peek {
                agentvc_core::editor::peek(cwd)?
            } else {
                agentvc_core::editor::take(cwd, "mcp")?
            };
            let shown = text
                .clone()
                .unwrap_or_else(|| "nothing waiting for you".to_string());
            (json!({ "feedback": text }), shown)
        }
        AgentCmd::Editors => {
            let w = agentvc_core::stack::Window::open(cwd)?;
            let all = agentvc_core::editor::list(&w)?;
            let text = if all.is_empty() {
                "no agents open in an editor".to_string()
            } else {
                all.iter()
                    .map(|e| {
                        format!(
                            "{}  {}  {}  {}{}",
                            e.session,
                            e.client,
                            e.path.display(),
                            e.current_branch().unwrap_or_else(|| "-".into()),
                            match (e.state, e.reachable()) {
                                (agentvc_core::editor::SessionState::Working, _) => "  working",
                                (_, true) => "  idle, wakes on feedback",
                                (_, false) => "  idle",
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (json!({ "editors": all }), text)
        }
        AgentCmd::Models { refresh } => {
            use agentvc_core::model_catalog::Status;
            let all = agentvc_core::model_catalog::catalogs(refresh);
            let text = all
                .tools
                .iter()
                .map(|(runner, c)| {
                    let mut lines = vec![match c.status {
                        Status::Ok => format!("{runner}  ({})", c.source),
                        Status::NotInstalled => format!("{runner}  not installed"),
                        Status::Failed => format!(
                            "{runner}  did not answer: {}",
                            c.error.as_deref().unwrap_or("unknown error")
                        ),
                        Status::Asking => format!("{runner}  still being asked"),
                    }];
                    if c.signed_in == Some(false) {
                        lines.push("  not signed in (run `claude` and /login)".into());
                    }
                    if c.status == Status::Failed && !c.models.is_empty() {
                        lines.push("  last list it gave:".into());
                    }
                    if let Some(d) = &c.default_detail {
                        lines.push(format!("  default  {d}"));
                    }
                    for m in &c.models {
                        lines.push(format!(
                            "  {}{}  {}{}",
                            m.id,
                            if m.default { " (default)" } else { "" },
                            m.label,
                            m.detail
                                .as_deref()
                                .map(|d| format!(" · {d}"))
                                .unwrap_or_default()
                        ));
                    }
                    lines.join("\n")
                })
                .collect::<Vec<_>>()
                .join("\n");
            (serde_json::to_value(&all)?, text)
        }
        AgentCmd::FixChecks { branch, workspace } => {
            let ws = match workspace {
                Some(w) => w,
                None => cwd.to_string_lossy().into_owned(),
            };
            let a = agent::fix_checks_now(cwd, &ws, &branch, &agent::agentvc_program())?;
            let text = format!(
                "{}: fixing the checks of {branch}; watch with `agentvc agent show {}`",
                a.id, a.id
            );
            (json!({ "agent": a }), text)
        }
        AgentCmd::Land { agent: id } => {
            let (a, out) = agent::land(cwd, &id)?;
            let on = a
                .landed
                .as_ref()
                .map(|l| l.branch.clone())
                .unwrap_or_default();
            let text = match out.reason.as_deref() {
                Some(why) => format!("{id}: queued to land on {on} ({why})"),
                None => format!("{id}: landed on {on} in {}", a.workspace_name),
            };
            (json!({ "agent": a, "edit": out }), text)
        }
        AgentCmd::Discard { agent: id } => {
            let a = agent::discard(cwd, &id)?;
            (json!({ "agent": a }), format!("{id}: discarded"))
        }
        AgentCmd::Ask { question } => {
            let answer = agent::ask(&question.join(" "))?;
            (json!({ "answer": answer }), answer)
        }
        AgentCmd::Commit { branch, message } => {
            let r = agent::commit_review(&branch, &message)?;
            let text = format!(
                "committed review {} on {} ({})",
                r.stack.len().max(1),
                r.branch,
                &r.commit[..r.commit.len().min(10)]
            );
            (json!(r), text)
        }
        AgentCmd::Squash { branch, message } => {
            let r = agent::edit_stack(agent::StackEdit::Squash { branch, message })?;
            let text = edit_text(&r);
            (r, text)
        }
        AgentCmd::Fold { branch } => {
            let r = agent::edit_stack(agent::StackEdit::Fold { branch })?;
            let text = edit_text(&r);
            (r, text)
        }
        AgentCmd::Permissions => {
            let r = agent::permissions(cwd)?;
            let mut text = String::new();
            for w in &r.workspaces {
                text.push_str(&format!(
                    "{}  {}  {} ({}){}\n",
                    w.workspace_name,
                    w.runner,
                    w.permissions,
                    w.permissions_from,
                    if w.sandbox { ", sandboxed" } else { "" }
                ));
                if let Some(s) = &w.setup {
                    for src in s.sources.iter().filter(|s| s.found) {
                        text.push_str(&format!("  uses {}\n", src.path.display()));
                    }
                    text.push_str(&format!(
                        "  {} allow, {} ask, {} deny rules; MCP: {}\n",
                        s.allow.len(),
                        s.ask.len(),
                        s.deny.len(),
                        s.mcp_servers
                            .iter()
                            .map(|m| m.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            text.push_str("Always:\n");
            for g in &r.guard_rails {
                text.push_str(&format!("  {g}\n"));
            }
            (json!(r), text)
        }
        AgentCmd::Guard => {
            use std::io::Read;
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
            let wt = std::env::var_os(agentvc_core::agent_setup::ENV_WORKTREE)
                .map(PathBuf::from)
                .or_else(|| v.get("cwd").and_then(Value::as_str).map(PathBuf::from))
                .unwrap_or_else(|| cwd.to_path_buf());
            // The hook's stdout is Claude Code's input: print it here and
            // return nothing for the usual output.
            if let Some(why) = agentvc_core::agent_setup::guard(&v, &wt) {
                println!("{}", agentvc_core::agent_setup::guard_deny(&why));
            }
            std::process::exit(0);
        }
        AgentCmd::Permission { tool, input } => {
            let input: Value = serde_json::from_str(&input)
                .map_err(|e| anyhow::anyhow!("--input is not JSON: {e}"))?;
            let decision = agent::approve(&tool, &input)?;
            (json!({ "decision": decision }), decision.to_string())
        }
    })
}
