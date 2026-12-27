//! `agentvc swarm`: one goal, shared by several people's agents. See
//! `agentvc_core::swarm`.

use std::path::Path;

use agentvc_core::space::now;
use agentvc_core::swarm::{handle, Board, NewTask, Post, Swarm, Task, TaskState};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

/// Which swarm; the only open one when left out.
#[derive(Args, Default)]
pub struct Which {
    /// The swarm's id. Defaults to the only open one.
    #[arg(long, value_name = "ID")]
    swarm: Option<String>,
}

#[derive(Subcommand)]
pub enum SwarmCmd {
    /// Start a swarm on this repo's remote and join it.
    Start {
        /// What it is for.
        goal: String,
        /// A first task, by title. Repeatable; `swarm add` says more about one.
        #[arg(long = "task", value_name = "TITLE")]
        tasks: Vec<String>,
        /// Fine that everyone who can read the (public) remote can read it.
        #[arg(long)]
        public: bool,
    },
    /// Every swarm on the remote.
    Ls {
        /// As this clone last saw them, without asking the remote.
        #[arg(long)]
        offline: bool,
    },
    /// The feed: what agents and people posted and did.
    Board {
        #[command(flatten)]
        which: Which,
        /// Only what is about this task.
        #[arg(long)]
        task: Option<String>,
        /// Only what is after this number.
        #[arg(long, value_name = "N", default_value_t = 0)]
        after: usize,
    },
    /// Its tasks: who has each, and what waits for what.
    Tasks {
        #[command(flatten)]
        which: Which,
    },
    /// Its people and their agents.
    Members {
        #[command(flatten)]
        which: Which,
    },
    /// Join with this machine, so it can take tasks.
    Join {
        #[command(flatten)]
        which: Which,
    },
    /// Stop taking tasks; the ones being worked on here go back.
    Leave {
        #[command(flatten)]
        which: Which,
    },
    /// Add a task.
    Add {
        title: String,
        /// What to do, in full.
        #[arg(long)]
        text: Option<String>,
        /// A file, folder or glob it will change. Repeatable. Tasks that
        /// share some are not worked on at the same time.
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<String>,
        /// A task that must be merged first. Repeatable.
        #[arg(long, value_name = "TASK")]
        after: Vec<String>,
        /// Only propose it: nobody can take it before `swarm approve`.
        #[arg(long)]
        propose: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Approve proposed tasks (all of them when none is named).
    Approve {
        tasks: Vec<String>,
        #[command(flatten)]
        which: Which,
    },
    /// Take a task, or the first one that can start now.
    Claim {
        task: Option<String>,
        /// Take it though it waits for other tasks.
        #[arg(long, requires = "task")]
        anyway: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Give a task back.
    Release {
        task: String,
        /// Why; everyone sees it.
        #[arg(long, default_value = "")]
        reason: String,
        /// Take it away from whoever has it (their machine went quiet).
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Say that a task's work is up for review.
    Submit {
        task: String,
        #[arg(long)]
        branch: String,
        /// Its PR's number.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
        pr: Option<i64>,
        #[command(flatten)]
        which: Which,
    },
    /// Say that a task's work is merged; what waited for it can start.
    Merged {
        task: String,
        /// Though somebody else has it.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Drop a task nobody needs any more.
    Drop {
        task: String,
        #[arg(long, default_value = "")]
        reason: String,
        /// Though somebody else has it.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Post on the feed; `@name` addresses an agent or person, `@all` everyone.
    Post {
        text: String,
        /// The task it is about.
        #[arg(long)]
        task: Option<String>,
        #[command(flatten)]
        which: Which,
    },
    /// End the swarm. Its board stays readable.
    Close {
        #[command(flatten)]
        which: Which,
    },
}

pub fn run(cwd: &Path, c: SwarmCmd) -> anyhow::Result<(Value, String)> {
    let b = Board::open(cwd)?;
    let id = |w: Which| b.pick(w.swarm.as_deref());
    // What changed, then the swarm in full as JSON.
    let done = |s: Swarm, text: String| Ok((json!({ "swarm": s, "me": b.me }), text));
    match c {
        SwarmCmd::Start {
            goal,
            tasks,
            public,
        } => {
            let tasks = tasks
                .into_iter()
                .map(|title| NewTask {
                    title,
                    ..Default::default()
                })
                .collect();
            let s = b.start(&goal, tasks, public)?;
            let text = format!(
                "started swarm {} on {} with {}\nteammates join from their own clone: agentvc swarm join --swarm {}\n",
                s.id,
                b.remote,
                count(s.tasks.len(), "task"),
                s.id
            );
            done(s, text)
        }
        SwarmCmd::Ls { offline } => {
            let all = b.list(offline)?;
            let mut text = String::new();
            for s in &all {
                text += &format!(
                    "{}  {}  {}{}\n",
                    s.id,
                    progress(s),
                    first_line(&s.goal),
                    if s.closed { "  (closed)" } else { "" }
                );
            }
            if all.is_empty() {
                text = "no swarms; start one with `agentvc swarm start GOAL`\n".into();
            }
            Ok((json!({ "swarms": all, "me": b.me }), text))
        }
        SwarmCmd::Board { which, task, after } => {
            let s = b.load(&id(which)?)?;
            if let Some(t) = &task {
                s.task(t)?;
            }
            let posts: Vec<&Post> = s
                .feed
                .iter()
                .filter(|p| p.n > after && (task.is_none() || p.task == task))
                .collect();
            let mut text = format!("{}  {}\n", s.id, first_line(&s.goal));
            for p in &posts {
                text += &post_line(p);
            }
            Ok((
                json!({ "swarm": s.id, "goal": s.goal, "closed": s.closed, "posts": posts, "me": b.me }),
                text,
            ))
        }
        SwarmCmd::Tasks { which } => {
            let s = b.load(&id(which)?)?;
            let mut text = format!("{}  {}  {}\n", s.id, progress(&s), first_line(&s.goal));
            for t in &s.tasks {
                text += &task_line(t, b.mine(t));
            }
            done(s, text)
        }
        SwarmCmd::Members { which } => {
            let s = b.load(&id(which)?)?;
            let mut text = String::new();
            for p in &s.members {
                text += &format!(
                    "{} ({}{}){}\n",
                    handle(&p.member.name),
                    p.member.id,
                    if p.member.id == b.me.id {
                        ", this machine"
                    } else {
                        ""
                    },
                    if p.active { "" } else { "  left" }
                );
                for a in s
                    .agents
                    .iter()
                    .filter(|a| a.owner.id == p.member.id && !a.retired)
                {
                    let mut about: Vec<&str> = Vec::new();
                    about.extend(a.task.as_deref());
                    about.extend(a.runner.as_deref());
                    about.extend(a.model.as_deref());
                    text += &format!("  @{}  {}\n", a.name, about.join("  "));
                }
            }
            done(s, text)
        }
        SwarmCmd::Join { which } => {
            let s = b.join(&id(which)?)?;
            let text = format!(
                "joined swarm {} as {} ({})\n",
                s.id,
                handle(&b.me.name),
                b.me.id
            );
            done(s, text)
        }
        SwarmCmd::Leave { which } => {
            let s = b.leave(&id(which)?)?;
            let text = format!("left swarm {}\n", s.id);
            done(s, text)
        }
        SwarmCmd::Add {
            title,
            text,
            files,
            after,
            propose,
            which,
        } => {
            let new = NewTask {
                title,
                text: text.unwrap_or_default(),
                files,
                after,
            };
            let (s, task) = b.add(&id(which)?, new, propose)?;
            let text = task_line(s.task(&task)?, false);
            Ok((json!({ "swarm": s, "task": task, "me": b.me }), text))
        }
        SwarmCmd::Approve { tasks, which } => {
            let s = b.approve(&id(which)?, &tasks)?;
            let left = s
                .tasks
                .iter()
                .filter(|t| t.state == TaskState::Proposed)
                .count();
            let text = format!("approved; {} still proposed\n", count(left, "task"));
            done(s, text)
        }
        SwarmCmd::Claim {
            task,
            anyway,
            which,
        } => {
            let (s, task) = b.claim(&id(which)?, task.as_deref(), anyway)?;
            let t = s.task(&task)?;
            let mut text = format!("{task} is yours: {}\n", t.title);
            if !t.text.is_empty() {
                text += &format!("\n{}\n", t.text);
            }
            Ok((json!({ "swarm": s, "task": task, "me": b.me }), text))
        }
        SwarmCmd::Release {
            task,
            reason,
            force,
            which,
        } => {
            let s = b.release(&id(which)?, &task, &reason, force)?;
            done(s, format!("{task} is open again\n"))
        }
        SwarmCmd::Submit {
            task,
            branch,
            pr,
            which,
        } => {
            let s = b.submit(&id(which)?, &task, &branch, pr)?;
            done(s, format!("{task} is up for review\n"))
        }
        SwarmCmd::Merged { task, force, which } => {
            let s = b.merged(&id(which)?, &task, force)?;
            let ready: Vec<&str> = s.ready().map(|t| t.id.as_str()).collect();
            let text = if ready.is_empty() {
                format!("{task} is merged\n")
            } else {
                format!("{task} is merged; can start now: {}\n", ready.join(", "))
            };
            done(s, text)
        }
        SwarmCmd::Drop {
            task,
            reason,
            force,
            which,
        } => {
            let s = b.drop_task(&id(which)?, &task, &reason, force)?;
            done(s, format!("dropped {task}\n"))
        }
        SwarmCmd::Post { text, task, which } => {
            let s = b.post(&id(which)?, task.as_deref(), &text)?;
            let line = s.feed.last().map(post_line).unwrap_or_default();
            done(s, line)
        }
        SwarmCmd::Close { which } => {
            let s = b.close(&id(which)?)?;
            let text = format!("closed swarm {}\n", s.id);
            done(s, text)
        }
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or_default()
}

fn progress(s: &Swarm) -> String {
    let of = |st: TaskState| s.tasks.iter().filter(|t| t.state == st).count();
    format!(
        "{}/{} merged, {} working",
        of(TaskState::Merged),
        s.tasks.len() - of(TaskState::Dropped),
        of(TaskState::Working)
    )
}

fn task_line(t: &Task, mine: bool) -> String {
    let mut s = format!("  {:<4} {:<8} {}", t.id, t.state.as_str(), t.title);
    if let Some(o) = &t.owner {
        s += &format!(
            "  ({}{})",
            handle(&o.name),
            if mine { ", here" } else { "" }
        );
    }
    if let Some(pr) = t.pr {
        s += &format!("  PR #{pr}");
    }
    if !t.waits_for.is_empty() {
        s += &format!("  waits for {}", t.waits_for.join(", "));
    }
    s + "\n"
}

/// `#12 3m ago @docs (yury): text`, further lines indented.
fn post_line(p: &Post) -> String {
    let who = match &p.agent {
        Some(a) => format!("@{a} ({})", handle(&p.by)),
        None => handle(&p.by).to_string(),
    };
    format!(
        "#{} {} {who}: {}\n",
        p.n,
        ago(now() - p.at),
        p.text.replace('\n', "\n    ")
    )
}

fn ago(secs: i64) -> String {
    match secs.max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}
