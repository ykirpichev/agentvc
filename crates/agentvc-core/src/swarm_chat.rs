//! A messenger channel as a window on a swarm: what is posted on the board
//! shows up there, and what people answer there goes on the board.
//!
//! The board stays the only truth. The channel holds copies for people who
//! are on a phone or do not have agentvc; nobody claims, approves or runs
//! anything from it.
//!
//! Which channel, and up to which post it is served, is kept beside the log
//! ([`ChatState`]), so one machine with the messenger's token serves the
//! whole team. Several may have it: the one that sent last goes on, and
//! another steps in when posts stay behind for a minute. Whoever sends first
//! writes that down, which only one can win.
//!
//! What comes back from the channel is text from somebody who may not even
//! have access to the code. It goes on the board under their id there, never
//! as the machine that carried it, so it reaches an agent only when the
//! agent's person passes it on or trusts that id. Only what is meant for the
//! swarm is taken: replies to its posts, and messages that name the bot or
//! somebody on the board. The rest of the channel stays where it is.
//!
//! [`Messenger`] is all that is particular to one: [`crate::slack`].

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::filelock;
use crate::slack::{self, Slack};
use crate::space::now;
use crate::swarm::{handle, Board, ChatState, Member, Post, Swarm};
use crate::swarm_run::{self, Did};

/// How long posts wait for the machine that sent the last ones.
const OVERDUE: i64 = 60;
/// A machine that started to send and did not say it is done has died.
const DEAD: i64 = 180;
/// Messages at once, and for how long at most: well under [`DEAD`].
const BATCH: usize = 20;
const BATCH_FOR: Duration = Duration::from_secs(60);

/// What the board knows a message by.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tag {
    pub swarm: String,
    pub n: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// A message a person wrote.
#[derive(Clone, Debug)]
pub struct Incoming {
    /// The message and its writer, by ids no other messenger gives.
    pub id: String,
    pub by: String,
    pub name: String,
    pub at: i64,
    pub text: String,
    /// It mentions the bot.
    pub to_bot: bool,
    /// It answers this post of ours.
    pub reply_to: Option<Tag>,
}

#[derive(Default)]
pub struct Recent {
    /// Posts of the board that are there.
    pub posted: Vec<Tag>,
    pub messages: Vec<Incoming>,
}

pub trait Messenger {
    /// Post `text` as `who`, marked with `tag`.
    fn post(&mut self, channel: &str, who: &str, text: &str, tag: &Tag) -> Result<()>;
    /// The latest messages after `since`, oldest first.
    fn recent(&mut self, channel: &str, since: i64) -> Result<Recent>;
}

fn chat_err(code: &'static str, message: impl Into<String>, details: Value) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: (!details.is_null()).then_some(details),
    }
}

// ---- what goes out --------------------------------------------------------------

struct Out {
    tag: Tag,
    who: String,
    text: String,
}

/// What the channel is told after post `sent`. Claims, joins and approvals
/// are left out: they are on the page, and a channel that tells everything
/// is one nobody reads.
fn news(s: &Swarm, web: Option<&str>, sent: usize) -> Vec<Out> {
    let mut out: Vec<Out> = Vec::new();
    let mut proposed: Vec<&Post> = Vec::new();
    let flush = |proposed: &mut Vec<&Post>, out: &mut Vec<Out>| {
        let Some(last) = proposed.last() else {
            return;
        };
        let titles: Vec<String> = proposed
            .iter()
            .map(|p| format!("• {}", p.text.trim_start_matches("proposed ")))
            .collect();
        out.push(Out {
            tag: tag(s, last, None),
            who: who(last),
            text: format!(
                "proposes, for somebody to approve in agentvc:\n{}",
                titles.join("\n")
            ),
        });
        proposed.clear();
    };
    for p in s.feed.iter().filter(|p| p.n > sent) {
        let one = p.kind == "task_added" && p.text.starts_with("proposed ");
        if !one || proposed.first().is_some_and(|f| who(f) != who(p)) {
            flush(&mut proposed, &mut out);
        }
        if one {
            proposed.push(p);
            continue;
        }
        let text = match p.kind.as_str() {
            // It came from there.
            "posted" if p.via.is_some() => continue,
            "posted" => match &p.task {
                Some(t) => format!("[{t}] {}", p.text),
                None => p.text.clone(),
            },
            "submitted" => {
                let pr = p.task.as_ref().and_then(|t| s.task(t).ok()?.pr);
                match (web, pr) {
                    (Some(w), Some(pr)) => format!("{}\n{w}/pull/{pr}", titled(s, p)),
                    _ => titled(s, p),
                }
            }
            "merged" | "dropped" | "released" => titled(s, p),
            "closed" => p.text.clone(),
            _ => continue,
        };
        out.push(Out {
            tag: tag(s, p, p.agent.clone()),
            who: who(p),
            text,
        });
    }
    flush(&mut proposed, &mut out);
    out
}

