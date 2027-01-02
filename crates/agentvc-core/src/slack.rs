//! Slack, as the window a team has on a swarm: the few calls
//! [`crate::swarm_chat`] needs, with a bot token of an app the team made for
//! itself ([`MANIFEST`]).
//!
//! The channel is read by asking, not by events: every machine that has the
//! token sees every message, a machine that was asleep finds what it missed,
//! and there is one secret instead of two. Slack allows an app made for one's
//! own workspace 50 such calls a minute.
//!
//! The token stays on the machine (`$AGENTVC_HOME/slack/<team>`, or
//! `$AGENTVC_SLACK_TOKEN`), never in git or on the board.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use crate::checkouts::home;
use crate::error::{Error, IoContext, Result};
use crate::swarm_chat::{Incoming, Messenger, Recent, Tag};

pub const TOKEN_ENV: &str = "AGENTVC_SLACK_TOKEN";
/// Another address for Slack's API, for tests.
pub const API_ENV: &str = "AGENTVC_SLACK_API";
const DEFAULT_API: &str = "https://slack.com/api";
/// What a post of ours is marked with, for programs only.
const EVENT_TYPE: &str = "agentvc_post";
/// How many messages back replies are looked for.
const LOOK_BACK: usize = 100;

/// Makes the app: api.slack.com/apps, Create New App, From a manifest.
pub const MANIFEST: &str = r#"{
  "display_information": {
    "name": "agentvc",
    "description": "Shows what our agents work on and passes on what you answer"
  },
  "features": {
    "bot_user": { "display_name": "agentvc", "always_online": false }
  },
  "oauth_config": {
    "scopes": {
      "bot": [
        "chat:write",
        "chat:write.customize",
        "channels:history",
        "groups:history",
        "users:read"
      ]
    }
  },
  "settings": {
    "org_deploy_enabled": false,
    "socket_mode_enabled": false,
    "token_rotation_enabled": false
  }
}
"#;

fn slack_err(code: &'static str, message: impl Into<String>, details: Value) -> Error {
    Error::Stack {
        code,
        message: message.into(),
        details: (!details.is_null()).then_some(details),
    }
}

// ---- the token ----------------------------------------------------------------

fn token_file(team: &str) -> Option<PathBuf> {
    // `team` can come from the board, which others write.
    let plain = !team.is_empty() && team.chars().all(|c| c.is_ascii_alphanumeric());
    plain.then(|| Some(home()?.join("slack").join(team)))?
}

/// This machine's token for workspace `team`.
pub fn token(team: &str) -> Option<String> {
    let kept = token_file(team).and_then(|p| std::fs::read_to_string(p).ok());
    kept.or_else(|| std::env::var(TOKEN_ENV).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Keep `token` for `team`, readable by this user only.
pub fn keep_token(team: &str, token: &str) -> Result<()> {
    use std::io::Write;
    let p = token_file(team).ok_or_else(|| {
        slack_err(
            "slack_failed",
            "there is no place to keep the token",
            Value::Null,
        )
    })?;
    let dir = p.parent().expect("has a folder");
    std::fs::create_dir_all(dir).at(dir)?;
    // A new file, so that it never existed with wider permissions.
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp).at(&tmp)?;
    f.write_all(token.trim().as_bytes()).at(&tmp)?;
    drop(f);
    std::fs::rename(&tmp, &p).at(&p)
}

/// Forget it; true when there was one.
pub fn forget_token(team: &str) -> bool {
    token_file(team).is_some_and(|p| std::fs::remove_file(p).is_ok())
}

// ---- the calls ----------------------------------------------------------------

/// The workspace a token is for, and the bot it speaks as.
#[derive(Clone, Debug)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub bot: String,
}

pub struct Slack {
    base: String,
    token: String,
    agent: ureq::Agent,
    bot: Option<String>,
    /// Display names by user id.
    names: HashMap<String, String>,
    /// Threads read before: the last reply there was then.
    threads: HashMap<String, (String, Vec<Incoming>)>,
}

