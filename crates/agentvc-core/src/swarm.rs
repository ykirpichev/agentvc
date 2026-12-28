//! Swarms: one goal, split into tasks, worked on by the agents of everyone
//! who joins, each on their own machine.
//!
//! The people see what Antigravity's `/swarm` shows one person: a feed
//! ([`Swarm::feed`]) where named agents post and @mention each other, plus
//! what each task and machine is doing.
//!
//! There is no server. A swarm is an append-only log of events kept as
//! commits (with empty trees) on `refs/agentvc/swarm/<id>` of the git remote
//! the team already shares. Everything shown is that log, folded ([`fold`]).
//!
//! Two machines can't take the same task: every write is a push that says
//! which commit it builds on (`--force-with-lease=<ref>:<commit>`), and git
//! refuses it when somebody else wrote in between. The loser fetches the new
//! events, decides again and tries once more ([`Board::append`]).
//!
//! The log is written by other people's machines, so it is read with care:
//! an event that breaks the rules (a claim on a taken task) counts for
//! nothing on every machine alike, text is stripped of control characters
//! and cut to size, and a log whose history was rewritten is refused. Names
//! in it are claims, not proof: whoever can push to the remote can write
//! any name, as with git commits. Tasks carry words, files and order only,
//! never a command, a check or permissions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::agent::AgentState;
use crate::error::{Error, IoContext, Result};
use crate::export::HostRepo;
use crate::filelock::{self, FileLock};
use crate::github;
use crate::space::now;
use crate::stack::Window;

/// Where a swarm's log lives on the remote.
pub const REF_PREFIX: &str = "refs/agentvc/swarm/";
/// This clone's copy of the logs, per remote.
const LOCAL_PREFIX: &str = "refs/agentvc/remote-swarm/";
/// Where each machine says how its agents are doing: one commit per swarm
/// and machine, replaced each time. Not part of the log, and lost without
/// harm.
pub const LIVE_PREFIX: &str = "refs/agentvc/swarm-live/";
const LOCAL_LIVE_PREFIX: &str = "refs/agentvc/remote-swarm-live/";
/// Which messenger channel shows a swarm, and up to which post
/// ([`ChatState`]). See [`crate::swarm_chat`].
pub const CHAT_PREFIX: &str = "refs/agentvc/swarm-chat/";
const LOCAL_CHAT_PREFIX: &str = "refs/agentvc/remote-swarm-chat/";
/// `git config`: the remote (name or URL) that holds the logs, when it is
/// not the stack's remote, e.g. a private repo beside a public one.
pub const REMOTE_CONFIG: &str = "agentvc.swarm-remote";

const TITLE_MAX: usize = 200;
const TEXT_MAX: usize = 20_000;
const POST_MAX: usize = 4_000;
const FILES_MAX: usize = 100;
const LIVE_MAX: usize = 200;
/// How long a write keeps trying while others write too.
const APPEND_FOR: Duration = Duration::from_secs(90);
const LOCK_WAIT: Duration = Duration::from_secs(120);

fn swarm_err(code: &'static str, message: impl Into<String>, details: Value) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: (!details.is_null()).then_some(details),
    }
}

// ---- events -----------------------------------------------------------------

/// A task as written into the log.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewTask {
    pub title: String,
    /// What to do, in full. Becomes the agent's prompt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Files, folders or globs it expects to change. Tasks that share some
    /// are not worked on at the same time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Tasks that must be merged first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    Started {
        goal: String,
    },
    /// A person lends this machine's agents to the swarm.
    Joined,
    Left,
    /// `proposed` tasks wait for [`Kind::Approved`].
    TaskAdded {
        task: String,
        #[serde(flatten)]
        new: NewTask,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        proposed: bool,
    },
    Approved {
        tasks: Vec<String>,
    },
    Claimed {
        task: String,
    },
    /// Back to open. `forced`: by somebody other than the one who had it.
    Released {
        task: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        forced: bool,
    },
    /// Its work is up for review.
    Submitted {
        task: String,
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pr: Option<i64>,
    },
    Merged {
        task: String,
    },
    /// Not needed any more; tasks waiting for it go on without it.
    Dropped {
        task: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
    /// A named agent of the writer's machine, for others to @mention.
    AgentAdded {
        name: String,
        role: Role,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// `claude`, `codex`, `agy`, ...
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// It is gone for good; its name is not used again.
    AgentRetired {
        name: String,
    },
    /// A post on the feed. Whom it is for is read from its `@name`s.
    Posted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        text: String,
        /// Written in a messenger and carried over: which message it is
        /// there, so that it is carried over once. The writer
        /// ([`Event::member`]) is that person's id there, never a machine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },
    Closed,
}

/// What an agent is there for.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Splits the goal into tasks; one per swarm.
    Coordinator,
    /// Works on a task.
    Worker,
    /// Checks workers' changes and sends problems back.
    Verifier,
}

/// One entry of a swarm's log.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    /// Random; tells a write that went through from one that did not when
    /// the connection dropped before the answer.
    pub id: String,
    pub at: i64,
    /// `human:<name>` or `agent:<name>`. A claim, not proof.
    pub by: String,
    /// The machine's member id ([`Member::id`]).
    pub member: String,
    /// The machine's agent that wrote it, by name; a person otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
}

/// Who writes from here: one per person and machine (`$AGENTVC_HOME`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    /// `m` + 8 hex digits.
    pub id: String,
    /// `human:<name>`.
    pub name: String,
}

