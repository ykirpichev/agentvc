//! `agentvc swarm`: one goal, shared by several people's agents. See
//! `agentvc_core::swarm`.

use std::path::Path;

use agentvc_core::space::now;
use agentvc_core::swarm::{handle, Board, LiveAgent, NewTask, Post, Swarm, Task, TaskState};
use agentvc_core::swarm_run::{self, Status};
use agentvc_core::{slack, swarm_chat};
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
    /// What to send somebody so that they can join.
    Invite {
        #[command(flatten)]
        which: Which,
    },
    /// Join with this machine, so it can take tasks.
    Join {
        #[command(flatten)]
        which: Which,
    },
    /// Join, and let this machine's agents take tasks and work on them, each
    /// in a worktree of its own. While `agentvcd` runs it goes on by
    /// itself; --watch does the same here.
    Run {
        /// How many tasks at once. Defaults to what it was, or 2.
        #[arg(long, value_name = "N")]
        max: Option<usize>,
        /// Have a second agent check each finished task before it lands (the
        /// default, except for the `command` runner).
        #[arg(long, overrides_with = "no_verify")]
        verify: bool,
        /// Land finished tasks without that.
        #[arg(long)]
        no_verify: bool,
        /// Stay and keep going until interrupted.
        #[arg(long)]
        watch: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Join, and start the coordinator here: an agent that reads the code and
    /// splits the goal into tasks, for you to `approve`.
    Plan {
        #[command(flatten)]
        which: Which,
    },
    /// Take no more tasks; agents that are working go on.
    Pause {
        #[command(flatten)]
        which: Which,
    },
    /// What this machine does in the swarm, and what waits for your OK.
    Here {
        #[command(flatten)]
        which: Which,
    },
    /// Let tasks written by others run on this machine (all there are now
    /// when none is named). Nothing by others runs here without it.
    Allow {
        tasks: Vec<String>,
        #[command(flatten)]
        which: Which,
    },
    /// Give your agents these held back posts (`swarm here` lists them).
    Pass {
        #[arg(required = true, value_name = "N")]
        posts: Vec<usize>,
        /// Never give them these.
        #[arg(long)]
        never: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Let somebody's tasks and posts reach your agents without asking.
    Trust {
        /// Their name or member id (`swarm members`).
        who: String,
        /// Ask again from now on.
        #[arg(long)]
        remove: bool,
        #[command(flatten)]
        which: Which,
    },
    /// For agents: posts for you, unread until now, and who does what.
    Read,
    /// For verifiers: the work is fine, or has to be fixed.
    #[command(group(clap::ArgGroup::new("found").required(true).args(["ok", "fix"])))]
    Verdict {
        /// It is fine; say what you ran.
        #[arg(long, value_name = "TEXT")]
        ok: Option<String>,
        /// It goes back; say exactly what to fix.
        #[arg(long, value_name = "TEXT")]
        fix: Option<String>,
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
    /// Show the swarm in a Slack channel, where people can answer too.
    #[command(subcommand)]
    Slack(SlackCmd),
    /// End the swarm. Its board stays readable.
    Close {
        #[command(flatten)]
        which: Which,
    },
}

#[derive(Subcommand)]
pub enum SlackCmd {
    /// How to make the Slack app, and the manifest to make it from.
    Setup,
    /// Show the swarm in a channel. The bot's token comes from
    /// $AGENTVC_SLACK_TOKEN or --token-stdin, never from an argument, and is
    /// kept on this machine only.
    Connect {
        /// The channel's id, at the end of its link: C0123ABCD.
        channel: String,
        /// Read the bot's token from standard input.
        #[arg(long)]
        token_stdin: bool,
        /// Fine that what people write to the swarm there can be read by
        /// everyone who can read the (public) remote.
        #[arg(long)]
        public: bool,
        #[command(flatten)]
        which: Which,
    },
    /// Show it there no longer.
    Disconnect {
        /// Delete the token from this machine too.
        #[arg(long)]
        forget_token: bool,
        #[command(flatten)]
        which: Which,
    },
}

const SLACK_SETUP: &str = "\
1. Open https://api.slack.com/apps, choose Create New App, From a manifest, pick your workspace and paste the manifest below.
2. Install the app to the workspace and copy its Bot User OAuth Token (OAuth & Permissions; it starts with xoxb-).
3. In the channel, write: /invite @agentvc
4. On your machine: agentvc swarm slack connect CHANNEL_ID --token-stdin
   Paste the token, press Enter, then Ctrl-D. The channel's id is at the end of the channel's link.

One machine with the token is enough for the whole team. A second one takes over when the first is off.

";

fn slack_token(b: &Board, id: &str, stdin: bool) -> anyhow::Result<String> {
    let mut t = String::new();
    if stdin {
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)?;
    } else if let Ok(v) = std::env::var(slack::TOKEN_ENV) {
        t = v;
    } else if let Some((_, c)) = b.chat(id)? {
        t = slack::token(&c.team).unwrap_or_default();
    }
    if t.trim().is_empty() {
        return Err(agentvc_core::Error::Stack {
            code: "slack_token",
            message: format!(
                "no token: pass --token-stdin or set {}; `agentvc swarm slack setup` says where to get one",
                slack::TOKEN_ENV
            ),
            details: None,
        }
        .into());
    }
    Ok(t.trim().to_string())
}

pub fn run(cwd: &Path, c: SwarmCmd) -> anyhow::Result<(Value, String)> {
    // An agent reads, posts and proposes. The rest is up to people.
    let agent = std::env::var_os(agentvc_core::agent::ENV_DIR).is_some();
    let own = swarm_run::own_link(cwd);
    if (agent || own.is_some()) && !c.for_agents() {
        return Err(agentvc_core::Error::Stack {
            code: "person_only",
            message:
                "agents can read the swarm, post and propose tasks; this is for a person to do"
                    .into(),
            details: None,
        }
        .into());
    }
    if let SwarmCmd::Slack(SlackCmd::Setup) = &c {
        let manifest: Value = serde_json::from_str(slack::MANIFEST)?;
        return Ok((
            json!({ "steps": SLACK_SETUP, "manifest": manifest }),
            format!("{SLACK_SETUP}{}", slack::MANIFEST),
        ));
    }
    let mut b = Board::open(cwd)?;
    let which_own = own.as_ref().map(|l| l.swarm.clone());
    if let (SwarmCmd::Add { .. }, Some(l)) = (&c, &own) {
        b.agent = Some(l.name.clone());
    }
    let id = |w: Which| b.pick(w.swarm.as_deref().or(which_own.as_deref()));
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
            let live = b.live(&s.id)?;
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
                    let now = live.get(&p.member.id).and_then(|l| l.agents.get(&a.name));
                    let now = now.map(live_words).unwrap_or_default();
                    text += &format!("  @{}  {}{now}\n", a.name, about.join("  "));
                }
            }
            Ok((json!({ "swarm": s, "live": live, "me": b.me }), text))
        }
        SwarmCmd::Invite { which } => {
            let s = b.load(&id(which)?)?;
            let text = b.invite(&s);
            Ok((json!({ "swarm": s, "invite": text, "me": b.me }), text))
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
        SwarmCmd::Run {
            max,
            verify,
            no_verify,
            watch,
            which,
        } => {
            let id = id(which)?;
            let verify = (verify || no_verify).then_some(verify);
            swarm_run::run(&b, cwd, &id, max, verify)?;
            let exe = std::env::current_exe()?;
            let mut did = swarm_run::tick(cwd, &exe)?;
            loop {
                if !watch {
                    break;
                }
                for d in did.drain(..) {
                    eprintln!("{}", d.text);
                }
                let h = swarm_run::here(cwd, &id)?;
                if h.is_none_or(|h| !h.taking && h.agents.iter().all(|m| m.done)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(10));
                match swarm_run::tick(cwd, &exe) {
                    Ok(d) => did = d,
                    // Offline for a moment: the next round tries again.
                    Err(e) => eprintln!("{e}"),
                }
            }
            let s = b.load(&id)?;
            let st = swarm_run::status(&b, cwd, &s)?;
            let mut text: String = did.iter().map(|d| format!("{}\n", d.text)).collect();
            text += &status_text(&s, &st);
            if !watch {
                text += "it goes on while `agentvcd` runs, or with `agentvc swarm run --watch`\n";
            }
            Ok((
                json!({ "swarm": s, "here": st, "did": did, "me": b.me }),
                text,
            ))
        }
        SwarmCmd::Plan { which } => {
            let id = id(which)?;
            let name = swarm_run::plan(&b, cwd, &id, &std::env::current_exe()?)?;
            let s = b.load(&id)?;
            let text = format!(
                "@{name} splits the goal into tasks; look at them with `agentvc swarm tasks` and approve them with `agentvc swarm approve`\n"
            );
            Ok((json!({ "swarm": s, "agent": name, "me": b.me }), text))
        }
        SwarmCmd::Verdict { ok, fix } => {
            let good = ok.is_some();
            let s = swarm_run::verdict(cwd, good, &ok.or(fix).unwrap_or_default())?;
            let last = s.feed.last();
            let line = last.map(post_line).unwrap_or_default();
            Ok((json!({ "ok": good, "post": last }), line))
        }
        SwarmCmd::Pause { which } => {
            let id = id(which)?;
            swarm_run::pause(cwd, &id)?;
            let s = b.load(&id)?;
            let st = swarm_run::status(&b, cwd, &s)?;
            let text = status_text(&s, &st);
            Ok((json!({ "swarm": s, "here": st, "me": b.me }), text))
        }
        SwarmCmd::Here { which } => {
            let s = b.load(&id(which)?)?;
            let st = swarm_run::status(&b, cwd, &s)?;
            let text = status_text(&s, &st);
            Ok((json!({ "swarm": s, "here": st, "me": b.me }), text))
        }
        SwarmCmd::Allow { tasks, which } => {
            let s = b.load(&id(which)?)?;
            let ok = swarm_run::allow(&b, cwd, &s, &tasks)?;
            let text = if ok.is_empty() {
                "nothing waited for your OK\n".to_string()
            } else {
                format!("may run here now: {}\n", ok.join(", "))
            };
            Ok((json!({ "swarm": s, "allowed": ok, "me": b.me }), text))
        }
        SwarmCmd::Pass {
            posts,
            never,
            which,
        } => {
            let s = b.load(&id(which)?)?;
            swarm_run::pass_on(cwd, &s, &posts, !never)?;
            let st = swarm_run::status(&b, cwd, &s)?;
            let text = status_text(&s, &st);
            Ok((json!({ "swarm": s, "here": st, "me": b.me }), text))
        }
        SwarmCmd::Trust { who, remove, which } => {
            let s = b.load(&id(which)?)?;
            let ids = swarm_run::trust(cwd, &s, &who, !remove)?;
            let text = format!(
                "{} {} ({})\n",
                if remove { "asks again for" } else { "trusts" },
                who.trim_start_matches('@'),
                ids.join(", ")
            );
            Ok((
                json!({ "swarm": s, "members": ids, "trusted": !remove, "me": b.me }),
                text,
            ))
        }
        SwarmCmd::Read => {
            let r = swarm_run::read(cwd)?;
            // The latest, short enough to read in one go.
            let feed = &r.swarm.feed[r.swarm.feed.len().saturating_sub(30)..];
            let mut text = format!("{}\n", first_line(&r.swarm.goal));
            if !r.unread.is_empty() {
                text += "for you:\n";
                r.unread.iter().for_each(|p| text += &post_line(p));
            }
            text += "tasks:\n";
            for t in &r.swarm.tasks {
                text += &task_line(t, b.mine(t));
            }
            text += "feed:\n";
            feed.iter().for_each(|p| text += &post_line(p));
            let agents: Vec<_> = r.swarm.agents.iter().filter(|a| !a.retired).collect();
            Ok((
                json!({ "name": r.name, "unread": r.unread, "tasks": r.swarm.tasks, "agents": agents, "feed": feed }),
                text,
            ))
        }
        SwarmCmd::Leave { which } => {
            let id = id(which)?;
            swarm_run::pause(cwd, &id)?;
            let s = b.leave(&id)?;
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
            let (s, task) = b.add(&id(which)?, new, propose || b.agent.is_some())?;
            let t = s.task(&task)?;
            let text = task_line(t, false);
            if own.is_some() {
                return Ok((json!({ "task": t }), text));
            }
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
            if own.is_some() {
                let s = swarm_run::post(cwd, task.as_deref(), &text)?;
                let last = s.feed.last();
                let line = last.map(post_line).unwrap_or_default();
                return Ok((json!({ "post": last }), line));
            }
            let s = b.post(&id(which)?, task.as_deref(), &text)?;
            let line = s.feed.last().map(post_line).unwrap_or_default();
            done(s, line)
        }
        SwarmCmd::Slack(SlackCmd::Setup) => unreachable!("answered above"),
        SwarmCmd::Slack(SlackCmd::Connect {
            channel,
            token_stdin,
            public,
            which,
        }) => {
            let id = id(which)?;
            b.load(&id)?;
            let token = slack_token(&b, &id, token_stdin)?;
            let c = swarm_chat::connect(&b, cwd, &id, &channel, &token, public)?;
            let text = format!(
                "swarm {id} shows in {} on Slack ({}), from now on, while `agentvcd` runs here\n",
                c.channel, c.team_name
            );
            Ok((json!({ "swarm": id, "chat": c, "me": b.me }), text))
        }
        SwarmCmd::Slack(SlackCmd::Disconnect {
            forget_token,
            which,
        }) => {
            let id = id(which)?;
            let was = swarm_chat::disconnect(&b, &id)?;
            let team = b.chat(&id)?.map(|(_, c)| c.team).unwrap_or_default();
            let forgot = forget_token && slack::forget_token(&team);
            let text = format!(
                "{}{}\n",
                if was {
                    format!("swarm {id} shows in Slack no longer")
                } else {
                    format!("swarm {id} was not shown in Slack")
                },
                if forgot { "; token deleted" } else { "" }
            );
            Ok((
                json!({ "swarm": id, "disconnected": was, "token_deleted": forgot }),
                text,
            ))
        }
        SwarmCmd::Close { which } => {
            let s = b.close(&id(which)?)?;
            let text = format!("closed swarm {}\n", s.id);
            done(s, text)
        }
    }
}