fn titled(s: &Swarm, p: &Post) -> String {
    match p.task.as_ref().and_then(|t| s.task(t).ok()) {
        Some(t) => format!("{} ({})", p.text, t.title),
        None => p.text.clone(),
    }
}

fn tag(s: &Swarm, p: &Post, agent: Option<String>) -> Tag {
    Tag {
        swarm: s.id.clone(),
        n: p.n,
        agent,
        task: p.task.clone(),
    }
}

fn who(p: &Post) -> String {
    match &p.agent {
        Some(a) => format!("{a} ({}'s agent)", handle(&p.by)),
        None => handle(&p.by).to_string(),
    }
}

// ---- a round --------------------------------------------------------------------

/// Serves the channels of this clone's swarms. Kept between rounds, so that
/// names and threads are not asked for again.
#[derive(Default)]
pub struct Chat {
    slack: HashMap<String, Slack>,
}

impl Chat {
    /// One round for every swarm with a channel this machine has the token
    /// for. Off the network when there is none.
    pub fn round(&mut self, cwd: &Path) -> Result<Vec<Did>> {
        let b = match Board::open(cwd) {
            Err(e) if e.code() == "no_remote" => return Ok(Vec::new()),
            b => b?,
        };
        let mut did = Vec::new();
        let mut failed = None;
        for id in b.known()? {
            let Some((_, c)) = b.chat(&id)?.filter(|(_, c)| !c.off && c.app == "slack") else {
                continue;
            };
            let Some(token) = slack::token(&c.team) else {
                continue;
            };
            let s = b.last_seen(&id)?;
            if s.closed && c.sent >= s.feed.last().map_or(0, |p| p.n) {
                continue;
            }
            // One daemon of this person is enough, whichever clone it is for.
            let Some(home) = crate::checkouts::home() else {
                continue;
            };
            let lock = home.join("slack").join(format!("{id}.lock"));
            let Ok(_l) = filelock::acquire(&lock, Duration::ZERO, Duration::from_millis(20))?
            else {
                continue;
            };
            let slack = self
                .slack
                .entry(c.team.clone())
                .or_insert_with(|| Slack::new(token));
            let r = (|| {
                if !swarm_run::has_rounds(cwd, &id) {
                    b.load(&id)?;
                }
                serve(&b, &id, slack, Duration::from_millis(1100))
            })();
            match r {
                Ok(mut d) => {
                    swarm_run::chat_error(cwd, &id, None)?;
                    did.append(&mut d);
                }
                Err(e) => {
                    // A new token may be there the next time.
                    self.slack.remove(&c.team);
                    swarm_run::chat_error(cwd, &id, Some(e.to_string()))?;
                    failed.get_or_insert(e);
                }
            }
        }
        match failed {
            Some(e) if did.is_empty() => Err(e),
            _ => Ok(did),
        }
    }
}