// ---- folded state -----------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Waits for a person to approve it.
    Proposed,
    Open,
    Working,
    /// Its branch or PR is up.
    Review,
    Merged,
    Dropped,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Proposed => "proposed",
            TaskState::Open => "open",
            TaskState::Working => "working",
            TaskState::Review => "review",
            TaskState::Merged => "merged",
            TaskState::Dropped => "dropped",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Post {
    /// Its number: the place in the log, the same on every machine.
    pub n: usize,
    pub at: i64,
    pub by: String,
    pub member: String,
    /// The agent that wrote it, by name.
    pub agent: Option<String>,
    /// What happened (`posted`, `claimed`, `submitted`, ...).
    pub kind: String,
    pub task: Option<String>,
    /// The agents and people it mentions, by name; `all` for everyone.
    pub to: Vec<String>,
    pub text: String,
    /// The messenger message it was carried over from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// A named agent in the swarm.
#[derive(Clone, Debug, Serialize)]
pub struct Named {
    pub name: String,
    pub role: Role,
    /// Whose machine it runs on.
    pub owner: Member,
    pub task: Option<String>,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub added_at: i64,
    pub retired: bool,
    /// The number of its latest post.
    pub last_post: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Task {
    /// `t1`, `t2`, ... in log order.
    pub id: String,
    pub title: String,
    pub text: String,
    pub files: Vec<String>,
    pub after: Vec<String>,
    pub state: TaskState,
    pub added_by: String,
    pub added_member: String,
    pub added_at: i64,
    /// Who has it, or had it when it was merged.
    pub owner: Option<Member>,
    pub claimed_at: Option<i64>,
    /// The event id of the claim that holds, so a machine can tell its own
    /// claim from a later one on the same task.
    pub claim: Option<String>,
    pub branch: Option<String>,
    pub pr: Option<i64>,
    /// Why it was last given back or dropped.
    pub reason: Option<String>,
    /// Open, but these tasks must be merged first or change the same files.
    pub waits_for: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Person {
    #[serde(flatten)]
    pub member: Member,
    pub joined_at: i64,
    /// False after `swarm leave`.
    pub active: bool,
}

/// A swarm: its log, folded.
#[derive(Clone, Debug, Serialize)]
pub struct Swarm {
    pub id: String,
    pub goal: String,
    pub started_by: String,
    pub started_at: i64,
    pub updated_at: i64,
    pub closed: bool,
    pub tasks: Vec<Task>,
    pub members: Vec<Person>,
    pub agents: Vec<Named>,
    /// Posts and what happened, oldest first.
    pub feed: Vec<Post>,
    pub events: usize,
    /// Events left out: broken, against the rules, or from a newer agentvc.
    pub skipped: usize,
}

impl Swarm {
    pub fn task(&self, id: &str) -> Result<&Task> {
        self.tasks.iter().find(|t| t.id == id).ok_or_else(|| {
            swarm_err(
                "no_task",
                format!("swarm {} has no task {id}", self.id),
                json!({ "task": id }),
            )
        })
    }

    pub fn is_member(&self, id: &str) -> bool {
        self.members.iter().any(|p| p.active && p.member.id == id)
    }

    /// Open tasks that can start now, in log order.
    pub fn ready(&self) -> impl Iterator<Item = &Task> {
        self.tasks
            .iter()
            .filter(|t| t.state == TaskState::Open && t.waits_for.is_empty())
    }

    fn at(&mut self, id: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// Apply one event; false when it breaks the rules and counts for
    /// nothing. Every machine must decide this the same way.
    fn apply(&mut self, e: &Event) -> bool {
        use TaskState::*;
        if self.closed {
            return false;
        }
        let me = Member {
            id: clean(&e.member, 40),
            name: clean(&e.by, 100),
        };
        // An agent speaks only through the machine it runs on.
        if e.agent.as_ref().is_some_and(|n| {
            !self
                .agents
                .iter()
                .any(|a| a.name == *n && a.owner.id == me.id && !a.retired)
        }) {
            return false;
        }
        let has = |t: &Task| t.owner.as_ref().is_some_and(|o| o.id == me.id);
        match &e.kind {
            Kind::Started { .. } => return false,
            Kind::Joined => match self.members.iter_mut().find(|p| p.member.id == me.id) {
                Some(p) => {
                    p.active = true;
                    p.member = me;
                }
                None => self.members.push(Person {
                    member: me,
                    joined_at: e.at,
                    active: true,
                }),
            },
            Kind::Left => match self.members.iter_mut().find(|p| p.member.id == me.id) {
                Some(p) => p.active = false,
                None => return false,
            },
            Kind::TaskAdded {
                task,
                new,
                proposed,
            } => {
                if *task != format!("t{}", self.tasks.len() + 1)
                    || new.after.iter().any(|a| self.task(a).is_err())
                {
                    return false;
                }
                self.tasks.push(Task {
                    id: task.clone(),
                    title: line(&new.title, TITLE_MAX),
                    text: clean(&new.text, TEXT_MAX),
                    files: new
                        .files
                        .iter()
                        .take(FILES_MAX)
                        .filter_map(|f| file_pattern(f))
                        .collect(),
                    after: new.after.clone(),
                    state: if *proposed { Proposed } else { Open },
                    added_by: me.name,
                    added_member: me.id,
                    added_at: e.at,
                    owner: None,
                    claimed_at: None,
                    claim: None,
                    branch: None,
                    pr: None,
                    reason: None,
                    waits_for: Vec::new(),
                });
            }
            Kind::Approved { tasks } => {
                for t in self.tasks.iter_mut() {
                    if t.state == Proposed && tasks.contains(&t.id) {
                        t.state = Open;
                    }
                }
            }
            Kind::Claimed { task } => {
                let member = self.is_member(&me.id);
                match self.at(task) {
                    Some(t) if t.state == Open && member => {
                        t.state = Working;
                        t.owner = Some(me);
                        t.claimed_at = Some(e.at);
                        t.claim = Some(e.id.clone());
                        t.reason = None;
                    }
                    _ => return false,
                }
            }
            Kind::Released {
                task,
                reason,
                forced,
            } => match self.at(task) {
                Some(t) if matches!(t.state, Working | Review) && (*forced || has(t)) => {
                    t.state = Open;
                    t.owner = None;
                    t.claimed_at = None;
                    t.claim = None;
                    t.branch = None;
                    t.pr = None;
                    t.reason = some(clean(reason, POST_MAX));
                }
                _ => return false,
            },
            Kind::Submitted { task, branch, pr } => match self.at(task) {
                Some(t) if matches!(t.state, Working | Review) && has(t) => {
                    t.state = Review;
                    t.branch = some(line(branch, 250));
                    t.pr = pr.or(t.pr);
                }
                _ => return false,
            },
            // Anyone may see that a PR merged, so anyone may say so.
            Kind::Merged { task } => match self.at(task) {
                Some(t) if matches!(t.state, Working | Review) => t.state = Merged,
                _ => return false,
            },
            Kind::Dropped { task, reason } => match self.at(task) {
                Some(t) if !matches!(t.state, Merged | Dropped) => {
                    t.state = Dropped;
                    t.reason = some(clean(reason, POST_MAX));
                }
                _ => return false,
            },
            Kind::AgentAdded {
                name,
                role,
                task,
                runner,
                model,
            } => {
                let member = self.is_member(&me.id);
                if !member
                    || !good_name(name)
                    || self.taken(name)
                    || task.as_ref().is_some_and(|t| self.task(t).is_err())
                    || *role == Role::Coordinator
                        && self
                            .agents
                            .iter()
                            .any(|a| a.role == Role::Coordinator && !a.retired)
                {
                    return false;
                }
                self.agents.push(Named {
                    name: name.clone(),
                    role: *role,
                    owner: me,
                    task: task.clone(),
                    runner: runner.as_deref().and_then(|r| some(line(r, 60))),
                    model: model.as_deref().and_then(|m| some(line(m, 100))),
                    added_at: e.at,
                    retired: false,
                    last_post: None,
                });
            }
            Kind::AgentRetired { name } => {
                match self
                    .agents
                    .iter_mut()
                    .find(|a| a.name == *name && a.owner.id == me.id && !a.retired)
                {
                    Some(a) => a.retired = true,
                    None => return false,
                }
            }
            Kind::Posted { task, text, .. } => {
                if clean(text, POST_MAX).is_empty()
                    || task.as_ref().is_some_and(|t| self.task(t).is_err())
                {
                    return false;
                }
            }
            Kind::Closed => self.closed = true,
        }
        true
    }

    /// Whether an agent has or had `name`, or a person goes by it.
    fn taken(&self, name: &str) -> bool {
        name == "all"
            || self.agents.iter().any(|a| a.name == name)
            || self.members.iter().any(|p| handle(&p.member.name) == name)
    }

    /// A name nobody has yet, from `like`: `docs`, else `docs-2`, ...
    pub fn free_name(&self, like: &str) -> String {
        let mut base: String = crate::stack::slug(like).chars().take(24).collect();
        base = base.trim_matches('-').to_string();
        if !good_name(&base) {
            base = "agent".into();
        }
        (1..)
            .map(|n| match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            })
            .find(|n| !self.taken(n))
            .expect("some number is free")
    }

    /// Whom `text` is for: the `@name`s in it that are somebody here.
    /// `@fix` also names the group `fix-1`, `fix-2`, ...
    pub fn mentions(&self, text: &str) -> Vec<String> {
        let mut to: Vec<String> = Vec::new();
        let mut add = |n: &str| {
            if !to.iter().any(|t| t == n) {
                to.push(n.to_string());
            }
        };
        let mut before = ' ';
        for (i, c) in text.char_indices() {
            let starts = c == '@' && !before.is_alphanumeric();
            before = c;
            if !starts {
                continue;
            }
            let name: String = text[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
                .trim_end_matches('-')
                .to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            if self.taken(&name) {
                add(&name);
                continue;
            }
            for a in &self.agents {
                let n = a.name.strip_prefix(&name).and_then(|r| r.strip_prefix('-'));
                if !a.retired && n.is_some_and(|n| n.parse::<u32>().is_ok()) {
                    add(&a.name);
                }
            }
        }
        to
    }

    /// The feed's line for event `e`, number `n`, once it counted.
    fn record(&mut self, n: usize, e: &Event) {
        let (task, text) = match &e.kind {
            Kind::Started { goal } => (None, goal.clone()),
            Kind::Joined => (None, "joined".into()),
            Kind::Left => (None, "left".into()),
            Kind::TaskAdded {
                task,
                new,
                proposed,
            } => (
                Some(task.clone()),
                format!(
                    "{} {task}: {}",
                    if *proposed { "proposed" } else { "added" },
                    new.title
                ),
            ),
            Kind::Approved { tasks } => (None, format!("approved {}", tasks.join(", "))),
            Kind::Claimed { task } => (Some(task.clone()), format!("took {task}")),
            Kind::Released { task, reason, .. } => {
                (Some(task.clone()), because("gave back", task, reason))
            }
            Kind::Submitted { task, branch, pr } => (
                Some(task.clone()),
                match pr {
                    Some(pr) => format!("{task} is up for review: {branch}, PR #{pr}"),
                    None => format!("{task} is up for review: {branch}"),
                },
            ),
            Kind::Merged { task } => (Some(task.clone()), format!("{task} is merged")),
            Kind::Dropped { task, reason } => {
                (Some(task.clone()), because("dropped", task, reason))
            }
            Kind::AgentAdded { name, task, .. } => (
                task.clone(),
                match task {
                    Some(t) => format!("added @{name} for {t}"),
                    None => format!("added @{name}"),
                },
            ),
            Kind::AgentRetired { name } => (None, format!("retired @{name}")),
            Kind::Posted { task, text, .. } => (task.clone(), text.clone()),
            Kind::Closed => (None, "closed the swarm".into()),
        };
        let text = clean(&text, TEXT_MAX);
        let posted = matches!(e.kind, Kind::Posted { .. });
        if let Some(a) = e
            .agent
            .as_ref()
            .filter(|_| posted)
            .and_then(|n| self.agents.iter_mut().find(|a| a.name == *n))
        {
            a.last_post = Some(n);
        }
        let kind = serde_json::to_value(&e.kind).expect("serializes");
        self.feed.push(Post {
            n,
            at: e.at,
            by: clean(&e.by, 100),
            member: clean(&e.member, 40),
            agent: e.agent.clone(),
            kind: kind["kind"].as_str().unwrap_or_default().to_string(),
            task,
            to: if posted {
                self.mentions(&text)
            } else {
                Vec::new()
            },
            text,
            via: match &e.kind {
                Kind::Posted { via, .. } => via.as_deref().map(|v| line(v, 200)),
                _ => None,
            },
        });
    }

    /// Fill in [`Task::waits_for`]: unmerged tasks it comes after, and
    /// tasks under way that change the same files.
    fn compute_waits(&mut self) {
        let busy: Vec<(String, Vec<String>)> = self
            .tasks
            .iter()
            .filter(|t| matches!(t.state, TaskState::Working | TaskState::Review))
            .map(|t| (t.id.clone(), t.files.clone()))
            .collect();
        let settled: BTreeSet<String> = self
            .tasks
            .iter()
            .filter(|t| matches!(t.state, TaskState::Merged | TaskState::Dropped))
            .map(|t| t.id.clone())
            .collect();
        for t in &mut self.tasks {
            if !matches!(t.state, TaskState::Open | TaskState::Proposed) {
                continue;
            }
            let mut w: Vec<String> = t
                .after
                .iter()
                .filter(|a| !settled.contains(*a))
                .cloned()
                .collect();
            for (id, files) in &busy {
                if !w.contains(id) && share_files(&t.files, files) {
                    w.push(id.clone());
                }
            }
            t.waits_for = w;
        }
    }
}

fn because(what: &str, task: &str, reason: &str) -> String {
    if reason.trim().is_empty() {
        format!("{what} {task}")
    } else {
        format!("{what} {task}: {reason}")
    }
}

/// What a person is @mentioned by: `human:yury` is `yury`.
pub fn handle(name: &str) -> &str {
    name.strip_prefix("human:").unwrap_or(name)
}

/// An agent's name: lowercase letters, digits and inner dashes.
fn good_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 30
        && !n.starts_with('-')
        && !n.ends_with('-')
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn some(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// Text from the log, safe to print: no control characters but newlines and
/// tabs, and at most `max` characters.
fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// [`clean`] on one line.
fn line(s: &str, max: usize) -> String {
    clean(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// The state after `events` (oldest first). `None` when the log does not
/// begin with a start.
pub fn fold(id: &str, events: &[Option<Event>]) -> Option<Swarm> {
    let first = events.first()?.as_ref()?;
    let Kind::Started { goal } = &first.kind else {
        return None;
    };
    let mut s = Swarm {
        id: id.to_string(),
        goal: clean(goal, TEXT_MAX),
        started_by: clean(&first.by, 100),
        started_at: first.at,
        updated_at: first.at,
        closed: false,
        tasks: Vec::new(),
        members: vec![Person {
            member: Member {
                id: clean(&first.member, 40),
                name: clean(&first.by, 100),
            },
            joined_at: first.at,
            active: true,
        }],
        agents: Vec::new(),
        feed: Vec::new(),
        events: events.len(),
        skipped: 0,
    };
    s.record(1, first);
    for (i, e) in events.iter().enumerate().skip(1) {
        match e {
            Some(e) if s.apply(e) => {
                s.updated_at = s.updated_at.max(e.at);
                s.record(i + 1, e);
            }
            _ => s.skipped += 1,
        }
    }
    s.compute_waits();
    Some(s)
}

// ---- files ------------------------------------------------------------------

/// A task's file, folder or glob, relative to the repo with `/` separators;
/// `None` when it is empty or points outside the repo.
fn file_pattern(p: &str) -> Option<String> {
    let p = line(p, 500).replace('\\', "/");
    if p.starts_with('/') || p.split('/').any(|c| c == "..") {
        return None;
    }
    let p = p
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect::<Vec<_>>()
        .join("/");
    let p = p.strip_suffix("/**").unwrap_or(&p).to_string();
    (!p.is_empty()).then_some(p)
}

/// The leading folders of a glob that have no wildcard.
fn literal_root(p: &str) -> String {
    p.split('/')
        .take_while(|c| !c.contains(['*', '?', '[', '{']))
        .collect::<Vec<_>>()
        .join("/")
}

fn under(p: &str, dir: &str) -> bool {
    dir.is_empty() || p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// Whether two patterns can name the same file. A folder covers what is in
/// it. Two globs are compared by their literal folders, which may say yes
/// too often: waiting costs less than a conflict.
fn may_overlap(a: &str, b: &str) -> bool {
    let (ra, rb) = (literal_root(a), literal_root(b));
    match (ra == a, rb == b) {
        (true, true) | (false, false) => under(&ra, &rb) || under(&rb, &ra),
        (false, true) => may_overlap(b, a),
        (true, false) => {
            under(&rb, a)
                || globset::GlobBuilder::new(b)
                    .literal_separator(true)
                    .build()
                    .map(|g| {
                        let g = g.compile_matcher();
                        // The file, or a folder the glob names as a whole.
                        Path::new(a)
                            .ancestors()
                            .any(|p| !p.as_os_str().is_empty() && g.is_match(p))
                    })
                    // A pattern nobody can read overlaps everything near it.
                    .unwrap_or_else(|_| under(a, &rb))
        }
    }
}

fn share_files(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| may_overlap(x, y)))
}

// ---- the log on the remote --------------------------------------------------

fn random_hex(n: usize) -> String {
    use std::io::Read;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut h = Sha1::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(N.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    h.update(crate::workspace::machine().as_bytes());
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut buf = [0u8; 16];
        if f.read_exact(&mut buf).is_ok() {
            h.update(buf);
        }
    }
    hex::encode(h.finalize())[..n].to_string()
}

/// How one machine's agents in a swarm were doing at `at`. No step or path:
/// those can hold what was said in a conversation, which stays local.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Live {
    pub at: i64,
    #[serde(default)]
    pub agents: BTreeMap<String, LiveAgent>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LiveAgent {
    pub state: AgentState,
    /// Waits for its person.
    #[serde(default)]
    pub needs_you: bool,
    #[serde(default)]
    pub seconds: i64,
    #[serde(default)]
    pub cost_usd: f64,
}

/// The channel that shows a swarm. Kept beside the log, so whoever holds the
/// messenger's token can carry posts there, for the whole team.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatState {
    /// The messenger: `slack`.
    pub app: String,
    /// The workspace there, by id and name.
    pub team: String,
    #[serde(default)]
    pub team_name: String,
    pub channel: String,
    /// When it was connected; older messages are none of the swarm's.
    pub since: i64,
    /// Posts up to this number are in the channel.
    pub sent: usize,
    /// The machine that last sent some, and when it started to.
    pub by: String,
    pub at: i64,
    /// It is still at it, or died before it could say it was done.
    #[serde(default)]
    pub sending: bool,
    /// Disconnected.
    #[serde(default)]
    pub off: bool,
}

/// Who can read what goes into the log.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    Private,
    /// On GitHub, but it did not say (no token, offline).
    Unknown,
    /// Not a GitHub repository; nobody to ask.
    NotGithub,
}

/// The swarms on one remote, seen from one clone.
pub struct Board {
    repo: HostRepo,
    /// A remote's name or URL.
    pub remote: String,
    /// The remote the code itself is on.
    code: String,
    lock: PathBuf,
    local: String,
    local_live: String,
    local_chat: String,
    pub me: Member,
    /// Write as this agent of ours instead of as the person.
    pub agent: Option<String>,
}

impl Board {
    pub fn open(cwd: &Path) -> Result<Board> {
        let w = Window::open(cwd)?;
        let config = |k: &str| {
            w.repo
                .git(&["config", "--get", k], None)
                .ok()
                .filter(|v| !v.is_empty())
        };
        let remote = config(REMOTE_CONFIG).unwrap_or_else(|| w.state.remote.clone());
        if remote.is_empty() {
            return Err(swarm_err(
                "no_remote",
                format!("this repo has no remote to share a swarm on; add one, or name one with `git config {REMOTE_CONFIG} URL`"),
                Value::Null,
            ));
        }
        let name = std::env::var("AGENTVC_USER")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| config("user.name"))
            .or_else(|| some(crate::workspace::user()));
        let me = Member {
            id: member_id(&w.common_dir)?,
            name: crate::config::human_actor(name.as_deref()),
        };
        // Logs of another remote never mix with these.
        let key = hex::encode(Sha1::digest(remote.as_bytes()));
        Ok(Board {
            lock: w.common_dir.join("agentvc").join("swarm.lock"),
            local: format!("{LOCAL_PREFIX}{}/", &key[..8]),
            local_live: format!("{LOCAL_LIVE_PREFIX}{}/", &key[..8]),
            local_chat: format!("{LOCAL_CHAT_PREFIX}{}/", &key[..8]),
            code: w.state.remote.clone(),
            repo: w.repo,
            remote,
            me,
            agent: None,
        })
    }

    /// One reader or writer of this clone's copies at a time.
    fn locked(&self) -> Result<FileLock> {
        filelock::acquire(&self.lock, LOCK_WAIT, Duration::from_millis(50))?.map_err(|h| {
            let by = h
                .map(|h| format!(" ({})", h.describe()))
                .unwrap_or_default();
            swarm_err(
                "swarm_locked",
                format!("another agentvc command is using this clone's swarms{by}"),
                Value::Null,
            )
        })
    }

    fn url(&self) -> String {
        self.url_of(&self.remote)
    }

    fn url_of(&self, remote: &str) -> String {
        self.repo
            .git(&["remote", "get-url", remote], None)
            .unwrap_or_else(|_| remote.to_string())
    }

    /// The code's page on github.com, to link PRs to.
    pub fn web(&self) -> Option<String> {
        let url = self.url_of(&self.code);
        (github::remote_host(&url).as_deref() == Some("github.com"))
            .then(|| github::parse_remote(&url))?
            .map(|r| format!("https://github.com/{r}"))
    }

    /// What to send somebody so that they can join: there is no server that
    /// could invite them.
    pub fn invite(&self, s: &Swarm) -> String {
        let board = without_login(&self.url());
        let code = if self.code.is_empty() {
            board.clone()
        } else {
            without_login(&self.url_of(&self.code))
        };
        let folder = code.trim_end_matches('/').trim_end_matches(".git");
        let folder = folder.rsplit(['/', ':']).next().unwrap_or("repo");
        let elsewhere = if board == code {
            String::new()
        } else {
            format!("   git config {REMOTE_CONFIG} {board}\n")
        };
        format!(
            "Join the swarm \"{goal}\" with your own agents:

1. You need push access to {board}. That is where the board lives.
2. Install agentvc:
   curl --retry 5 -fsSL https://raw.githubusercontent.com/ykirpichev/agentvc/main/scripts/get.sh | sh
   (Windows: https://github.com/ykirpichev/agentvc/releases/latest)
3. In your clone of the repo:
   git clone {code} && cd {folder}
{elsewhere}   agentvcd start
4. Open Swarms on the page it names, or run: agentvc swarm run --swarm {id}

Your agents run on your machine, with your tools and accounts. A task somebody else wrote waits there for your OK.
",
            goal = line(&s.goal, 200),
            id = s.id,
        )
    }

    pub fn visibility(&self) -> Visibility {
        let url = self.url();
        if github::remote_host(&url).is_none() && std::env::var_os(github::API_ENV).is_none()
            || !github::remote_is_github(&url)
        {
            return Visibility::NotGithub;
        }
        let asked = github::parse_remote(&url).and_then(|r| {
            let api = github::Api::new(github::token().ok()?);
            api.call("GET", &format!("/repos/{r}"), None).ok()
        });
        match asked.and_then(|v| v["private"].as_bool()) {
            Some(true) => Visibility::Private,
            Some(false) => Visibility::Public,
            None => Visibility::Unknown,
        }
    }

    fn remote_error(&self, e: Error, refname: &str) -> Error {
        match github::push_error(e, &self.remote, refname) {
            Error::Git { cmd, stderr } => swarm_err(
                "remote_failed",
                format!("git {cmd} with {} failed: {stderr}", self.remote),
                json!({ "remote": self.remote }),
            ),
            other => other,
        }
    }

    /// Bring this clone's copy of the logs up to date.
    fn fetch(&self, id: Option<&str>) -> Result<()> {
        let one = id.unwrap_or("*");
        let before = self.copies()?;
        let (from, to) = (format!("{REF_PREFIX}{one}"), format!("{}{one}", self.local));
        let live = match id {
            Some(id) => format!("{id}/*"),
            None => "*".to_string(),
        };
        let args = [
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--prune",
            &self.remote,
            &format!("+{from}:{to}"),
            &format!("+{LIVE_PREFIX}{live}:{}{live}", self.local_live),
            &format!("+{CHAT_PREFIX}{live}:{}{live}", self.local_chat),
        ];
        match self.repo.git(&args, None) {
            Ok(_) => {}
            Err(Error::Git { stderr, .. })
                if id.is_some() && stderr.contains("couldn't find remote ref") =>
            {
                return Err(no_swarm(one))
            }
            Err(e) => return Err(self.remote_error(e, &from)),
        }
        // The log only ever grows. One that lost events was rewritten:
        // keep the copy we had and say so.
        for (id, tip) in self.copies()? {
            let Some(old) = before.get(&id).filter(|o| **o != tip) else {
                continue;
            };
            if !self.repo.is_ancestor(old, &tip) {
                let local = format!("{}{id}", self.local);
                self.repo.git(&["update-ref", &local, old], None)?;
                return Err(swarm_err(
                    "swarm_rewritten",
                    format!("somebody rewrote the log of swarm {id} on {}: it no longer contains what this clone read before. Ask your team; to accept the new log, run `git update-ref -d {local}`", self.remote),
                    json!({ "swarm": id, "had": old, "now": tip }),
                ));
            }
        }
        Ok(())
    }

    /// id -> tip of the copies in this clone.
    fn copies(&self) -> Result<BTreeMap<String, String>> {
        let out = self.repo.git(
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                &self.local,
            ],
            None,
        )?;
        Ok(out
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter_map(|(o, r)| Some((r.strip_prefix(&self.local)?.to_string(), o.to_string())))
            .collect())
    }

    /// The events up to commit `tip`, oldest first; `None` for ones this
    /// build can't read.
    fn events(&self, tip: &str) -> Result<Vec<Option<Event>>> {
        // NUL-separated bodies; a body is one line of JSON after the subject.
        let out = self.repo.git_raw(&[
            "log",
            "--reverse",
            "--first-parent",
            "-z",
            "--format=%b",
            tip,
        ])?;
        let mut v: Vec<Option<Event>> = out
            .split('\0')
            .map(|b| serde_json::from_str(b.trim()).ok())
            .collect();
        // Some gits end the last record, some only separate.
        if out.ends_with('\0') {
            v.pop();
        }
        Ok(v)
    }

    fn read(&self, id: &str) -> Result<(String, Swarm)> {
        let tip = self
            .repo
            .rev(&format!("{}{id}", self.local))
            .ok_or_else(|| no_swarm(id))?;
        let s = fold(id, &self.events(&tip)?).ok_or_else(|| {
            swarm_err(
                "bad_swarm",
                format!("the log of swarm {id} does not begin with a start; is it from a newer agentvc?"),
                json!({ "swarm": id }),
            )
        })?;
        Ok((tip, s))
    }

    /// Ask the remote for news of every swarm. Whether there was some.
    pub fn refresh(&self) -> Result<bool> {
        let _l = self.locked()?;
        let before = self.version()?;
        self.fetch(None)?;
        Ok(self.version()? != before)
    }

    /// Changes whenever this clone's copy of the logs or of the machines'
    /// signs of life does.
    pub fn version(&self) -> Result<String> {
        self.repo.git(
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                &self.local,
                &self.local_live,
            ],
            None,
        )
    }

    /// Tell the others how this machine's agents in `id` are doing.
    pub fn say_live(&self, id: &str, live: &Live) -> Result<()> {
        check_id(id)?;
        let tree = self.repo.git(&["mktree"], Some(""))?;
        let body = serde_json::to_string(live).expect("serializes");
        let c = self.repo.git(
            &[
                "-c",
                "user.name=agentvc",
                "-c",
                "user.email=agentvc@localhost",
                "commit-tree",
                &tree,
            ],
            Some(&format!("swarm: live\n\n{body}\n")),
        )?;
        let r = format!("{LIVE_PREFIX}{id}/{}", self.me.id);
        // Only this machine writes here, so there is nothing to lose.
        let to = format!("+{c}:{r}");
        self.repo
            .git(&["push", "--quiet", "--no-verify", &self.remote, &to], None)
            .map_err(|e| self.remote_error(e, &r))?;
        let local = format!("{}{id}/{}", self.local_live, self.me.id);
        self.repo.git(&["update-ref", &local, &c], None)?;
        Ok(())
    }

    /// The machines' last signs of life in `id`, by member id, as this clone
    /// last read them. Like the log, it is what others wrote: one that can't
    /// be read is left out, and none is from the future.
    pub fn live(&self, id: &str) -> Result<BTreeMap<String, Live>> {
        check_id(id)?;
        let from = format!("{}{id}/", self.local_live);
        let out = self.repo.git(
            &[
                "for-each-ref",
                "--format=%(refname) %(contents:body)",
                &from,
            ],
            None,
        )?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let (who, body) = l.strip_prefix(&from)?.split_once(' ')?;
                let mut l: Live = serde_json::from_str(body).ok()?;
                l.at = l.at.min(now());
                l.agents = l.agents.into_iter().take(LIVE_MAX).collect();
                Some((who.to_string(), l))
            })
            .collect())
    }

    /// The swarms this clone has read, by id.
    pub fn known(&self) -> Result<Vec<String>> {
        Ok(self.copies()?.into_keys().collect())
    }

    /// The channel that shows `id`, as this clone last read it, and the
    /// commit that says so.
    pub fn chat(&self, id: &str) -> Result<Option<(String, ChatState)>> {
        check_id(id)?;
        let Some(tip) = self.repo.rev(&format!("{}{id}/state", self.local_chat)) else {
            return Ok(None);
        };
        let body = self.repo.git(&["log", "-1", "--format=%b", &tip], None)?;
        // From a newer agentvc: left alone.
        Ok(serde_json::from_str(body.trim()).ok().map(|c| (tip, c)))
    }

    /// Replace the channel state read as commit `old`. False when somebody
    /// else did so first.
    pub fn set_chat(&self, id: &str, old: Option<&str>, new: &ChatState) -> Result<bool> {
        check_id(id)?;
        let _l = self.locked()?;
        let tree = self.repo.git(&["mktree"], Some(""))?;
        // The random part tells two machines' writes of the same second apart.
        let body = serde_json::to_string(new).expect("serializes");
        let msg = format!("swarm: chat {}\n\n{body}\n", random_hex(8));
        let c = self.repo.git(
            &[
                "-c",
                "user.name=agentvc",
                "-c",
                "user.email=agentvc@localhost",
                "commit-tree",
                &tree,
            ],
            Some(&msg),
        )?;
        let (r, local) = (
            format!("{CHAT_PREFIX}{id}/state"),
            format!("{}{id}/state", self.local_chat),
        );
        let lease = format!("--force-with-lease={r}:{}", old.unwrap_or(""));
        let to = format!("{c}:{r}");
        let args = ["push", "--quiet", "--no-verify", &lease, &self.remote, &to];
        if let Err(e) = self.repo.git(&args, None) {
            // The answer can get lost after the push went through.
            self.fetch(Some(id))?;
            let at = self.repo.rev(&local);
            return if at.as_ref() == Some(&c) {
                Ok(true)
            } else if at.as_deref() == old {
                Err(self.remote_error(e, &r))
            } else {
                Ok(false)
            };
        }
        self.repo.git(&["update-ref", &local, &c], None)?;
        Ok(true)
    }

    /// Whether the board may take text from a messenger, whose people did
    /// not choose to write where everyone can read.
    pub fn check_private(&self) -> Result<()> {
        match self.visibility() {
            Visibility::Private | Visibility::NotGithub => Ok(()),
            v => Err(swarm_err(
                "public_repo",
                format!("{} is a public repository, or GitHub did not say: what people write to the swarm in the channel is copied to its board, where anyone could read it. Pass --public if that is fine", self.remote),
                json!({ "remote": self.remote, "visibility": v }),
            )),
        }
    }

    /// Swarm `id` as this clone last read it, without asking the remote.
    pub fn last_seen(&self, id: &str) -> Result<Swarm> {
        check_id(id)?;
        Ok(self.read(id)?.1)
    }

    /// Every swarm on the remote, newest first. With `offline`, as this
    /// clone last saw them.
    pub fn list(&self, offline: bool) -> Result<Vec<Swarm>> {
        if !offline {
            self.refresh()?;
        }
        let mut all: Vec<Swarm> = self
            .copies()?
            .keys()
            .filter_map(|id| self.read(id).ok().map(|r| r.1))
            .collect();
        all.sort_by(|a, b| b.started_at.cmp(&a.started_at).then(a.id.cmp(&b.id)));
        Ok(all)
    }

    pub fn load(&self, id: &str) -> Result<Swarm> {
        check_id(id)?;
        let _l = self.locked()?;
        self.fetch(Some(id))?;
        Ok(self.read(id)?.1)
    }

    /// The swarm meant when none is named: the only open one.
    pub fn pick(&self, id: Option<&str>) -> Result<String> {
        if let Some(id) = id {
            check_id(id)?;
            return Ok(id.to_string());
        }
        let open: Vec<Swarm> = self
            .list(false)?
            .into_iter()
            .filter(|s| !s.closed)
            .collect();
        match open.as_slice() {
            [one] => Ok(one.id.clone()),
            [] => Err(swarm_err(
                "no_swarm",
                "no open swarm here; start one with `agentvc swarm start GOAL`",
                Value::Null,
            )),
            many => Err(swarm_err(
                "which_swarm",
                format!(
                    "several swarms are open; name one with --swarm: {}",
                    many.iter()
                        .map(|s| format!("{} ({})", s.id, line(&s.goal, 60)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                json!({ "swarms": many.iter().map(|s| &s.id).collect::<Vec<_>>() }),
            )),
        }
    }

    /// Carry over what `who` wrote in a messenger, once: `via` says which
    /// message it is. True when it was not there yet.
    pub fn carry_over(
        &self,
        id: &str,
        who: &Member,
        via: &str,
        at: i64,
        task: Option<&str>,
        text: &str,
    ) -> Result<bool> {
        // Cut, not refused: nobody there would see the refusal.
        let text = clean(text, POST_MAX);
        let mut new = false;
        self.append_events(id, |s| {
            new = !text.is_empty()
                && !s.closed
                && !s.feed.iter().any(|p| p.via.as_deref() == Some(via));
            if !new {
                return Ok(vec![]);
            }
            Ok(vec![Event {
                id: random_hex(16),
                at: at.min(now()),
                by: who.name.clone(),
                member: who.id.clone(),
                agent: None,
                kind: Kind::Posted {
                    task: task.filter(|t| s.task(t).is_ok()).map(str::to_string),
                    text: text.clone(),
                    via: Some(via.to_string()),
                },
            }])
        })?;
        Ok(new)
    }

    fn event(&self, kind: Kind) -> Event {
        Event {
            id: random_hex(16),
            at: now(),
            by: self.me.name.clone(),
            member: self.me.id.clone(),
            agent: self.agent.clone(),
            kind,
        }
    }

    /// Commit `events` on top of `tip`; returns the new tip.
    fn commit(&self, tip: Option<&str>, events: &[Event]) -> Result<String> {
        let tree = self.repo.git(&["mktree"], Some(""))?;
        let mut at = tip.map(str::to_string);
        for e in events {
            let body = serde_json::to_string(e).expect("serializes");
            let kind = serde_json::to_value(&e.kind).expect("serializes");
            let subject = [&kind["kind"], &kind["task"]]
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let mut args = vec![
                "-c",
                "user.name=agentvc",
                "-c",
                "user.email=agentvc@localhost",
                "commit-tree",
                &tree,
            ];
            if let Some(p) = &at {
                args.extend(["-p", p]);
            }
            let c = self
                .repo
                .git(&args, Some(&format!("swarm: {subject}\n\n{body}\n")))?;
            at = Some(c);
        }
        Ok(at.expect("at least one event"))
    }

    /// Push `new` as the log of `id`, only if it is still at `old`.
    fn push(&self, id: &str, old: Option<&str>, new: &str) -> Result<()> {
        let r = format!("{REF_PREFIX}{id}");
        self.repo
            .git(
                &[
                    "push",
                    "--quiet",
                    // The repo's pre-push hooks are about its code.
                    "--no-verify",
                    &format!("--force-with-lease={r}:{}", old.unwrap_or("")),
                    &self.remote,
                    &format!("{new}:{r}"),
                ],
                None,
            )
            .map(|_| ())
    }

    /// Start a swarm. The log can be read by whoever can read the remote,
    /// so a public one needs `public`.
    pub fn start(&self, goal: &str, tasks: Vec<NewTask>, public: bool) -> Result<Swarm> {
        let goal = clean(goal, TEXT_MAX);
        if goal.is_empty() {
            return Err(swarm_err(
                "goal_required",
                "say what the swarm is for",
                Value::Null,
            ));
        }
        let visibility = self.visibility();
        if !public && matches!(visibility, Visibility::Public | Visibility::Unknown) {
            let why = match visibility {
                Visibility::Public => "is a public repository",
                _ => "may be a public repository (GitHub did not say; is a token set up?)",
            };
            return Err(swarm_err(
                "public_repo",
                format!("{} {why}: anyone who can read it could read the swarm's goal, tasks and notes. Pass --public if that is fine, or keep swarms on a private repository with `git config {REMOTE_CONFIG} URL`", self.remote),
                json!({ "remote": self.remote, "visibility": visibility }),
            ));
        }
        let id = format!("sw{}", random_hex(6));
        let mut events = vec![self.event(Kind::Started { goal })];
        for (i, t) in tasks.into_iter().enumerate() {
            events.push(self.event(Kind::TaskAdded {
                task: format!("t{}", i + 1),
                new: checked(t, |a| (1..=i).any(|n| a == format!("t{n}")))?,
                proposed: false,
            }));
        }
        let _l = self.locked()?;
        let tip = self.commit(None, &events)?;
        self.push(&id, None, &tip)
            .map_err(|e| self.remote_error(e, &format!("{REF_PREFIX}{id}")))?;
        self.repo
            .git(&["update-ref", &format!("{}{id}", self.local), &tip], None)?;
        Ok(self.read(&id)?.1)
    }

    /// Add what `decide` returns for the swarm as it is now. When somebody
    /// else writes first, `decide` runs again on the newer state, so what it
    /// checked still holds when its events are in. Nothing is written when
    /// it returns no events.
    pub fn append(
        &self,
        id: &str,
        mut decide: impl FnMut(&Swarm) -> Result<Vec<Kind>>,
    ) -> Result<Swarm> {
        self.append_events(id, |s| {
            Ok(decide(s)?.into_iter().map(|k| self.event(k)).collect())
        })
    }

    fn append_events(
        &self,
        id: &str,
        mut decide: impl FnMut(&Swarm) -> Result<Vec<Event>>,
    ) -> Result<Swarm> {
        check_id(id)?;
        let _l = self.locked()?;
        let give_up = Instant::now() + APPEND_FOR;
        let mut same_tip = 0;
        for attempt in 0u32.. {
            self.fetch(Some(id))?;
            let (tip, s) = self.read(id)?;
            let events = decide(&s)?;
            if events.is_empty() {
                return Ok(s);
            }
            if s.closed {
                return Err(swarm_err(
                    "swarm_closed",
                    format!("swarm {id} is closed"),
                    json!({ "swarm": id }),
                ));
            }
            // What would count for nothing is not written.
            let mut after = s.clone();
            if let Some(e) = events.iter().find(|e| !after.apply(e)) {
                return Err(swarm_err(
                    "swarm_refused",
                    match &e.agent {
                        Some(a) => format!("swarm {id} does not take this from @{a}: it is not a working agent of this machine, or the task moved on"),
                        None => format!("swarm {id} does not take this: the task moved on"),
                    },
                    json!({ "swarm": id, "event": e.kind }),
                ));
            }
            let new = self.commit(Some(&tip), &events)?;
            if let Some(e) = self.push(id, Some(&tip), &new).err() {
                // The answer can get lost after the push went through, so
                // ask what is there rather than trust the error.
                self.fetch(Some(id))
                    .map_err(|_| self.remote_error(e, &format!("{REF_PREFIX}{id}")))?;
                let (at, s) = self.read(id)?;
                if self.repo.is_ancestor(&new, &at) {
                    return Ok(s);
                }
                same_tip = if at == tip { same_tip + 1 } else { 0 };
                if same_tip >= 3 {
                    // Nobody else wrote: the remote refuses us.
                    let again = self.push(id, Some(&tip), &new);
                    if let Err(e) = again {
                        return Err(self.remote_error(e, &format!("{REF_PREFIX}{id}")));
                    }
                } else if Instant::now() > give_up {
                    return Err(swarm_err(
                        "swarm_busy",
                        format!("others kept writing to swarm {id}; try again"),
                        json!({ "swarm": id }),
                    ));
                } else {
                    // Spread out the machines that lost the same race.
                    let spread = u64::from_str_radix(&random_hex(4), 16).unwrap_or(0) % 200;
                    std::thread::sleep(Duration::from_millis(
                        20 + spread * u64::from(attempt.min(5) + 1),
                    ));
                    continue;
                }
            }
            self.repo
                .git(&["update-ref", &format!("{}{id}", self.local), &new], None)?;
            return Ok(self.read(id)?.1);
        }
        unreachable!("the loop returns")
    }

    // ---- what people do -----------------------------------------------------

    pub fn join(&self, id: &str) -> Result<Swarm> {
        self.append(id, |s| {
            Ok(if s.is_member(&self.me.id) {
                vec![]
            } else {
                vec![Kind::Joined]
            })
        })
    }

    /// Stop lending this machine's agents; its tasks go back to open.
    pub fn leave(&self, id: &str) -> Result<Swarm> {
        self.append(id, |s| {
            if !s.is_member(&self.me.id) {
                return Ok(vec![]);
            }
            Ok(s.tasks
                .iter()
                .filter(|t| t.state == TaskState::Working && self.mine(t))
                .map(|t| Kind::Released {
                    task: t.id.clone(),
                    reason: "left the swarm".into(),
                    forced: false,
                })
                .chain([Kind::Left])
                .collect())
        })
    }

    /// Whether this machine has task `t`.
    pub fn mine(&self, t: &Task) -> bool {
        t.owner.as_ref().is_some_and(|o| o.id == self.me.id)
    }

    /// Add a task; returns its id too. A `proposed` one waits for approval.
    pub fn add(&self, id: &str, new: NewTask, proposed: bool) -> Result<(Swarm, String)> {
        let mut task = String::new();
        let s = self.append(id, |s| {
            task = format!("t{}", s.tasks.len() + 1);
            Ok(vec![Kind::TaskAdded {
                task: task.clone(),
                new: checked(new.clone(), |a| s.task(a).is_ok())?,
                proposed,
            }])
        })?;
        Ok((s, task))
    }

    /// Approve proposed tasks; all of them when `tasks` is empty.
    pub fn approve(&self, id: &str, tasks: &[String]) -> Result<Swarm> {
        self.append(id, |s| {
            for t in tasks {
                s.task(t)?;
            }
            let ok: Vec<String> = s
                .tasks
                .iter()
                .filter(|t| t.state == TaskState::Proposed)
                .filter(|t| tasks.is_empty() || tasks.contains(&t.id))
                .map(|t| t.id.clone())
                .collect();
            Ok(if ok.is_empty() {
                vec![]
            } else {
                vec![Kind::Approved { tasks: ok }]
            })
        })
    }

    /// Take `task`, or the first one that can start now. Returns its id.
    /// `anyway` takes a named task even while others change the same files
    /// or it comes after unmerged ones.
    pub fn claim(&self, id: &str, task: Option<&str>, anyway: bool) -> Result<(Swarm, String)> {
        let mut got = String::new();
        let s = self.append(id, |s| {
            if !s.is_member(&self.me.id) {
                return Err(not_joined(id));
            }
            let t = match task {
                Some(t) => s.task(t)?,
                None => s.ready().next().ok_or_else(|| {
                    swarm_err(
                        "nothing_ready",
                        format!("no task of swarm {id} can start now"),
                        json!({ "swarm": id }),
                    )
                })?,
            };
            got = t.id.clone();
            match t.state {
                TaskState::Open => {}
                TaskState::Working | TaskState::Review if self.mine(t) => return Ok(vec![]),
                TaskState::Working | TaskState::Review => {
                    let who = t.owner.as_ref().map(|o| o.name.as_str()).unwrap_or("?");
                    return Err(swarm_err(
                        "task_taken",
                        format!("{who} has {}", t.id),
                        json!({ "task": t.id, "owner": t.owner }),
                    ));
                }
                TaskState::Proposed => {
                    return Err(swarm_err(
                        "not_approved",
                        format!("{} waits for approval (`agentvc swarm approve {}`)", t.id, t.id),
                        json!({ "task": t.id }),
                    ))
                }
                TaskState::Merged | TaskState::Dropped => {
                    return Err(task_closed(t));
                }
            }
            if !t.waits_for.is_empty() && !anyway {
                return Err(swarm_err(
                    "task_waits",
                    format!("{} waits for {}, which it comes after or shares files with; --anyway takes it now", t.id, t.waits_for.join(", ")),
                    json!({ "task": t.id, "waits_for": t.waits_for }),
                ));
            }
            Ok(vec![Kind::Claimed { task: t.id.clone() }])
        })?;
        Ok((s, got))
    }

    /// Give `task` back. Taking it from somebody else needs `force`.
    pub fn release(&self, id: &str, task: &str, reason: &str, force: bool) -> Result<Swarm> {
        self.append(id, |s| {
            let t = s.task(task)?;
            if t.state == TaskState::Open {
                return Ok(vec![]);
            }
            let mine = self.under_way(t, force)?;
            Ok(vec![Kind::Released {
                task: task.into(),
                reason: clean(reason, POST_MAX),
                forced: !mine,
            }])
        })
    }

    /// An error unless `t` is being worked on by this machine, or by anyone
    /// with `force`. Returns whether it is this machine's.
    fn under_way(&self, t: &Task, force: bool) -> Result<bool> {
        match t.state {
            TaskState::Working | TaskState::Review => {}
            TaskState::Merged | TaskState::Dropped => return Err(task_closed(t)),
            _ => {
                return Err(swarm_err(
                    "not_claimed",
                    format!("nobody has {}", t.id),
                    json!({ "task": t.id }),
                ))
            }
        }
        let mine = self.mine(t);
        if !mine && !force {
            let who = t.owner.as_ref().map(|o| o.name.as_str()).unwrap_or("?");
            return Err(swarm_err(
                "not_yours",
                format!("{who} has {}; --force does it anyway", t.id),
                json!({ "task": t.id, "owner": t.owner }),
            ));
        }
        Ok(mine)
    }

    /// `task`'s work is up on `branch`, and as `pr` when there is one.
    pub fn submit(&self, id: &str, task: &str, branch: &str, pr: Option<i64>) -> Result<Swarm> {
        let branch = line(branch, 250);
        if branch.is_empty() {
            return Err(swarm_err("branch_required", "name the branch", Value::Null));
        }
        self.append(id, |s| {
            let t = s.task(task)?;
            self.under_way(t, false)?;
            if t.state == TaskState::Review
                && t.branch.as_deref() == Some(&branch)
                && (pr.is_none() || pr == t.pr)
            {
                return Ok(vec![]);
            }
            Ok(vec![Kind::Submitted {
                task: task.into(),
                branch: branch.clone(),
                pr,
            }])
        })
    }

    /// `task`'s work is in the trunk.
    pub fn merged(&self, id: &str, task: &str, force: bool) -> Result<Swarm> {
        self.append(id, |s| {
            let t = s.task(task)?;
            if t.state == TaskState::Merged {
                return Ok(vec![]);
            }
            self.under_way(t, force)?;
            Ok(vec![Kind::Merged { task: task.into() }])
        })
    }

    /// `task` is not needed any more.
    pub fn drop_task(&self, id: &str, task: &str, reason: &str, force: bool) -> Result<Swarm> {
        self.append(id, |s| {
            let t = s.task(task)?;
            match t.state {
                TaskState::Dropped => return Ok(vec![]),
                TaskState::Merged => return Err(task_closed(t)),
                TaskState::Working | TaskState::Review => {
                    self.under_way(t, force)?;
                }
                TaskState::Open | TaskState::Proposed => {}
            }
            Ok(vec![Kind::Dropped {
                task: task.into(),
                reason: clean(reason, POST_MAX),
            }])
        })
    }

    /// Post on the feed, about `task` or in general. `@name` in the text
    /// addresses an agent or a person, `@all` everyone.
    pub fn post(&self, id: &str, task: Option<&str>, text: &str) -> Result<Swarm> {
        let text = checked_text("post", text, POST_MAX)?;
        if text.is_empty() {
            return Err(swarm_err("text_required", "the post is empty", Value::Null));
        }
        self.append(id, |s| {
            if let Some(t) = task {
                s.task(t)?;
            }
            Ok(vec![Kind::Posted {
                task: task.map(str::to_string),
                text: text.clone(),
                via: None,
            }])
        })
    }

    /// Name one of this machine's agents; returns the name it got, `like`
    /// or `like-2` and so on when that is taken.
    pub fn add_agent(
        &self,
        id: &str,
        like: &str,
        role: Role,
        task: Option<&str>,
        runner: Option<&str>,
        model: Option<&str>,
    ) -> Result<(Swarm, String)> {
        let mut name = String::new();
        let s = self.append(id, |s| {
            if !s.is_member(&self.me.id) {
                return Err(not_joined(id));
            }
            if let Some(t) = task {
                s.task(t)?;
            }
            if let Some(c) = s
                .agents
                .iter()
                .find(|a| a.role == Role::Coordinator && !a.retired)
                .filter(|_| role == Role::Coordinator)
            {
                return Err(swarm_err(
                    "has_coordinator",
                    format!("@{} already coordinates swarm {id}", c.name),
                    json!({ "agent": c.name, "owner": c.owner }),
                ));
            }
            name = s.free_name(like);
            Ok(vec![Kind::AgentAdded {
                name: name.clone(),
                role,
                task: task.map(str::to_string),
                runner: runner.map(str::to_string),
                model: model.map(str::to_string),
            }])
        })?;
        Ok((s, name))
    }

    /// One of this machine's agents is done for good.
    pub fn retire_agent(&self, id: &str, name: &str) -> Result<Swarm> {
        self.append(id, |s| {
            match s
                .agents
                .iter()
                .find(|a| a.name == name && a.owner.id == self.me.id)
            {
                Some(a) if a.retired => Ok(vec![]),
                Some(_) => Ok(vec![Kind::AgentRetired { name: name.into() }]),
                None => Err(swarm_err(
                    "no_agent",
                    format!("this machine has no agent @{name} in swarm {id}"),
                    json!({ "agent": name }),
                )),
            }
        })
    }

    /// End the swarm; its log stays readable.
    pub fn close(&self, id: &str) -> Result<Swarm> {
        self.append(id, |s| {
            Ok(if s.closed { vec![] } else { vec![Kind::Closed] })
        })
    }
}

fn not_joined(id: &str) -> Error {
    swarm_err(
        "not_joined",
        format!("this machine has not joined swarm {id}; run `agentvc swarm join`"),
        json!({ "swarm": id }),
    )
}

fn no_swarm(id: &str) -> Error {
    swarm_err(
        "no_swarm",
        format!("no swarm {id} on the remote (`agentvc swarm ls`)"),
        json!({ "swarm": id }),
    )
}

fn task_closed(t: &Task) -> Error {
    swarm_err(
        "task_closed",
        format!("{} is {}", t.id, t.state.as_str()),
        json!({ "task": t.id, "state": t.state }),
    )
}

/// `url` without a user name or token for http(s), which are nobody else's.
fn without_login(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.starts_with("http") {
            let host = rest.split('/').next().unwrap_or_default();
            if let Some(at) = host.rfind('@') {
                return format!("{scheme}://{}", &rest[at + 1..]);
            }
        }
    }
    url.to_string()
}

/// Ids go into ref names and refspecs.
fn check_id(id: &str) -> Result<()> {
    if !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(no_swarm(&line(id, 60)))
    }
}