impl SwarmCmd {
    /// What an agent may run.
    fn for_agents(&self) -> bool {
        matches!(
            self,
            SwarmCmd::Ls { .. }
                | SwarmCmd::Board { .. }
                | SwarmCmd::Tasks { .. }
                | SwarmCmd::Members { .. }
                | SwarmCmd::Read
                | SwarmCmd::Verdict { .. }
                | SwarmCmd::Post { .. }
                | SwarmCmd::Add { .. }
        )
    }
}

fn status_text(s: &Swarm, st: &Status) -> String {
    let h = &st.here;
    let mut text = format!(
        "{}  {}\n",
        s.id,
        if h.taking {
            format!("this machine takes tasks, up to {} at once", h.max)
        } else {
            "this machine takes no tasks".into()
        }
    );
    if let Some(e) = &h.error {
        text += &format!("  stopped: {e}\n");
    }
    if let Some(c) = &st.chat {
        text += &format!(
            "  shown in {} on Slack ({}){}\n",
            c.state.channel,
            c.state.team_name,
            match (&h.chat_error, c.token_here) {
                (Some(e), _) => format!(", but not from here: {e}"),
                (None, true) => ", also from here".into(),
                (None, false) => String::new(),
            }
        );
    }
    for m in h.agents.iter().filter(|m| !m.done) {
        text += &format!("  @{}  {}", m.name, m.agent);
        if let Some(t) = m.task.as_ref().and_then(|t| s.task(t).ok()) {
            text += &format!("  {}  {}  {}", t.id, t.state.as_str(), t.title);
        }
        if let Some(c) = m.check.as_ref().filter(|c| c.ok.is_none() && !c.gone) {
            text += &format!("  (checked by @{})", c.name);
        }
        text += "\n";
    }
    for t in st.needs_ok.iter().filter_map(|t| s.task(t).ok()) {
        text += &format!(
            "  needs your OK: {} by {}: {} (`agentvc swarm allow {}`)\n",
            t.id,
            handle(&t.added_by),
            t.title,
            t.id
        );
    }
    for p in s.feed.iter().filter(|p| st.for_me.contains(&p.n)) {
        text += "  for you: ";
        text += &post_line(p);
    }
    for (t, since) in &st.quiet {
        let who = s.task(t).ok().and_then(|t| t.owner.as_ref());
        text += &format!(
            "  {t}: nothing heard from {}'s machine for {} min (`agentvc swarm release {t} --force` lets others take it)\n",
            who.map(|o| handle(&o.name)).unwrap_or_default(),
            (agentvc_core::space::now() - since) / 60
        );
    }
    for p in s.feed.iter().filter(|p| st.held_posts.contains(&p.n)) {
        text += &format!(
            "  held back from your agents: #{} by {}: {} (`agentvc swarm pass {}`)\n",
            p.n,
            handle(&p.by),
            first_line(&p.text),
            p.n
        );
    }
    text
}

fn live_words(a: &LiveAgent) -> String {
    let state = serde_json::to_value(a.state).expect("serializes");
    let mut text = format!("  {}", state.as_str().unwrap_or_default().replace('_', " "));
    if a.needs_you {
        text += ", needs its person";
    }
    if a.seconds >= 60 {
        text += &format!(", {} min", a.seconds / 60);
    }
    if a.cost_usd > 0.0 {
        text += &format!(", ${:.2}", a.cost_usd);
    }
    text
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