impl Slack {
    pub fn new(token: String) -> Slack {
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)));
        if let Some(roots) = crate::github::roots_from_env() {
            config = config.tls_config(ureq::tls::TlsConfig::builder().root_certs(roots).build());
        }
        let base = std::env::var(API_ENV).ok().filter(|s| !s.is_empty());
        Slack {
            base: base.unwrap_or_else(|| DEFAULT_API.into()),
            token,
            agent: config.build().into(),
            bot: None,
            names: HashMap::new(),
            threads: HashMap::new(),
        }
    }

    fn call(&self, method: &str, args: &[(&str, &str)], body: Option<Value>) -> Result<Value> {
        let url = format!("{}/{method}", self.base);
        let auth = format!("Bearer {}", self.token);
        let net = |e: ureq::Error| {
            slack_err(
                "slack_unreachable",
                format!("Slack did not answer {method}: {e}"),
                Value::Null,
            )
        };
        let mut resp = match body {
            Some(b) => self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Content-Type", "application/json; charset=utf-8")
                .send(b.to_string()),
            None => self
                .agent
                .get(&url)
                .query_pairs(args.iter().copied())
                .header("Authorization", &auth)
                .call(),
        }
        .map_err(net)?;
        let status = resp.status().as_u16();
        let wait = resp.headers().get("retry-after");
        let wait = wait.and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        let text = resp.body_mut().read_to_string().map_err(net)?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if v["ok"] == true {
            return Ok(v);
        }
        let why = v["error"].as_str().unwrap_or("no answer");
        if status == 429 || why == "ratelimited" {
            return Err(slack_err(
                "slack_busy",
                "Slack asks to slow down",
                json!({ "retry_after": wait }),
            ));
        }
        let hint = match why {
            "not_in_channel" | "channel_not_found" => {
                ": invite the bot to the channel (`/invite @agentvc` there), and name the channel by its id"
            }
            "missing_scope" => ": make the app from the manifest of `agentvc swarm slack setup` and install it again",
            "invalid_auth" | "not_authed" | "token_revoked" | "token_expired"
            | "account_inactive" => {
                return Err(slack_err(
                    "slack_token",
                    format!("Slack does not take this token ({why})"),
                    json!({ "error": why }),
                ))
            }
            _ => "",
        };
        Err(slack_err(
            "slack_failed",
            format!("Slack refused {method}: {why}{hint}"),
            json!({ "method": method, "error": why, "needed": v["needed"], "status": status }),
        ))
    }

    pub fn team(&mut self) -> Result<Team> {
        let v = self.call("auth.test", &[], Some(json!({})))?;
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        self.bot = Some(text("user_id"));
        Ok(Team {
            id: text("team_id"),
            name: text("team"),
            bot: text("user_id"),
        })
    }

    /// Post a line of our own that belongs to no post on the board.
    pub fn say(&self, channel: &str, text: &str) -> Result<()> {
        let body = json!({ "channel": channel, "text": escape(text), "unfurl_links": false });
        self.call("chat.postMessage", &[], Some(body)).map(drop)
    }

    fn name(&mut self, user: &str) -> String {
        if let Some(n) = self.names.get(user) {
            return n.clone();
        }
        let Ok(v) = self.call("users.info", &[("user", user)], None) else {
            // Nice to have; asked again with the next message.
            return user.to_string();
        };
        let p = &v["user"]["profile"];
        let name = [&p["display_name"], &p["real_name"], &v["user"]["name"]]
            .iter()
            .filter_map(|n| n.as_str())
            .find(|n| !n.is_empty())
            .unwrap_or(user)
            .to_string();
        self.names.insert(user.to_string(), name.clone());
        name
    }

    /// A message a person wrote, or `None` for everything else.
    fn incoming(&mut self, m: &Value, channel: &str, to: Option<&Tag>) -> Option<Incoming> {
        let subtype = m["subtype"].as_str().unwrap_or_default();
        if !matches!(subtype, "" | "thread_broadcast" | "file_share") || !m["bot_id"].is_null() {
            return None;
        }
        let (user, ts) = (m["user"].as_str()?, m["ts"].as_str()?);
        let raw = m["text"].as_str()?;
        let bot = self.bot.clone().unwrap_or_default();
        let to_bot = !bot.is_empty() && raw.contains(&format!("<@{bot}>"));
        Some(Incoming {
            id: format!("slack:{channel}:{ts}"),
            by: format!("slack:{user}"),
            name: format!("{} on Slack", self.name(user)),
            at: seconds(ts),
            text: self.plain(raw, &bot),
            to_bot,
            reply_to: to.cloned(),
        })
    }

    /// Slack's markup as the text a person sees.
    fn plain(&mut self, raw: &str, bot: &str) -> String {
        let mut out = String::new();
        let mut rest = raw;
        while let Some(i) = rest.find('<') {
            out += &rest[..i];
            let Some(len) = rest[i..].find('>') else {
                rest = &rest[i..];
                break;
            };
            let inner = &rest[i + 1..i + len];
            let (what, label) = match inner.split_once('|') {
                Some((w, l)) => (w, Some(l)),
                None => (inner, None),
            };
            if let Some(u) = what.strip_prefix('@') {
                if u != bot {
                    out += &format!("@{}", self.name(u));
                }
            } else if let Some(c) = what.strip_prefix('#') {
                out += &format!("#{}", label.unwrap_or(c));
            } else if let Some(c) = what.strip_prefix('!') {
                out += label.unwrap_or(c);
            } else {
                match label {
                    Some(l) if !what.ends_with(l) => out += &format!("{l} ({what})"),
                    _ => out += what,
                }
            }
            rest = &rest[i + len + 1..];
        }
        out += rest;
        out.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
            .trim()
            .to_string()
    }
}