/// Refuse text the log would cut, rather than lose its end silently.
fn checked_text(what: &str, s: &str, max: usize) -> Result<String> {
    let n = s.trim().chars().count();
    if n > max {
        return Err(swarm_err(
            "too_long",
            format!("the {what} has {n} characters; {max} is the most"),
            json!({ "max": max }),
        ));
    }
    Ok(clean(s, max))
}

fn checked(t: NewTask, exists: impl Fn(&str) -> bool) -> Result<NewTask> {
    let title = line(&checked_text("title", &t.title, TITLE_MAX)?, TITLE_MAX);
    if title.is_empty() {
        return Err(swarm_err(
            "title_required",
            "the task needs a title",
            Value::Null,
        ));
    }
    if t.files.len() > FILES_MAX {
        return Err(swarm_err(
            "too_long",
            format!("a task names at most {FILES_MAX} files; name folders instead"),
            json!({ "max": FILES_MAX }),
        ));
    }
    if let Some(a) = t.after.iter().find(|a| !exists(a)) {
        return Err(swarm_err(
            "no_task",
            format!("there is no earlier task {a} to come after"),
            json!({ "task": a }),
        ));
    }
    let files = t
        .files
        .iter()
        .map(|f| {
            file_pattern(f).ok_or_else(|| {
                swarm_err(
                    "bad_file",
                    format!("{f:?} is not a file, folder or glob inside the repo"),
                    json!({ "file": f }),
                )
            })
        })
        .collect::<Result<_>>()?;
    Ok(NewTask {
        title,
        text: checked_text("task text", &t.text, TEXT_MAX)?,
        files,
        after: t.after,
    })
}

