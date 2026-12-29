//! `agentvc workspace`: every worktree of the repo with its stack, and
//! edits to any of them. See `agentvc_core::workspace`.

use std::path::Path;

use agentvc_core::checkouts;
use agentvc_core::stack::Window;
use agentvc_core::workspace::{self, Activity, Kind, RequestStatus, WorkspaceInfo};
use agentvc_core::Space;
use clap::{Subcommand, ValueEnum};
use serde_json::{json, Value};

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once per run
pub enum WorkspaceCmd {
    /// List every workspace of this repo (each worktree) with its stack,
    /// activity and pending edits.
    Ls {
        /// Also fetch and list workspaces published from other machines
        /// (read-only).
        #[arg(long)]
        remote: bool,
    },
    /// Name this workspace (names are unique in the repo and work wherever
    /// a workspace id does).
    Name { name: String },
    /// Show or set how agents started in a workspace run: runner, model,
    /// check command, permissions and how many may work at once. With no
    /// setting flags it shows them. Agents started there inherit these.
    Agents {
        /// Workspace id, name or directory. Defaults to this one.
        #[arg(long)]
        workspace: Option<String>,
        /// claude (Claude Code), codex, cursor or command.
        #[arg(long)]
        runner: Option<String>,
        /// Shell command for the `command` runner (prompt in $AGENTVC_AGENT_PROMPT).
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Effort: low, medium, high, xhigh, max (Claude Code) or minimal to
        /// xhigh (Codex). Unset: the tool's own setting.
        #[arg(long)]
        effort: Option<String>,
        /// Check command run when an agent stops.
        #[arg(long)]
        check: Option<String>,
        /// Claude Code: auto (default: Claude Code's auto mode, risky steps
        /// come to you), edits (edit files, ask before commands), ask (ask
        /// before edits too) or bypass (never ask, no checks).
        #[arg(long)]
        permissions: Option<String>,
        /// Claude Code: run agents' commands in its sandbox (writes only
        /// inside the agent's worktree): true or false.
        #[arg(long)]
        sandbox: Option<bool>,
        /// Agents working at once in this workspace.
        #[arg(long)]
        max: Option<usize>,
        /// Land an agent's work by itself when it finishes with its checks
        /// passing (default true), or wait for Land: true or false.
        #[arg(long)]
        auto_land: Option<bool>,
        /// What `stack restack|sync --resolve` (and the review UI) do with a
        /// branch that conflicts: agent (default: an agent resolves it in
        /// its own worktree for you to review) or manual (stop here).
        #[arg(long)]
        conflicts: Option<String>,
        /// Who writes PR descriptions on `stack submit`: agent (default: the
        /// runner reads the diff, commits and conversation and writes it),
        /// plain (agentvc's own summary) or off.
        #[arg(long)]
        pr_descriptions: Option<String>,
        /// What a submitted branch whose PR checks fail does: agent
        /// (default: an agent fixes it, and the fix lands and is pushed by
        /// itself) or manual (it waits for you). Needs `agentvcd` running.
        #[arg(long)]
        fix_checks: Option<String>,
        /// How an agent's worktree gets this workspace's build and
        /// dependency folders, so its first build is warm: auto (default:
        /// copy-on-write clones where the filesystem can, e.g. APFS, btrfs,
        /// XFS; else none), copy (else copy them), hardlink (else hard-link
        /// the files) or off.
        #[arg(long)]
        seed: Option<String>,
        /// A folder to seed into agents' worktrees, relative to the
        /// workspace (`*` matches one folder level). Repeatable; replaces
        /// the defaults (git config agentvc.seed, else target, node_modules,
        /// .venv, build, dist, ...). `--seed-path ""` clears it.
        #[arg(long = "seed-path", value_name = "PATH")]
        seed_paths: Vec<String>,
        /// One build at a time in this space on this machine: agents' check
        /// commands and build tools wait for each other: true or false
        /// (default false). See `agentvc build-lock --help`.
        #[arg(long)]
        build_lock: Option<bool>,
        /// A build tool that takes the build lock in agents' worktrees.
        /// Repeatable; replaces the defaults (cargo, make, bazel, bazelisk,
        /// buck2, gradle, mvn, ninja, xcodebuild). `--build-command ""` clears it.
        #[arg(long = "build-command", value_name = "PROGRAM")]
        build_commands: Vec<String>,
        /// A file git ignores that agents' worktrees (and new workspaces)
        /// get a copy of, relative to the workspace; `*` works within one
        /// folder or file name. Repeatable; replaces the defaults (git
        /// config agentvc.env-file, else .env, .env.*, .envrc, .dev.vars and
        /// local.properties, up to two folders down). `--env-file none`
        /// copies nothing, `--env-file ""` clears it.
        #[arg(long = "env-file", value_name = "FILE")]
        env_files: Vec<String>,
        /// Shell command run once in each fresh agent worktree before the
        /// agent starts, e.g. "npm ci". It finds the agent's first own port
        /// in $AGENTVC_PORT and this checkout in $AGENTVC_WORKSPACE_DIR.
        #[arg(long)]
        setup: Option<String>,
        /// Who looks at an agent's finished work first: off (you; default)
        /// or agent (a second agent reviews it, and what it finds goes back
        /// to the first before the work lands). Costs a review per turn.
        #[arg(long)]
        review: Option<String>,
        /// The program that reviews: claude, codex, cursor or command.
        /// Defaults to the runner.
        #[arg(long)]
        reviewer: Option<String>,
        /// The reviewer's model.
        #[arg(long)]
        review_model: Option<String>,
        /// Clear every setting first (then apply any given here).
        #[arg(long)]
        clear: bool,
    },
    /// Say whether an agent is working here. Edits from other workspaces
    /// wait while one is; going idle applies them. The agent hooks do this
    /// for Claude Code and Cursor.
    State {
        state: StateArg,
        /// Who is working, e.g. agent:claude.
        #[arg(long)]
        by: Option<String>,
    },
    /// Edits asked of this repo's workspaces, queued and recent.
    Requests {
        /// Only this workspace's (id, name or directory).
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Cancel a queued edit.
    Cancel { request: String },
    /// Apply the edits queued for this workspace now.
    Drain,
    /// Remove leftover worktrees that coding tools made for their own agents
    /// (`.claude/worktrees/...`, Cursor, Codex) in this space on this
    /// machine. Only ones that lose nothing go: no uncommitted changes, no
    /// unmerged branches, no agent at work, no commits only they have; their
    /// branches stay. Without --yes it only lists what it would remove.
    Prune {
        /// Remove them (otherwise just list them).
        #[arg(long)]
        yes: bool,
        /// Every linked worktree, not just tools' ones (never clone folders).
        #[arg(long)]
        all: bool,
    },
    /// Push this workspace's record and stack as refs/agentvc/workspaces/<id>
    /// so other machines list it (`ls --remote`).
    Publish,
    /// Make a new workspace: a worktree of this checkout (shares its git
    /// objects), or with --clone a separate clone (own git dir and config;
    /// cloned from this checkout on disk, then pointed at the real remote).
    /// Build and dependency folders (target, node_modules, ...) are seeded
    /// from this workspace with copy-on-write clones where the filesystem
    /// can. Says which space it joined.
    New {
        /// Folder for it; must not exist or be empty.
        folder: std::path::PathBuf,
        /// Its name (unique in the space). Defaults to the folder's name.
        #[arg(long)]
        name: Option<String>,
        /// A separate clone instead of a worktree.
        #[arg(long)]
        clone: bool,
        /// With --clone: join this space instead of this checkout's (`none`
        /// joins none).
        #[arg(long)]
        space: Option<String>,
        /// auto: copy-on-write clones of build/dependency folders when the
        /// filesystem can, else none; copy: copy them anyway; hardlink:
        /// hard-link their files instead (free, but in-place rewrites reach
        /// this workspace's copy); off: none.
        #[arg(long, value_enum, default_value = "auto")]
        seed: SeedArg,
        /// Seed these folders (relative; `*` matches one level) instead of
        /// git config `agentvc.seed` or the usual ones. Repeatable.
        #[arg(long = "seed-path", value_name = "PATH")]
        seed_paths: Vec<String>,
    },
    /// Same as `agentvc space join`: show or set the space this checkout
    /// belongs to.
    #[command(hide = true)]
    Space {
        /// The space's name; `none` joins no space.
        name: Option<String>,
        /// Go back to the default (the remote's URL).
        #[arg(long, conflicts_with = "name")]
        reset: bool,
    },
}

/// `agentvc space`: the project that humans and agents work on together,
/// and its workspaces.
#[derive(Subcommand)]
pub enum SpaceCmd {
    /// This checkout's space and every workspace in it, by machine and
    /// folder (the default).
    Show,
    /// Every space with a checkout on this machine.
    Ls,
    /// Show or set the space's name (what people call it; its id stays).
    Name {
        name: Option<String>,
        /// Back to the default name (the last part of its key).
        #[arg(long, conflicts_with = "name")]
        reset: bool,
    },
    /// Show or set which space this checkout belongs to. Checkouts (clones)
    /// of one space list and edit each other's workspaces. By default it is
    /// the remote's URL, so clones of one repo join it on their own.
    Join {
        /// The space's key; `none` joins no space.
        key: Option<String>,
        /// Go back to the default (the remote's URL).
        #[arg(long, conflicts_with = "key")]
        reset: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SeedArg {
    Auto,
    Copy,
    Hardlink,
    Off,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum StateArg {
    Idle,
    AgentRunning,
}

fn short(s: &str) -> &str {
    &s[..10.min(s.len())]
}

/// `~/src/mono-2 on mac`: where a workspace lives.
fn where_text(w: &WorkspaceInfo) -> String {
    format!("{} on {}", w.folder, w.machine)
}

fn space_line(s: &checkouts::SpaceRef) -> String {
    format!("space {} ({}, {})", s.name, s.id, s.key)
}

fn ws_text(w: &WorkspaceInfo) -> String {
    let mut t = format!(
        "{}{} {} ({}){}  {}\n",
        if w.here { "* " } else { "  " },
        w.name,
        w.id,
        match (&w.tool, w.kind) {
            (Some(t), _) => format!("{t} worktree"),
            (None, Kind::Main) => "main worktree".into(),
            (None, Kind::Worktree) => "worktree".into(),
            (None, Kind::Remote) => "published".into(),
        },
        match w.state {
            Activity::AgentRunning => format!(
                ", agent running{}",
                w.busy
                    .as_ref()
                    .and_then(|b| b.by.as_ref())
                    .map(|b| format!(" ({b})"))
                    .unwrap_or_default()
            ),
            Activity::Idle => String::new(),
        },
        where_text(w),
    );
    if w.branches.is_empty() {
        t += "    (no stack)\n";
    }
    for b in &w.branches {
        let mut flags = Vec::new();
        if b.commits != 1 {
            flags.push(format!("{} commits", b.commits));
        }
        if b.needs_restack {
            flags.push("needs restack".into());
        }
        if b.behind > 0 {
            flags.push(format!("{} behind {}", b.behind, w.base_ref));
        }
        if b.conflicts > 0 {
            flags.push(format!("{} conflicted files", b.conflicts));
        }
        if let Some(pr) = &b.pr {
            flags.push(match &pr.state {
                Some(s) => format!("#{} {s}", pr.number),
                None => format!("#{}", pr.number),
            });
        }
        if let (Some(a), Some(s)) = (b.attempt, &b.status) {
            flags.push(format!("a{a} {s}"));
        }
        t += &format!(
            "    {}{} {}{}{}\n",
            "  ".repeat(b.depth),
            if b.current { "◉" } else { "○" },
            b.name,
            b.tip
                .as_deref()
                .map(|t| format!(" {}", short(t)))
                .unwrap_or_default(),
            if flags.is_empty() {
                String::new()
            } else {
                format!("  ({})", flags.join(", "))
            }
        );
    }
    let queued: Vec<_> = w
        .requests
        .iter()
        .filter(|r| r.status == RequestStatus::Queued)
        .collect();
    for r in queued {
        t += &format!(
            "    queued {} {}{}\n",
            r.id,
            serde_json::to_value(&r.op)
                .ok()
                .and_then(|v| v["op"].as_str().map(str::to_string))
                .unwrap_or_default(),
            r.op.branch().map(|b| format!(" {b}")).unwrap_or_default()
        );
    }
    t
}

/// `agentvc space join`: the checkout's space and the checkouts in it.
fn join_cmd(cwd: &Path, name: Option<String>, reset: bool) -> anyhow::Result<(Value, String)> {
    let w = Window::open(cwd)?;
    if reset {
        checkouts::set_space(&w, None)?;
    } else if let Some(n) = &name {
        checkouts::set_space(&w, Some(n))?;
    }
    let (space, source) = checkouts::space_of(&w);
    let (_, siblings) = checkouts::space_and_siblings(&w);
    let me = checkouts::main_path(&w);
    let text = match &space {
        Some(s) => {
            let mut t = format!(
                "space key {s} ({})\n  * {}\n",
                match source {
                    checkouts::Source::Config => "set here",
                    _ => "from the remote's URL",
                },
                me.display()
            );
            for p in &siblings {
                t += &format!("    {}\n", p.display());
            }
            t
        }
        None => "this checkout joins no space; `agentvc space join KEY` joins one\n".into(),
    };
    Ok((
        json!({
            "space": space,
            "space_info": checkouts::describe(&w),
            "source": source,
            "checkout": me,
            "checkouts": siblings,
        }),
        text,
    ))
}

pub fn run(cwd: &Path, cmd: WorkspaceCmd) -> anyhow::Result<(Value, String)> {
    Ok(match cmd {
        WorkspaceCmd::Ls { remote } => {
            let space = Space::discover(cwd).ok();
            let l = workspace::list(cwd, space.as_ref(), remote)?;
            let mut text = match &l.space_info {
                Some(s) => format!("{}\n", space_line(s)),
                None => String::new(),
            };
            let mut last: Option<&Path> = None;
            let several = l.workspaces.iter().any(|w| w.other_checkout);
            for w in &l.workspaces {
                if several && w.kind != Kind::Remote && last != Some(w.checkout.as_path()) {
                    text += &format!("checkout {}\n", w.checkout.display());
                    last = Some(w.checkout.as_path());
                }
                text += &ws_text(w);
            }
            (json!(l), text)
        }
        WorkspaceCmd::Space { name, reset } => join_cmd(cwd, name, reset)?,
        WorkspaceCmd::New {
            folder,
            name,
            clone,
            space,
            seed,
            seed_paths,
        } => {
            let o = workspace::NewOptions {
                name,
                clone,
                space,
                seed: match seed {
                    SeedArg::Auto => workspace::SeedMode::Auto,
                    SeedArg::Copy => workspace::SeedMode::Copy,
                    SeedArg::Hardlink => workspace::SeedMode::Hardlink,
                    SeedArg::Off => workspace::SeedMode::Off,
                },
                seed_paths,
            };
            let c = workspace::create(cwd, &folder, &o)?;
            let mut text = format!(
                "workspace {} ({}) at {} on {}\n{}\n",
                c.workspace.name,
                c.workspace.id,
                c.folder,
                c.workspace.machine,
                match &c.space {
                    Some(s) => format!("joined {}", space_line(s)),
                    None => "joined no space; `agentvc space join KEY` joins one".into(),
                }
            );
            if !c.env_files.copied.is_empty() {
                text += &format!("  copied {}\n", c.env_files.copied.join(", "));
            }
            for (file, why) in &c.env_files.failed {
                text += &format!("  {file}: not copied ({why})\n");
            }
            for s in &c.seeded {
                text += &match s.how.as_str() {
                    "skipped" => format!(
                        "  {}: not seeded ({})\n",
                        s.path,
                        s.reason.as_deref().unwrap_or("")
                    ),
                    how => format!(
                        "  {}: seeded from {} ({how}, {} files, {} ms)\n",
                        s.path, c.seeded_from, s.files, s.millis
                    ),
                };
            }
            (json!(c), text)
        }
        WorkspaceCmd::Name { name } => {
            let r = workspace::set_name(cwd, &name)?;
            let text = format!("this workspace is {} ({})", r.name, r.id);
            (json!({ "workspace": r }), text)
        }
        WorkspaceCmd::Agents {
            workspace,
            runner,
            command,
            model,
            effort,
            check,
            permissions,
            sandbox,
            max,
            auto_land,
            conflicts,
            pr_descriptions,
            fix_checks,
            seed,
            seed_paths,
            build_lock,
            build_commands,
            env_files,
            setup,
            review,
            reviewer,
            review_model,
            clear,
        } => {
            use agentvc_core::agent::{self, AgentSettings};
            let list = |v: Vec<String>| (!v.is_empty()).then_some(v);
            let given = AgentSettings {
                runner,
                command,
                model,
                effort,
                check,
                permissions,
                sandbox,
                max,
                auto_land,
                conflicts,
                pr_descriptions,
                fix_checks,
                seed,
                seed_paths: list(seed_paths),
                build_lock,
                build_commands: list(build_commands),
                env_files: list(env_files),
                setup,
                review,
                reviewer,
                review_model,
            };
            let r = if clear || !given.is_empty() {
                let base = if clear {
                    AgentSettings::default()
                } else {
                    agent::settings(cwd, workspace.as_deref())?.settings
                };
                agent::set_settings(cwd, workspace.as_deref(), given.over(&base))?
            } else {
                agent::settings(cwd, workspace.as_deref())?
            };
            let eff = r.settings.over(&r.defaults);
            let or = |v: &Option<String>, d: &str| v.clone().unwrap_or_else(|| d.to_string());
            let mut text = format!(
                "agents in {}:\n  runner       {}\n",
                r.workspace_name,
                or(&eff.runner, "claude")
            );
            if let Some(c) = &eff.command {
                text.push_str(&format!("  command      {c}\n"));
            }
            text.push_str(&format!(
                "  model        {}\n  check        {}\n  permissions  {}\n  sandbox      {}\n  auto-land    {}\n  at once      {} (machine cap {})",
                eff.model.clone().unwrap_or_else(|| {
                    let runner = eff.runner.as_deref().unwrap_or("claude");
                    match r.tool_models.get(runner) {
                        Some(t) => format!("default ({}, from {})", t.model, t.source),
                        None => "default".into(),
                    }
                }),
                or(&eff.check, "none"),
                or(&eff.permissions, agent::DEFAULT_PERMISSIONS),
                if eff.sandbox.unwrap_or(false) { "on" } else { "off" },
                if eff.auto_land.unwrap_or(agent::DEFAULT_AUTO_LAND) { "on" } else { "off" },
                eff.max.map(|m| m.to_string()).unwrap_or_else(|| "no limit".into()),
                r.machine_limit
            ));
            text.push_str(&format!(
                "\n  effort       {}",
                eff.effort.clone().unwrap_or_else(|| {
                    let runner = eff.runner.as_deref().unwrap_or("claude");
                    match r.tool_efforts.get(runner) {
                        Some(t) => format!("default ({}, from {})", t.effort, t.source),
                        None => "default".into(),
                    }
                })
            ));
            text.push_str(&format!(
                "\n  conflicts    {}",
                or(&eff.conflicts, agent::CONFLICTS[0])
            ));
            text.push_str(&format!(
                "\n  pr text      {}",
                or(&eff.pr_descriptions, agent::PR_DESCRIPTIONS[0])
            ));
            text.push_str(&format!(
                "\n  fix checks   {}",
                or(&eff.fix_checks, agent::FIX_CHECKS[0])
            ));
            text.push_str(&format!(
                "\n  seed         {}{}",
                or(&eff.seed, "auto"),
                match &eff.seed_paths {
                    Some(p) => format!(" ({})", p.join(", ")),
                    None => " (git config agentvc.seed, else the usual build folders)".into(),
                }
            ));
            text.push_str(&format!(
                "\n  env files    {}\n  setup        {}",
                match &eff.env_files {
                    Some(p) => p.join(", "),
                    None => ".env and friends, when git ignores them".into(),
                },
                or(&eff.setup, "none")
            ));
            text.push_str(&format!(
                "\n  review       {}",
                if eff.review.as_deref() == Some("agent") {
                    let r = agentvc_core::reviewer::Reviewer::of(&eff);
                    match r.model {
                        Some(m) => format!("by {} ({m})", r.runner),
                        None => format!("by {}", r.runner),
                    }
                } else {
                    "off".into()
                }
            ));
            text.push_str(&format!(
                "\n  build lock   {}",
                if eff.build_lock.unwrap_or(false) {
                    format!(
                        "on ({})",
                        eff.build_commands
                            .clone()
                            .unwrap_or_else(agent::default_build_commands)
                            .join(", ")
                    )
                } else {
                    "off".into()
                }
            ));
            (json!(r), text)
        }
        WorkspaceCmd::State { state, by } => {
            let a = match state {
                StateArg::Idle => Activity::Idle,
                StateArg::AgentRunning => Activity::AgentRunning,
            };
            let applied = workspace::set_activity(cwd, a, by.as_deref())?;
            let text = match a {
                Activity::Idle if applied.is_empty() => "idle".to_string(),
                Activity::Idle => format!("idle; applied {} queued edits", applied.len()),
                Activity::AgentRunning => {
                    "agent running: edits from other workspaces wait".to_string()
                }
            };
            (json!({ "state": a, "applied": applied }), text)
        }
        WorkspaceCmd::Requests { workspace: target } => {
            let w = Window::open(cwd)?;
            let mut out = Vec::new();
            let locals = match &target {
                Some(t) => vec![workspace::find_local(&w, t)?],
                None => workspace::locals(&w)?,
            };
            for l in locals {
                out.extend(workspace::requests(&l.git_dir));
            }
            out.sort_by_key(|r| r.created_at);
            let text = out
                .iter()
                .map(|r| {
                    format!(
                        "{} {} {:?} {}{}\n",
                        r.id,
                        r.workspace,
                        r.status,
                        serde_json::to_value(&r.op)
                            .ok()
                            .and_then(|v| v["op"].as_str().map(str::to_string))
                            .unwrap_or_default(),
                        r.reason
                            .as_deref()
                            .map(|x| format!(": {x}"))
                            .unwrap_or_default()
                    )
                    .to_lowercase()
                })
                .collect::<String>();
            (json!({ "requests": out }), text)
        }
        WorkspaceCmd::Cancel { request } => {
            let r = workspace::cancel(cwd, &request)?;
            (json!({ "request": r }), format!("cancelled {request}"))
        }
        WorkspaceCmd::Drain => {
            let done = workspace::drain(cwd)?;
            let text = format!("applied {} queued edits", done.len());
            (json!({ "applied": done }), text)
        }
        WorkspaceCmd::Prune { yes, all } => {
            let r = workspace::prune(cwd, all, yes)?;
            let mut text = String::new();
            let verb = if r.applied { "removed" } else { "would remove" };
            for i in &r.remove {
                text += &format!("{verb} {} ({})\n", i.name, i.folder);
            }
            for i in &r.keep {
                text += &format!(
                    "kept {} ({}): {}\n",
                    i.name,
                    i.folder,
                    i.reason.as_deref().unwrap_or_default()
                );
            }
            text += &match (r.remove.len(), r.applied) {
                (0, _) => "nothing to remove".to_string(),
                (n, true) => format!("removed {n} worktree{}", if n == 1 { "" } else { "s" }),
                (n, false) => format!(
                    "{n} worktree{} can go; run `agentvc workspace prune --yes` to remove {}",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "it" } else { "them" }
                ),
            };
            (json!(r), text)
        }
        WorkspaceCmd::Publish => {
            let p = workspace::publish(cwd)?;
            let text = format!("published {} as {} on {}", p.workspace, p.r#ref, p.remote);
            (json!(p), text)
        }
    })
}

/// `agentvc space ...`.
pub fn run_space(cwd: &Path, cmd: Option<SpaceCmd>) -> anyhow::Result<(Value, String)> {
    Ok(match cmd.unwrap_or(SpaceCmd::Show) {
        SpaceCmd::Show => show_space(cwd)?,
        SpaceCmd::Ls => {
            let here = Window::open(cwd).ok().and_then(|w| {
                checkouts::register(&w);
                checkouts::describe(&w)
            });
            let all = checkouts::known_spaces();
            let mut text = String::new();
            for k in &all {
                let mine = here.as_ref().map(|h| h.id == k.space.id).unwrap_or(false);
                text += &format!(
                    "{}{} {}  {}\n",
                    if mine { "* " } else { "  " },
                    k.space.name,
                    k.space.id,
                    k.space.key
                );
                for c in &k.checkouts {
                    text += &format!("    {}\n", workspace::tilde(c));
                }
            }
            if all.is_empty() {
                text = "no spaces on this machine yet\n".into();
            }
            (
                json!({ "here": here.map(|h| h.id), "machine": workspace::machine(), "spaces": all }),
                text,
            )
        }
        SpaceCmd::Name { name, reset } => {
            let w = Window::open(cwd)?;
            let s = if reset || name.is_some() {
                checkouts::set_name(&w, name.as_deref())?
            } else {
                checkouts::describe(&w).ok_or_else(|| agentvc_core::Error::Stack {
                    code: "no_space",
                    message: "this checkout joins no space; `agentvc space join KEY` joins one"
                        .into(),
                    details: None,
                })?
            };
            (json!({ "space": s }), format!("{}\n", space_line(&s)))
        }
        SpaceCmd::Join { key, reset } => join_cmd(cwd, key, reset)?,
    })
}

/// `agentvc space show`: the space and its workspaces by machine and folder.
fn show_space(cwd: &Path) -> anyhow::Result<(Value, String)> {
    let space = Space::discover(cwd).ok();
    let l = workspace::list(cwd, space.as_ref(), false)?;
    let mut text = match &l.space_info {
        Some(s) => format!("{}\n", space_line(s)),
        None => "this checkout joins no space; its workspaces:\n".into(),
    };
    // machine -> checkout -> workspaces, in list order.
    let mut groups: Vec<(String, std::path::PathBuf, Vec<&WorkspaceInfo>)> = Vec::new();
    for w in &l.workspaces {
        match groups
            .iter_mut()
            .find(|(m, c, _)| *m == w.machine && *c == w.checkout)
        {
            Some(g) => g.2.push(w),
            None => groups.push((w.machine.clone(), w.checkout.clone(), vec![w])),
        }
    }
    let mut last_machine = None;
    let mut checkouts_json = Vec::new();
    for (m, c, ws) in &groups {
        if last_machine != Some(m) {
            text += &format!(
                "  machine {m}{}\n",
                if *m == l.machine {
                    " (this machine)"
                } else {
                    ""
                }
            );
            last_machine = Some(m);
        }
        let this = ws.first().map(|w| w.this_machine).unwrap_or(false);
        text += &format!(
            "    checkout {}\n",
            if this {
                workspace::tilde(c)
            } else {
                c.display().to_string()
            }
        );
        for w in ws {
            text += &format!(
                "      {}{} {}  {}{}{}\n",
                if w.here { "* " } else { "  " },
                w.name,
                w.id,
                w.folder,
                if w.user.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", w.user)
                },
                match w.state {
                    Activity::AgentRunning => "  agent running",
                    Activity::Idle => "",
                }
            );
        }
        checkouts_json.push(json!({
            "machine": m,
            "checkout": c,
            "workspaces": ws.iter().map(|w| json!({
                "id": w.id,
                "name": w.name,
                "kind": w.kind,
                "path": w.path,
                "folder": w.folder,
                "user": w.user,
                "state": w.state,
                "here": w.here,
            })).collect::<Vec<_>>(),
        }));
    }
    Ok((
        json!({
            "space": l.space_info,
            "machine": l.machine,
            "here": l.here,
            "checkouts": checkouts_json,
        }),
        text,
    ))
}
