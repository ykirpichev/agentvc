//! `agentvc comment`: review comments on a branch, an agent or a try,
//! pinned to lines of a file (#166). See `agentvc_core::comments`.

use std::path::Path;

use agentvc_core::comments::{self, AddRequest, Deliver, Filter, LineRange, Side, Target, Thread};
use agentvc_core::stack::Window;
use clap::Subcommand;
use serde_json::{json, Value};

#[derive(Subcommand)]
pub enum CommentCmd {
    /// Comment on a branch (of this workspace, or --workspace), an agent
    /// (agN) or a try (aN), on lines with --path and --line.
    Add {
        /// Branch name, agN, aN, or a key like branch:WS/NAME.
        target: String,
        /// Workspace id or name of the branch. Defaults to this one.
        #[arg(long)]
        workspace: Option<String>,
        /// File the comment is on.
        #[arg(long, requires = "line")]
        path: Option<String>,
        /// Line N or range N-M (new side; --old for removed lines).
        #[arg(long, requires = "path")]
        line: Option<String>,
        /// The line numbers are of the base (removed or old lines).
        #[arg(long)]
        old: bool,
        /// Keep it as a draft of a review (`comment send` sends it).
        #[arg(long)]
        draft: bool,
        /// Who writes it. Defaults to human:<your user name>.
        #[arg(long)]
        author: Option<String>,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// List threads, oldest first: where each is now, and whether its lines
    /// are gone (outdated).
    Ls {
        /// Only this branch, agent or try.
        target: Option<String>,
        /// What the agent (or person) working here works on: this agent and
        /// the checked-out branch. Hands over reviews sent its way.
        #[arg(long, conflicts_with = "target")]
        here: bool,
        #[arg(long)]
        workspace: Option<String>,
        /// Only open and addressed threads (no drafts).
        #[arg(long)]
        open: bool,
        /// Drafts are listed (marked `draft`) by default; kept for scripts.
        #[arg(long, hide = true, conflicts_with = "no_drafts")]
        drafts: bool,
        /// Leave out your unsent drafts.
        #[arg(long)]
        no_drafts: bool,
    },
    /// One thread with all its comments.
    Show { id: String },
    /// Reply in a thread.
    Reply {
        id: String,
        #[arg(long)]
        author: Option<String>,
        /// Write as the agent working here (`agent:agN`, from
        /// $AGENTVC_AGENT or this worktree).
        #[arg(long, conflicts_with = "author")]
        as_agent: bool,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Close a thread (an agent's --author marks it addressed instead).
    Resolve {
        id: String,
        #[arg(long)]
        author: Option<String>,
        /// Write as the agent working here (`agent:agN`, from
        /// $AGENTVC_AGENT or this worktree).
        #[arg(long, conflicts_with = "author")]
        as_agent: bool,
    },
    /// Open a thread again.
    Reopen {
        id: String,
        #[arg(long)]
        author: Option<String>,
        /// Write as the agent working here (`agent:agN`, from
        /// $AGENTVC_AGENT or this worktree).
        #[arg(long, conflicts_with = "author")]
        as_agent: bool,
    },
    /// Delete one of your drafts, or with --all every draft on a target.
    Discard {
        /// Thread id (cN), or a target with --all.
        id: String,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Send your drafts on a target as one review; --agent hands them to the
    /// agent working on it.
    Send {
        target: String,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: bool,
        /// Also post them as a review of the branch's GitHub PR.
        #[arg(long)]
        github: bool,
        #[arg(long)]
        author: Option<String>,
    },
    /// Post your comments on a branch that are not on its GitHub PR yet
    /// (sent before it had one, or without --github) as one review there.
    Publish {
        target: String,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Sync a branch's threads with its GitHub PR: bring in review threads,
    /// replies and resolutions from GitHub, push replies and states from
    /// here. Without a target, the checked-out branch.
    Sync {
        target: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Have a second agent review a branch's change (or an agent's work) and
    /// write what it finds as comments. It only reads. Waits until it is
    /// done, a minute or more.
    Review {
        /// Branch name or agN. Defaults to the checked-out branch.
        target: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        /// The program that reviews: claude, codex, cursor or command.
        /// Defaults to the workspace's `reviewer` setting, else its runner.
        #[arg(long)]
        runner: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Send what it finds to the agent working on it.
        #[arg(long)]
        fix: bool,
    },
    /// Send the reviewer's open comments to the agent working on a branch.
    Fix {
        target: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Inside an agent: the Claude Code `PostToolUse` hook that hands it the
    /// review comments sent while it works. Reads the hook input on stdin.
    #[command(hide = true)]
    Inbox,
}

/// The person here, as the review UI records them: `agentvc config
/// user.name`, else git's `user.name`, else the OS user.
pub fn me(cwd: &Path) -> String {
    if let Ok(s) = agentvc_core::Space::discover(cwd) {
        let h = s.human();
        if h != "human" {
            return h;
        }
    }
    let git = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["config", "user.name"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(agentvc_core::workspace::user);
    agentvc_core::config::human_actor(Some(&git))
}

/// A target from the command line: agN, aN, a key, or a branch name of
/// this workspace (or `workspace`).
pub fn parse_target(cwd: &Path, s: &str, workspace: Option<&str>) -> anyhow::Result<Target> {
    if s.contains(':') {
        return Ok(Target::parse_key(s)?);
    }
    if let Some(n) = s.strip_prefix("ag") {
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return Ok(Target::agent(s));
        }
    }
    if let Some(n) = s.strip_prefix('a') {
        if let Ok(n) = n.parse::<i64>() {
            return Ok(Target::attempt(n));
        }
    }
    let w = Window::open(cwd)?;
    let ws = match workspace {
        Some(id) => agentvc_core::workspace::find_local(&w, id)?,
        None => agentvc_core::workspace::find_local(&w, &w.path().to_string_lossy())?,
    };
    Ok(Target::branch(&ws.record.id, s))
}

fn parse_lines(s: &str) -> anyhow::Result<(usize, usize)> {
    let bad = || agentvc_core::Error::Stack {
        code: "bad_line",
        message: format!("{s:?} is not a line or range (N or N-M)"),
        details: None,
    };
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let a: usize = a.trim().parse().map_err(|_| bad())?;
    let b: usize = b.trim().parse().map_err(|_| bad())?;
    Ok((a, b))
}

fn where_(t: &Thread) -> String {
    match &t.anchor {
        None => "(whole change)".into(),
        Some(a) => {
            let side = if a.side == Side::Old { " (old)" } else { "" };
            match t.current {
                Some(p) if p.start == p.end => format!("{}:{}{side}", a.path, p.start),
                Some(p) => format!("{}:{}-{}{side}", a.path, p.start, p.end),
                None => format!("{}:{} (outdated){side}", a.path, a.start),
            }
        }
    }
}

fn line(t: &Thread) -> String {
    let first = t
        .comments
        .first()
        .map(|c| c.body.lines().next().unwrap_or("").to_string())
        .unwrap_or_default();
    let replies = t.comments.len().saturating_sub(1);
    format!(
        "{:<5} {:<9} {:<28} {}  {}{}",
        t.id,
        // A draft is not sent yet: say so plainly rather than "pending".
        if t.state == comments::State::Pending {
            "draft"
        } else {
            t.state.as_str()
        },
        where_(t),
        t.author(),
        first,
        if replies > 0 {
            format!("  (+{replies})")
        } else {
            String::new()
        }
    )
}

fn full(t: &Thread) -> String {
    let mut out = format!(
        "{}  {}  {}  {}\n",
        t.id,
        t.state.as_str(),
        t.target.key(),
        where_(t)
    );
    if let Some(a) = &t.anchor {
        for l in &a.lines {
            out.push_str(&format!("    > {l}\n"));
        }
    }
    for c in &t.comments {
        out.push_str(&format!("  {}: {}\n", c.author, c.body));
    }
    out.trim_end().to_string()
}

/// `target`, or the checked-out branch.
fn target_or_here(
    cwd: &Path,
    target: Option<String>,
    workspace: Option<&str>,
) -> anyhow::Result<Target> {
    let name = match target {
        Some(t) => t,
        None => Window::open(cwd)?.require_current()?,
    };
    parse_target(cwd, &name, workspace)
}

/// Where a sent review went, in words.
fn sent(s: &comments::Submitted) -> String {
    let n = s.threads.len();
    let what = format!("{n} comment{}", if n == 1 { "" } else { "s" });
    let agent = s.agent.as_ref().map_or("the agent", |a| a.id.as_str());
    match s.delivery {
        comments::Delivery::Prompt => format!("sent {what} to {agent}; it started on them"),
        comments::Delivery::Queued => format!("sent {what}; {agent} gets them at its next step"),
        comments::Delivery::Editor => format!("sent {what} to the agent open in your editor"),
        comments::Delivery::Waiting => {
            format!("sent {what}; no agent works on this yet, one starts with them soon")
        }
        comments::Delivery::None => format!("posted {what}"),
    }
}

pub fn run(cwd: &Path, cmd: CommentCmd) -> anyhow::Result<(Value, String)> {
    let author = |a: Option<String>| {
        a.filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| me(cwd))
    };
    Ok(match cmd {
        CommentCmd::Add {
            target,
            workspace,
            path,
            line: lines,
            old,
            draft,
            author: who,
            text,
        } => {
            let target = parse_target(cwd, &target, workspace.as_deref())?;
            let lines = match (path, lines) {
                (Some(path), Some(l)) => {
                    let (start, end) = parse_lines(&l)?;
                    Some(LineRange {
                        path,
                        side: if old { Side::Old } else { Side::New },
                        start,
                        end: Some(end),
                    })
                }
                _ => None,
            };
            let t = comments::add(
                cwd,
                &AddRequest {
                    target,
                    lines,
                    body: text.join(" "),
                    author: author(who),
                    pending: draft,
                },
            )?;
            let text = format!("{} {}", t.id, where_(&t));
            (json!({ "thread": t }), text)
        }
        CommentCmd::Ls {
            target,
            here,
            workspace,
            open,
            drafts: _,
            no_drafts,
        } => {
            let target = target
                .map(|t| parse_target(cwd, &t, workspace.as_deref()))
                .transpose()?;
            let threads = if here {
                comments::here(cwd, open)?
            } else {
                comments::list(
                    cwd,
                    &Filter {
                        target,
                        active: open,
                        pending: !no_drafts,
                    },
                )?
            };
            let text = if threads.is_empty() {
                "no comments".to_string()
            } else {
                threads.iter().map(line).collect::<Vec<_>>().join("\n")
            };
            (json!({ "threads": threads }), text)
        }
        CommentCmd::Review {
            target,
            workspace,
            runner,
            model,
            fix,
        } => {
            use agentvc_core::agent::{self, AgentSettings};
            use agentvc_core::reviewer::{self, Reviewer};
            let target = target_or_here(cwd, target, workspace.as_deref())?;
            let by = if runner.is_some() || model.is_some() {
                let given = AgentSettings {
                    reviewer: runner,
                    review_model: model,
                    ..Default::default()
                };
                given.validate()?;
                let set = agent::settings(cwd, target.workspace.as_deref())?;
                Some(Reviewer::of(&given.over(&set.settings.over(&set.defaults))))
            } else {
                None
            };
            let started = reviewer::start(cwd, &target, by)?;
            let r = started.run(None)?;
            let mut text = format!("{} reviewed {}", r.review.by, target.name);
            if let Some(s) = &r.review.summary {
                text += &format!("\n{s}");
            }
            if r.threads.is_empty() {
                text += "\nnothing to change";
            }
            for t in &r.threads {
                text += &format!("\n\n{}", full(t));
            }
            let mut out = json!({ "review": r.review, "threads": r.threads });
            if fix && r.threads.iter().any(|t| t.state == comments::State::Open) {
                let exe = std::env::current_exe()?;
                let s = comments::hand_over(cwd, &target, &me(cwd), Some(&exe))?;
                text += &format!("\n\n{}", sent(&s));
                out["sent"] = json!(s);
            }
            (out, text)
        }
        CommentCmd::Fix { target, workspace } => {
            let target = target_or_here(cwd, target, workspace.as_deref())?;
            let exe = std::env::current_exe()?;
            let s = comments::hand_over(cwd, &target, &me(cwd), Some(&exe))?;
            let text = sent(&s);
            (json!(s), text)
        }
        CommentCmd::Show { id } => {
            let t = comments::get(cwd, &id)?;
            let text = full(&t);
            (json!({ "thread": t }), text)
        }
        CommentCmd::Reply {
            id,
            author: who,
            as_agent,
            text,
        } => {
            let who = if as_agent {
                Some(comments::agent_here(cwd))
            } else {
                who
            };
            let t = comments::reply(cwd, &id, &text.join(" "), &author(who))?;
            let text = format!(
                "{}: {} comments, {}",
                t.id,
                t.comments.len(),
                t.state.as_str()
            );
            (json!({ "thread": t }), text)
        }
        CommentCmd::Resolve {
            id,
            author: who,
            as_agent,
        } => {
            let who = if as_agent {
                Some(comments::agent_here(cwd))
            } else {
                who
            };
            let t = comments::resolve(cwd, &id, &author(who))?;
            let text = format!("{} {}", t.id, t.state.as_str());
            (json!({ "thread": t }), text)
        }
        CommentCmd::Reopen {
            id,
            author: who,
            as_agent,
        } => {
            let who = if as_agent {
                Some(comments::agent_here(cwd))
            } else {
                who
            };
            let t = comments::reopen(cwd, &id, &author(who))?;
            let text = format!("{} {}", t.id, t.state.as_str());
            (json!({ "thread": t }), text)
        }
        CommentCmd::Discard {
            id,
            all,
            workspace,
            author: who,
        } => {
            if all {
                let target = parse_target(cwd, &id, workspace.as_deref())?;
                let gone = comments::discard_all(cwd, &target, &author(who))?;
                let text = format!("discarded {} drafts", gone.len());
                (json!({ "discarded": gone }), text)
            } else {
                let t = comments::discard(cwd, &id, &author(who))?;
                let text = format!("discarded {}", t.id);
                (json!({ "discarded": [t.id] }), text)
            }
        }
        CommentCmd::Send {
            target,
            workspace,
            agent,
            github,
            author: who,
        } => {
            let target = parse_target(cwd, &target, workspace.as_deref())?;
            let exe = std::env::current_exe()?;
            let s = comments::submit(
                cwd,
                &target,
                Deliver { agent, github },
                &author(who),
                Some(&exe),
            )?;
            let n = s.threads.len();
            let text = match (s.delivery, &s.agent) {
                (comments::Delivery::Prompt, Some(a)) => {
                    format!(
                        "{}: {n} comments sent to {} (next turn started)",
                        s.review.id, a.id
                    )
                }
                (comments::Delivery::Queued, Some(a)) => format!(
                    "{}: {n} comments queued for {} (it gets them at its next step)",
                    s.review.id, a.id
                ),
                (comments::Delivery::Editor, _) => format!(
                    "{}: {n} comments sent to {} open in the editor on {} (it gets them now if idle, else at its next step)",
                    s.review.id,
                    s.editor.as_ref().map(|e| e.label()).unwrap_or_else(|| "the agent".into()),
                    target.name
                ),
                (comments::Delivery::Waiting, _) => format!(
                    "{}: {n} comments sent; no agent works on {} yet: the next one gets them, or the daemon starts one in a few minutes (`git config agentvc.agent-review-comments manual` turns that off)",
                    s.review.id,
                    target.key()
                ),
                _ => format!("{}: {n} comments sent", s.review.id),
            };
            let text = match s.threads.iter().find_map(|t| t.github.as_ref()) {
                Some(l) if s.review.github_review.is_some() => {
                    format!("{text}; posted as a review of PR #{}", l.pr)
                }
                _ => text,
            };
            (serde_json::to_value(&s)?, text)
        }
        CommentCmd::Publish {
            target,
            workspace,
            author: who,
        } => {
            let target = parse_target(cwd, &target, workspace.as_deref())?;
            let s = comments::publish(cwd, &target, &author(who))?;
            let pr = s
                .threads
                .iter()
                .find_map(|t| t.github.as_ref())
                .map(|l| l.pr);
            let text = format!(
                "{}: {} comments posted as a review of PR #{}",
                s.review.id,
                s.threads.len(),
                pr.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
            );
            (serde_json::to_value(&s)?, text)
        }
        CommentCmd::Sync { target, workspace } => {
            let target = match target {
                Some(t) => parse_target(cwd, &t, workspace.as_deref())?,
                None => {
                    let w = Window::open(cwd)?;
                    let b = w
                        .current_branch()
                        .ok_or_else(|| agentvc_core::Error::Stack {
                            code: "no_branch",
                            message: "not on a branch; name one".into(),
                            details: None,
                        })?;
                    parse_target(cwd, &b, workspace.as_deref())?
                }
            };
            let s = comments::github::sync(cwd, &target)?;
            let mut text = format!(
                "{}#{}: {} new, {} updated, {} pushed",
                s.repo,
                s.pr,
                s.imported.len(),
                s.updated.len(),
                s.pushed.len()
            );
            for e in &s.errors {
                text.push_str(&format!("\nnot pushed: {e}"));
            }
            (serde_json::to_value(&s)?, text)
        }
        CommentCmd::Inbox => {
            use std::io::Read;
            let mut raw = String::new();
            let _ = std::io::stdin().read_to_string(&mut raw);
            let input: Value = serde_json::from_str(&raw).unwrap_or(json!({}));
            let dir = input
                .get("cwd")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| cwd.to_path_buf());
            // Never fail the agent's tool call.
            let note = comments::inbox(&dir, "hook").ok().flatten();
            let text = match &note {
                Some(n) => hook_context(n),
                None => String::new(),
            };
            (json!({ "notice": note }), text)
        }
    })
}

/// What a `PostToolUse` hook prints to hand `note` to the agent.
pub fn hook_context(note: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": note,
        }
    })
    .to_string()
}