/// Bring the board and the channel of `id` together, as last fetched.
/// `pace` is the time between two messages.
pub fn serve(b: &Board, id: &str, m: &mut dyn Messenger, pace: Duration) -> Result<Vec<Did>> {
    let mut did = Vec::new();
    let Some((tip, c)) = b.chat(id)?.filter(|(_, c)| !c.off) else {
        return Ok(did);
    };
    let recent = m.recent(&c.channel, c.since)?;
    let mut s = b.last_seen(id)?;
    if !s.closed {
        for i in &recent.messages {
            let Some((task, text)) = for_board(&s, &c, i) else {
                continue;
            };
            let who = Member {
                id: i.by.clone(),
                name: i.name.clone(),
            };
            if b.carry_over(id, &who, &i.id, i.at, task.as_deref(), &text)? {
                did.push(Did {
                    swarm: id.into(),
                    task,
                    text: format!("{} wrote in the channel", i.name),
                });
            }
        }
        s = b.last_seen(id)?;
    }

    let web = b.web();
    let out = news(&s, web.as_deref(), c.sent);
    if out.is_empty() {
        return Ok(did);
    }
    let age = now() - c.at;
    if c.sending && c.by != b.me.id && age < DEAD {
        return Ok(did);
    }
    let waited = s
        .feed
        .iter()
        .find(|p| p.n >= out[0].tag.n)
        .map_or(0, |p| now() - p.at);
    if c.by != b.me.id && waited < OVERDUE {
        return Ok(did);
    }
    // Ours from here on, or somebody else's.
    let mut mine = ChatState {
        by: b.me.id.clone(),
        at: now(),
        sending: true,
        ..c.clone()
    };
    if !b.set_chat(id, Some(&tip), &mine)? {
        return Ok(did);
    }
    // Whoever had it before may have sent some of these.
    let there = |n: usize| recent.posted.iter().any(|t| t.swarm == id && t.n == n);
    let start = Instant::now();
    let mut failed = None;
    let mut sent = 0;
    let all = out.len();
    for o in &out {
        if !there(o.tag.n) {
            if sent == BATCH || start.elapsed() > BATCH_FOR {
                break;
            }
            if sent > 0 {
                std::thread::sleep(pace);
            }
            if let Err(e) = m.post(&c.channel, &o.who, &o.text, &o.tag) {
                failed = Some(e);
                break;
            }
            sent += 1;
        }
        mine.sent = o.tag.n;
    }
    if failed.is_none() && mine.sent == out[all - 1].tag.n {
        mine.sent = s.feed.last().map_or(mine.sent, |p| p.n);
    }
    mine.sending = false;
    let tip = b.chat(id)?.map(|(t, _)| t);
    // Lost only when somebody took this machine for dead, or disconnected.
    b.set_chat(id, tip.as_deref(), &mine)?;
    if sent > 0 {
        did.push(Did {
            swarm: id.into(),
            task: None,
            text: format!("sent {sent} to the channel"),
        });
    }
    failed.map_or(Ok(did), Err)
}

/// What `i` is on the board: the task it is about and its text. `None` when
/// it is not for the swarm, or there already.
fn for_board(s: &Swarm, c: &ChatState, i: &Incoming) -> Option<(Option<String>, String)> {
    if i.at < c.since || s.feed.iter().any(|p| p.via.as_deref() == Some(&i.id)) {
        return None;
    }
    let named = s.mentions(&i.text);
    match &i.reply_to {
        Some(t) if t.swarm != s.id => None,
        Some(t) => {
            let text = match &t.agent {
                // An answer is for whom it answers, unless it says otherwise.
                Some(a) if named.is_empty() => format!("@{a} {}", i.text),
                _ => i.text.clone(),
            };
            Some((t.task.clone(), text))
        }
        None => (i.to_bot || named.iter().any(|n| n != "all")).then(|| (None, i.text.clone())),
    }
}

// ---- what the person does -------------------------------------------------------