/// Text that is only text: no links, channels or people it could call up.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn seconds(ts: &str) -> i64 {
    ts.split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// The board's mark on a message this app posted.
fn tag(m: &Value, bot: &str) -> Option<Tag> {
    // Another app may write any metadata it likes.
    if m["user"].as_str() != Some(bot) || m["metadata"]["event_type"] != EVENT_TYPE {
        return None;
    }
    serde_json::from_value(m["metadata"]["event_payload"].clone()).ok()
}

impl Messenger for Slack {
    fn post(&mut self, channel: &str, who: &str, text: &str, tag: &Tag) -> Result<()> {
        let body = json!({
            "channel": channel,
            "username": who,
            "icon_emoji": if tag.agent.is_some() { ":robot_face:" } else { ":bust_in_silhouette:" },
            "text": escape(text),
            "unfurl_links": false,
            "unfurl_media": false,
            "metadata": { "event_type": EVENT_TYPE, "event_payload": tag },
        });
        self.call("chat.postMessage", &[], Some(body)).map(drop)
    }

    fn recent(&mut self, channel: &str, since: i64) -> Result<Recent> {
        if self.bot.is_none() {
            self.team()?;
        }
        let bot = self.bot.clone().unwrap_or_default();
        let (limit, oldest) = (LOOK_BACK.to_string(), since.to_string());
        let v = self.call(
            "conversations.history",
            &[
                ("channel", channel),
                ("limit", &limit),
                ("oldest", &oldest),
                ("include_all_metadata", "true"),
            ],
            None,
        )?;
        let mut out = Recent::default();
        let none = Vec::new();
        for m in v["messages"].as_array().unwrap_or(&none) {
            let ts = m["ts"].as_str().unwrap_or_default();
            let mine = tag(m, &bot);
            // A reply also sent to the channel comes with its thread.
            if m["thread_ts"].as_str().is_none_or(|t| t == ts) {
                out.messages.extend(self.incoming(m, channel, None));
            }
            let Some(mine) = mine else {
                continue;
            };
            if let Some(last) = m["latest_reply"].as_str() {
                let known = self.threads.get(ts).filter(|(l, _)| l == last);
                let replies = match known {
                    Some((_, r)) => r.clone(),
                    None => {
                        let v = self.call(
                            "conversations.replies",
                            &[("channel", channel), ("ts", ts), ("limit", "200")],
                            None,
                        )?;
                        let r: Vec<Incoming> = v["messages"]
                            .as_array()
                            .unwrap_or(&none)
                            .iter()
                            .filter(|r| r["ts"].as_str() != Some(ts))
                            .filter_map(|r| self.incoming(r, channel, Some(&mine)))
                            .collect();
                        self.threads.insert(ts.into(), (last.into(), r.clone()));
                        r
                    }
                };
                out.messages.extend(replies);
            }
            out.posted.push(mine);
        }
        out.messages.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_goes_out_as_text_and_comes_back_as_seen() {
        assert_eq!(
            escape("a < b && <!channel>"),
            "a &lt; b &amp;&amp; &lt;!channel&gt;"
        );
        let mut s = Slack::new("xoxb-test".into());
        s.names.insert("U1".into(), "Cleo".into());
        let plain = |s: &mut Slack, t: &str| s.plain(t, "UBOT");
        assert_eq!(plain(&mut s, "<@UBOT> ask <@U1>"), "ask @Cleo");
        assert_eq!(plain(&mut s, "a &lt; b &amp; c <!here>"), "a < b & c here");
        assert_eq!(
            plain(&mut s, "see <https://x.dev/a|the page>"),
            "see the page (https://x.dev/a)"
        );
        assert_eq!(
            plain(&mut s, "<https://x.dev|x.dev> <#C1|dev>"),
            "https://x.dev #dev"
        );
        assert_eq!(plain(&mut s, "broken <tail"), "broken <tail");
    }

    #[test]
    fn only_our_bot_marks_posts() {
        let mut m = json!({
            "user": "UBOT", "bot_id": "B1", "ts": "1.2",
            "metadata": { "event_type": EVENT_TYPE, "event_payload": { "swarm": "sw1", "n": 4 } },
        });
        assert_eq!(tag(&m, "UBOT").unwrap().n, 4);
        m["user"] = json!("UOTHER");
        assert!(tag(&m, "UBOT").is_none());
    }

    #[test]
    fn the_manifest_is_json_and_a_team_is_no_path() {
        let v: Value = serde_json::from_str(MANIFEST).unwrap();
        assert_eq!(v["display_information"]["name"], "agentvc");
        assert!(token_file("../x").is_none());
        assert!(token_file("").is_none());
    }
}