/// This machine's member id, made on first use in `$AGENTVC_HOME` (without
/// a home directory, in the clone).
fn member_id(common_dir: &Path) -> Result<String> {
    let dir = crate::checkouts::home().unwrap_or_else(|| common_dir.join("agentvc"));
    let file = dir.join("swarm-member");
    let read = || {
        std::fs::read_to_string(&file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 9 && s.starts_with('m'))
    };
    if let Some(id) = read() {
        return Ok(id);
    }
    std::fs::create_dir_all(&dir).at(&dir)?;
    // Two first uses at once must agree: the first to link its file wins.
    let mine = dir.join(format!("swarm-member.{}", random_hex(8)));
    let id = format!("m{}", random_hex(8));
    std::fs::write(&mine, &id).at(&mine)?;
    let linked = std::fs::hard_link(&mine, &file);
    let _ = std::fs::remove_file(&mine);
    match (linked, read()) {
        (_, Some(id)) => Ok(id),
        // No hard links here, or a damaged file: write it plainly.
        _ => {
            std::fs::write(&file, &id).at(&file)?;
            Ok(id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    struct Fx {
        _tmp: crate::testutil::TestDir,
        origin: PathBuf,
        clones: Vec<PathBuf>,
    }

    /// `n` people's clones of one repo. Without `$AGENTVC_HOME` each clone
    /// keeps its own member id.
    fn team(n: usize) -> Fx {
        let tmp = crate::testutil::tempdir();
        let root = tmp.path().to_path_buf();
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "--bare", "-q", "-b", "main"]);
        let clones = (0..n)
            .map(|i| {
                let d = root.join(format!("p{i}"));
                git(
                    &root,
                    &["clone", "-q", origin.to_str().unwrap(), d.to_str().unwrap()],
                );
                git(&d, &["config", "user.name", &format!("P{i}")]);
                d
            })
            .collect();
        Fx {
            _tmp: tmp,
            origin,
            clones,
        }
    }

    fn t(title: &str, files: &[&str], after: &[&str]) -> NewTask {
        NewTask {
            title: title.into(),
            files: files.iter().map(|s| s.to_string()).collect(),
            after: after.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn code<T: std::fmt::Debug>(r: Result<T>) -> &'static str {
        r.unwrap_err().code()
    }

    #[test]
    fn an_invite_holds_no_token() {
        assert_eq!(
            without_login("https://me:ghp_x@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            without_login("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
        let f = team(1);
        let b = Board::open(&f.clones[0]).unwrap();
        let s = b.start("Move billing", vec![], false).unwrap();
        let url = "https://me:ghp_x@github.com/o/r.git";
        git(&f.clones[0], &["remote", "set-url", "origin", url]);
        let text = b.invite(&s);
        assert!(!text.contains("ghp_x"), "{text}");
        assert!(text.contains("git clone https://github.com/o/r.git && cd r\n"));
        assert!(!text.contains(REMOTE_CONFIG), "{text}");
        assert_eq!(b.web().as_deref(), Some("https://github.com/o/r"));
        git(
            &f.clones[0],
            &[
                "config",
                REMOTE_CONFIG,
                "https://x:tok@github.com/o/private",
            ],
        );
        let text = Board::open(&f.clones[0]).unwrap().invite(&s);
        assert!(!text.contains("tok"), "{text}");
        assert!(text.contains("git config agentvc.swarm-remote https://github.com/o/private\n"));
    }

    #[test]
    fn two_people_finish_a_swarm() {
        let f = team(2);
        let (a, b) = (
            Board::open(&f.clones[0]).unwrap(),
            Board::open(&f.clones[1]).unwrap(),
        );
        assert_ne!(a.me.id, b.me.id);
        let s = a
            .start(
                "Move billing",
                vec![t("api", &["src/api"], &[]), t("ui", &["ui/"], &["t1"])],
                false,
            )
            .unwrap();
        let id = b.pick(None).unwrap();
        assert_eq!(id, s.id);
        assert_eq!(code(b.claim(&id, None, false)), "not_joined");
        b.join(&id).unwrap();
        let (s, got) = b.claim(&id, None, false).unwrap();
        assert_eq!(got, "t1");
        assert_eq!(
            s.task("t1").unwrap().owner.as_ref().unwrap().name,
            "human:p1"
        );
        assert_eq!(code(a.claim(&id, Some("t1"), false)), "task_taken");
        assert_eq!(code(a.claim(&id, Some("t2"), false)), "task_waits");
        assert_eq!(code(a.claim(&id, None, false)), "nothing_ready");
        assert_eq!(code(a.submit(&id, "t1", "x", None)), "not_yours");
        a.post(&id, Some("t1"), "@p1 mind the \u{1b}[31mold clients")
            .unwrap();
        b.submit(&id, "t1", "billing-api", Some(7)).unwrap();
        // t3 shares a file with t1, which is in review; t4 does not.
        a.add(&id, t("api docs", &["src/api/README.md"], &[]), false)
            .unwrap();
        a.add(&id, t("other", &["docs/*.md"], &[]), false).unwrap();
        let s = a.load(&id).unwrap();
        assert_eq!(s.task("t1").unwrap().state, TaskState::Review);
        assert_eq!(s.task("t1").unwrap().pr, Some(7));
        let post = s.feed.iter().find(|p| p.kind == "posted").unwrap();
        assert_eq!(post.text, "@p1 mind the [31mold clients");
        assert_eq!((post.n, &post.to[..]), (6, &["p1".to_string()][..]));
        assert_eq!(s.task("t3").unwrap().waits_for, ["t1"]);
        assert_eq!(s.ready().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["t4"]);
        let s = b.merged(&id, "t1", false).unwrap();
        assert_eq!(
            s.ready().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["t2", "t3", "t4"]
        );
        assert_eq!(s.skipped, 0);
        a.close(&id).unwrap();
        assert_eq!(code(b.claim(&id, None, false)), "swarm_closed");
        assert_eq!(code(b.pick(None)), "no_swarm");
    }

    #[test]
    fn a_quiet_machine_loses_its_task_only_by_force() {
        let f = team(2);
        let (a, b) = (
            Board::open(&f.clones[0]).unwrap(),
            Board::open(&f.clones[1]).unwrap(),
        );
        let id = a.start("g", vec![t("one", &[], &[])], false).unwrap().id;
        let first = a.claim(&id, None, false).unwrap().0.tasks[0].claim.clone();
        b.join(&id).unwrap();
        assert_eq!(code(b.release(&id, "t1", "", false)), "not_yours");
        b.release(&id, "t1", "gone since Friday", true).unwrap();
        let s = b.claim(&id, Some("t1"), false).unwrap().0;
        assert_ne!(s.tasks[0].claim, first);
        // The first machine comes back and finds it is not its any more.
        assert_eq!(code(a.submit(&id, "t1", "late", None)), "not_yours");
        // Leaving gives back what is not finished.
        let s = b.leave(&id).unwrap();
        assert_eq!(s.tasks[0].state, TaskState::Open);
        assert_eq!(code(b.claim(&id, None, false)), "not_joined");
    }

    #[test]
    fn named_agents_mention_each_other() {
        let f = team(2);
        let (mut a, b) = (
            Board::open(&f.clones[0]).unwrap(),
            Board::open(&f.clones[1]).unwrap(),
        );
        let id = a.start("g", vec![t("Fix it", &[], &[])], false).unwrap().id;
        let add = |w: &Board, like: &str, role| w.add_agent(&id, like, role, None, None, None);
        assert_eq!(code(add(&b, "fix", Role::Worker)), "not_joined");
        b.join(&id).unwrap();
        assert_eq!(add(&a, "lead", Role::Coordinator).unwrap().1, "lead");
        assert_eq!(code(add(&b, "boss", Role::Coordinator)), "has_coordinator");
        assert_eq!(add(&a, "fix-1", Role::Worker).unwrap().1, "fix-1");
        assert_eq!(add(&b, "fix-2", Role::Worker).unwrap().1, "fix-2");
        assert_eq!(add(&b, "Verifier!", Role::Verifier).unwrap().1, "verifier");
        assert_eq!(add(&a, "verifier", Role::Verifier).unwrap().1, "verifier-2");
        // A person's name is not free either.
        assert_eq!(add(&a, "p1", Role::Worker).unwrap().1, "p1-2");
        a.agent = Some("fix-1".into());
        let s = a
            .post(
                &id,
                None,
                "@verifier done; @fix, @P1 see x@all.com, not @nobody",
            )
            .unwrap();
        let p = s.feed.last().unwrap();
        assert_eq!(p.agent.as_deref(), Some("fix-1"));
        assert_eq!(p.to, ["verifier", "fix-1", "fix-2", "p1"]);
        assert_eq!(s.agents[1].last_post, Some(p.n));
        // Nobody speaks for another machine's agent, or for a retired one.
        a.agent = Some("fix-2".into());
        assert_eq!(code(a.post(&id, None, "hi @all")), "swarm_refused");
        a.agent = None;
        assert_eq!(code(a.retire_agent(&id, "fix-2")), "no_agent");
        let s = b.retire_agent(&id, "fix-2").unwrap();
        assert_eq!(s.mentions("@fix @all"), ["fix-1", "all"]);
        assert_eq!(s.free_name("fix-2"), "fix-2-2");
    }

    #[test]
    fn proposed_tasks_wait_for_approval() {
        let f = team(1);
        let a = Board::open(&f.clones[0]).unwrap();
        let id = a.start("g", vec![], false).unwrap().id;
        a.add(&id, t("one", &[], &[]), true).unwrap();
        a.add(&id, t("two", &[], &[]), true).unwrap();
        assert_eq!(code(a.claim(&id, None, false)), "nothing_ready");
        assert_eq!(code(a.claim(&id, Some("t1"), false)), "not_approved");
        a.approve(&id, &["t2".into()]).unwrap();
        assert_eq!(a.claim(&id, None, false).unwrap().1, "t2");
        a.approve(&id, &[]).unwrap();
        assert_eq!(a.claim(&id, None, false).unwrap().1, "t1");
    }

    /// Claims from many clones at once: each task goes to exactly one, and
    /// every machine reads the same log.
    #[test]
    fn racing_machines_never_share_a_task() {
        let (people, tasks) = (5, 15);
        let f = team(people);
        let id = Board::open(&f.clones[0])
            .unwrap()
            .start(
                "race",
                (0..tasks).map(|i| t(&format!("n{i}"), &[], &[])).collect(),
                false,
            )
            .unwrap()
            .id;
        let won: Vec<Vec<String>> = std::thread::scope(|sc| {
            let hs: Vec<_> = f
                .clones
                .iter()
                .map(|c| {
                    let id = &id;
                    sc.spawn(move || {
                        let b = Board::open(c).unwrap();
                        b.join(id).unwrap();
                        let mut won = Vec::new();
                        loop {
                            match b.claim(id, None, false) {
                                Ok((_, t)) => won.push(t),
                                Err(e) if e.code() == "nothing_ready" => return won,
                                Err(e) => panic!("{e}"),
                            }
                        }
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let all: Vec<&String> = won.iter().flatten().collect();
        assert_eq!(all.len(), tasks);
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), tasks);
        for (i, c) in f.clones.iter().enumerate() {
            let b = Board::open(c).unwrap();
            let s = b.load(&id).unwrap();
            assert_eq!(s.skipped, 0, "no claim was written on a taken task");
            assert_eq!(s.events, 1 + tasks + (people - 1) + tasks);
            let mine: BTreeSet<_> = s
                .tasks
                .iter()
                .filter(|t| b.mine(t))
                .map(|t| &t.id)
                .collect();
            assert_eq!(mine, won[i].iter().collect());
        }
    }

    #[test]
    fn a_rewritten_or_hostile_log_does_no_harm() {
        let f = team(2);
        let (a, b) = (
            Board::open(&f.clones[0]).unwrap(),
            Board::open(&f.clones[1]).unwrap(),
        );
        let id = a.start("g", vec![t("one", &[], &[])], false).unwrap().id;
        b.join(&id).unwrap();
        a.claim(&id, Some("t1"), false).unwrap();
        let r = format!("{REF_PREFIX}{id}");
        b.load(&id).unwrap();
        // Pushed past the rules: a claim on a taken task, a merge of a task
        // that is not there, and noise.
        let tip = git(&f.origin, &["rev-parse", &r]);
        let bad = b
            .commit(
                Some(&tip),
                &[
                    b.event(Kind::Claimed { task: "t1".into() }),
                    b.event(Kind::Merged { task: "t9".into() }),
                ],
            )
            .unwrap();
        let tree = git(&f.clones[1], &["rev-parse", &format!("{bad}^{{tree}}")]);
        let noise = git(
            &f.clones[1],
            &[
                "-c",
                "user.name=x",
                "-c",
                "user.email=x@x",
                "commit-tree",
                &tree,
                "-p",
                &bad,
                "-m",
                "hi",
            ],
        );
        git(
            &f.clones[1],
            &["push", "-q", "origin", &format!("{noise}:{r}")],
        );
        let s = a.load(&id).unwrap();
        assert_eq!(s.skipped, 3);
        assert_eq!(s.tasks[0].owner.as_ref().unwrap().id, a.me.id);
        // The swarm still works.
        a.submit(&id, "t1", "b", None).unwrap();
        // Somebody cuts the log: refused, and our copy stays.
        git(&f.origin, &["update-ref", &r, &tip]);
        assert_eq!(code(a.load(&id)), "swarm_rewritten");
        assert_eq!(code(a.load(&id)), "swarm_rewritten");
        assert_eq!(a.list(true).unwrap()[0].tasks[0].state, TaskState::Review);
        assert_eq!(code(a.load("../../heads/main")), "no_swarm");
        assert_eq!(code(a.load("swffffff")), "no_swarm");
    }

    #[test]
    fn a_remote_that_refuses_writes_says_so() {
        let f = team(1);
        let a = Board::open(&f.clones[0]).unwrap();
        let id = a.start("g", vec![], false).unwrap().id;
        let hook = f.origin.join("hooks").join("pre-receive");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\necho nope >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(code(a.post(&id, None, "x")), "remote_failed");
        assert_eq!(a.load(&id).unwrap().events, 1);
    }

    #[test]
    fn overlapping_files() {
        for (a, b, want) in [
            ("src/api", "src/api/x.rs", true),
            ("src/api", "src/api2", false),
            ("src/*.rs", "src/a.rs", true),
            ("src/*.rs", "src/sub/a.rs", false),
            ("src/**/*.rs", "src/sub/a.rs", true),
            ("src/*", "src/sub/a.rs", true),
            ("src/*.rs", "src", true),
            ("src/*.rs", "docs/*.md", false),
            ("**/*.md", "docs/a.md", true),
            ("a.txt", "a.txt", true),
            ("src/[", "src/x", true),
        ] {
            assert_eq!(may_overlap(a, b), want, "{a} {b}");
            assert_eq!(may_overlap(b, a), want, "{b} {a}");
        }
        assert_eq!(file_pattern("./src//api/**"), Some("src/api".into()));
        assert_eq!(file_pattern("../x"), None);
        assert_eq!(file_pattern("/etc"), None);
    }

    #[test]
    fn bad_input_is_refused() {
        let f = team(1);
        let a = Board::open(&f.clones[0]).unwrap();
        assert_eq!(code(a.start("  ", vec![], false)), "goal_required");
        assert_eq!(
            code(a.start("g", vec![t("x", &[], &["t1"])], false)),
            "no_task"
        );
        let id = a.start("g", vec![], false).unwrap().id;
        assert_eq!(code(a.add(&id, t("", &[], &[]), false)), "title_required");
        assert_eq!(code(a.add(&id, t("x", &["../y"], &[]), false)), "bad_file");
        assert_eq!(
            code(a.add(&id, t(&"x".repeat(201), &[], &[]), false)),
            "too_long"
        );
        assert_eq!(code(a.release(&id, "t1", "", false)), "no_task");
        a.start("h", vec![], false).unwrap();
        assert_eq!(code(a.pick(None)), "which_swarm");
    }
}