/// Show `id` in Slack's `channel`. `token` is needed once per machine and
/// workspace.
pub fn connect(
    b: &Board,
    cwd: &Path,
    id: &str,
    channel: &str,
    token: &str,
    public: bool,
) -> Result<ChatState> {
    let plain = channel.len() > 1
        && channel.starts_with(['C', 'G'])
        && channel
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    if !plain {
        return Err(chat_err(
            "bad_channel",
            format!("{channel} is not a channel's id; it is at the end of the channel's link and looks like C0123ABCD"),
            json!({ "channel": channel }),
        ));
    }
    if !public {
        b.check_private()?;
    }
    let s = b.join(id)?;
    if s.closed {
        return Err(chat_err(
            "swarm_closed",
            format!("swarm {id} is closed"),
            json!({ "swarm": id }),
        ));
    }
    let mut slack = Slack::new(token.trim().to_string());
    let team = slack.team()?;
    // Says in the channel what it is, and finds out whether that works.
    slack.recent(channel, now())?;
    slack.say(
        channel,
        &format!(
            "This channel shows the swarm \"{}\" ({id}). Reply to a post here, or write @ and a name from it, and it goes on the swarm's board, which everyone with access to the repository can read.",
            s.goal.lines().next().unwrap_or_default(),
        ),
    )?;
    slack::keep_token(&team.id, token)?;
    let new = ChatState {
        app: "slack".into(),
        team: team.id,
        team_name: team.name,
        channel: channel.into(),
        since: now(),
        // What was before is on the board; nobody needs it all again.
        sent: s.feed.last().map_or(0, |p| p.n),
        by: b.me.id.clone(),
        at: now(),
        sending: false,
        off: false,
    };
    replace(b, id, |_| Some(new.clone()))?;
    swarm_run::chat_error(cwd, id, None)?;
    Ok(new)
}

/// Show `id` nowhere any more. False when it was not.
pub fn disconnect(b: &Board, id: &str) -> Result<bool> {
    b.load(id)?;
    replace(b, id, |c| {
        c.filter(|c| !c.off).map(|c| ChatState { off: true, ..c })
    })
}

fn replace(
    b: &Board,
    id: &str,
    f: impl Fn(Option<ChatState>) -> Option<ChatState>,
) -> Result<bool> {
    for _ in 0..5 {
        let was = b.chat(id)?;
        let tip = was.as_ref().map(|(t, _)| t.clone());
        let Some(new) = f(was.map(|(_, c)| c)) else {
            return Ok(false);
        };
        if b.set_chat(id, tip.as_deref(), &new)? {
            return Ok(true);
        }
    }
    Err(chat_err(
        "swarm_busy",
        format!("others kept writing to swarm {id}; try again"),
        json!({ "swarm": id }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{NewTask, Role};
    use std::process::Command;

    /// A channel in memory. Breaks off after `fails` messages, if set.
    #[derive(Default)]
    struct Fake {
        got: Vec<(String, String, Tag)>,
        people: Vec<Incoming>,
        fails: Option<usize>,
    }

    impl Messenger for Fake {
        fn post(&mut self, _: &str, who: &str, text: &str, tag: &Tag) -> Result<()> {
            if self.fails.is_some_and(|n| self.got.len() >= n) {
                return Err(chat_err("slack_busy", "slow down", Value::Null));
            }
            self.got.push((who.into(), text.into(), tag.clone()));
            Ok(())
        }
        fn recent(&mut self, _: &str, _: i64) -> Result<Recent> {
            Ok(Recent {
                posted: self.got.iter().map(|g| g.2.clone()).collect(),
                messages: self.people.clone(),
            })
        }
    }

    impl Fake {
        fn says(&mut self, text: &str, reply_to: Option<Tag>) {
            self.people.push(Incoming {
                id: format!("slack:C1:{}", self.people.len()),
                by: "slack:U1".into(),
                name: "Cleo on Slack".into(),
                at: now(),
                text: text.into(),
                to_bot: false,
                reply_to,
            });
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(dir).args(args).status();
        assert!(ok.unwrap().success(), "git {args:?}");
    }

    struct Two {
        _tmp: crate::testutil::TestDir,
        a: Board,
        b: Board,
        id: String,
        dir: std::path::PathBuf,
    }

    /// A swarm of Ana and Ben, shown in a channel that Ana served last.
    fn two() -> Two {
        let tmp = crate::testutil::tempdir();
        let root = tmp.path().to_path_buf();
        git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let open = |n: &str, id: &str| {
            git(&root, &["clone", "-q", "origin.git", n]);
            git(&root.join(n), &["config", "user.name", n]);
            let mut b = Board::open(&root.join(n)).unwrap();
            // Both run as the same user here.
            b.me.id = id.into();
            b
        };
        let (a, b) = (open("ana", "maaaaaaaa"), open("ben", "mbbbbbbbb"));
        let task = NewTask {
            title: "Write the docs".into(),
            ..Default::default()
        };
        let id = a.start("Goal", vec![task], false).unwrap().id;
        let s = b.join(&id).unwrap();
        a.load(&id).unwrap();
        let c = ChatState {
            app: "slack".into(),
            team: "T1".into(),
            team_name: "Team".into(),
            channel: "C1".into(),
            since: now() - 10,
            sent: s.feed.last().unwrap().n,
            by: a.me.id.clone(),
            at: now(),
            sending: false,
            off: false,
        };
        assert!(a.set_chat(&id, None, &c).unwrap());
        let dir = root.join("ana");
        b.load(&id).unwrap();
        Two {
            _tmp: tmp,
            a,
            b,
            id,
            dir,
        }
    }

    impl Two {
        fn round(&self, b: &Board, m: &mut Fake) -> Result<Vec<Did>> {
            b.load(&self.id).unwrap();
            serve(b, &self.id, m, Duration::ZERO)
        }
        fn texts(&self, m: &Fake) -> Vec<String> {
            m.got.iter().map(|g| format!("{}: {}", g.0, g.1)).collect()
        }
    }

    #[test]
    fn one_machine_serves_everyone() {
        let t = two();
        let mut m = Fake::default();
        assert!(t.round(&t.a, &mut m).unwrap().is_empty());
        t.b.post(&t.id, None, "hello from ben").unwrap();
        t.a.post(&t.id, Some("t1"), "hello from ana").unwrap();
        // Ben's machine has the token too, but Ana's is at it.
        t.round(&t.b, &mut m).unwrap();
        assert!(m.got.is_empty());
        t.round(&t.a, &mut m).unwrap();
        t.round(&t.a, &mut m).unwrap();
        t.round(&t.b, &mut m).unwrap();
        assert_eq!(
            t.texts(&m),
            ["ben: hello from ben", "ana: [t1] hello from ana"]
        );
    }

    #[test]
    fn another_machine_steps_in_and_repeats_nothing() {
        let t = two();
        let mut m = Fake {
            fails: Some(1),
            ..Default::default()
        };
        t.a.post(&t.id, None, "one").unwrap();
        t.a.post(&t.id, None, "two").unwrap();
        assert!(t.round(&t.a, &mut m).is_err());
        assert_eq!(m.got.len(), 1);
        // Ana's machine dies in the middle of the next try, having said
        // neither what it sent nor that it stopped.
        let first = m.got[0].2.n;
        let set = |at: i64| {
            t.a.load(&t.id).unwrap();
            let (tip, c) = t.a.chat(&t.id).unwrap().unwrap();
            let c = ChatState {
                sending: true,
                sent: first - 1,
                at,
                ..c
            };
            assert!(t.a.set_chat(&t.id, Some(&tip), &c).unwrap());
        };
        set(now());
        m.fails = None;
        t.round(&t.b, &mut m).unwrap();
        assert_eq!(m.got.len(), 1, "it may still be at it");
        set(now() - DEAD - 1);
        t.round(&t.b, &mut m).unwrap();
        assert_eq!(m.got.len(), 1, "the posts are not old enough yet");
        // As if a minute had passed.
        t.b.load(&t.id).unwrap();
        let (tip, c) = t.b.chat(&t.id).unwrap().unwrap();
        let c = ChatState {
            by: t.b.me.id.clone(),
            ..c
        };
        assert!(t.b.set_chat(&t.id, Some(&tip), &c).unwrap());
        t.round(&t.b, &mut m).unwrap();
        assert_eq!(t.texts(&m), ["ana: one", "ana: two"]);
    }

    #[test]
    fn only_one_machine_wins_the_channel() {
        let t = two();
        let (tip, c) = t.b.chat(&t.id).unwrap().unwrap();
        assert!(t.a.set_chat(&t.id, Some(&tip), &c).unwrap());
        assert!(!t.b.set_chat(&t.id, Some(&tip), &c).unwrap());
    }

    #[test]
    fn answers_go_on_the_board_once_and_wait_for_an_ok() {
        let t = two();
        let mut m = Fake::default();
        t.a.add_agent(&t.id, "docs", Role::Worker, Some("t1"), None, None)
            .unwrap();
        let mut docs = Board::open(&t.dir).unwrap();
        docs.me.id = t.a.me.id.clone();
        docs.agent = Some("docs".into());
        docs.post(&t.id, Some("t1"), "@ana which format?").unwrap();
        t.round(&t.a, &mut m).unwrap();
        assert_eq!(t.texts(&m), ["docs (ana's agent): [t1] @ana which format?"]);
        let question = m.got[0].2.clone();
        m.says("Markdown", Some(question.clone()));
        m.says("lunch?", None);
        m.says("@all lunch?", None);
        m.says("@docs and keep it short", None);
        m.says(
            "elsewhere",
            Some(Tag {
                swarm: "sw0".into(),
                ..question
            }),
        );
        // Both machines see all of it.
        t.round(&t.a, &mut m).unwrap();
        t.round(&t.b, &mut m).unwrap();
        let s = t.a.load(&t.id).unwrap();
        let from: Vec<&Post> = s.feed.iter().filter(|p| p.via.is_some()).collect();
        assert_eq!(from.len(), 2);
        assert_eq!(from[0].text, "@docs Markdown");
        assert_eq!(from[0].task.as_deref(), Some("t1"));
        assert_eq!(from[0].to, ["docs"]);
        // Not the machine that carried it: nothing here trusts it by itself.
        assert_eq!(from[0].member, "slack:U1");
        assert_eq!(from[1].text, "@docs and keep it short");
        // What came from there is not sent back.
        assert_eq!(m.got.len(), 1);
        // A name can be taken by anybody there, so only the id counts.
        assert!(swarm_run::trust(&t.dir, &s, "Cleo on Slack", true).is_err());
        assert_eq!(
            swarm_run::trust(&t.dir, &s, "slack:U1", true).unwrap(),
            ["slack:U1"]
        );
    }

    #[test]
    fn the_channel_hears_what_matters() {
        let t = two();
        let mut m = Fake::default();
        for title in ["One", "Two"] {
            let new = NewTask {
                title: title.into(),
                ..Default::default()
            };
            t.a.add(&t.id, new, true).unwrap();
        }
        t.a.claim(&t.id, Some("t1"), false).unwrap();
        t.a.submit(&t.id, "t1", "docs", Some(7)).unwrap();
        t.round(&t.a, &mut m).unwrap();
        let got = t.texts(&m);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got[0].ends_with("agentvc:\n• t2: One\n• t3: Two"),
            "{got:?}"
        );
        assert!(got[1].contains("PR #7 (Write the docs)"), "{got:?}");
        // Disconnected: nothing goes there any more.
        assert!(disconnect(&t.b, &t.id).unwrap());
        assert!(!disconnect(&t.b, &t.id).unwrap());
        t.a.post(&t.id, None, "later").unwrap();
        t.round(&t.a, &mut m).unwrap();
        assert_eq!(m.got.len(), 2);
    }
}
