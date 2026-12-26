//! GitHub's native stacked pull requests (GA October 2026).
//!
//! A window's stack stays its own: agentvc still decides which branches
//! stack on which, restacks locally and pushes with a lease. What this adds
//! is the GitHub side: the PRs of a linear chain are linked as one GitHub
//! stack (`POST /repos/{repo}/stacks`, `/add`, `/unstack`), so GitHub shows
//! the stack map, runs the trunk's rules and CI on every layer, and merges a
//! chain bottom-up as one atomic operation through the asynchronous merge
//! API (`PUT /pulls/{n}/merge-async`), merge queue included.
//!
//! Repositories without the Stacks API (GitHub Enterprise Server, a proxy
//! that does not know it) answer the probe with an error or something that
//! is not a list: submit then keeps plain base-chained PRs, as before.
//! Off unless asked for, until it has been run against real repositories
//! (#277): `git config agentvc.native-stacks on` or
//! `AGENTVC_NATIVE_STACKS=on`. PRs that are in a GitHub stack anyway still
//! merge through the asynchronous API, the only one GitHub takes them on.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::github::Api;

pub const ENV: &str = "AGENTVC_NATIVE_STACKS";
pub const CONFIG_KEY: &str = "agentvc.native-stacks";
/// Seconds `stack merge` waits for an asynchronous merge to finish.
pub const MERGE_TIMEOUT_ENV: &str = "AGENTVC_MERGE_TIMEOUT";

/// What submit did about one chain's GitHub stack.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackLink {
    /// The GitHub stack number, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// The chain's open PRs, bottom first.
    pub prs: Vec<u64>,
    /// `created`, `extended`, `unchanged`, `recreated` (the old one was
    /// unstacked: the chain changed order or shape) or `failed`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Native stacks for one submit.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeStacks {
    /// `on`, `unsupported` (the repository has no Stacks API) or `off`.
    pub mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stacks: Vec<StackLink>,
    /// Branches with a PR left as plain base-chained PRs, and why
    /// (`fork`: their parent has several children; GitHub stacks are
    /// linear).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlinked: Vec<(String, String)>,
}

/// Whether submit links native stacks here: `on` (or `auto`); off by default.
pub fn wanted(config: Option<&str>) -> bool {
    let v = std::env::var(ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| config.map(str::to_string))
        .unwrap_or_default();
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "on" | "auto" | "true" | "yes" | "1"
    )
}

/// A stack as the API returns it: its number and its PRs, bottom first,
/// with whether each is still open (not merged, not closed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub number: u64,
    pub prs: Vec<(u64, bool)>,
}

impl Remote {
    fn of(v: &Value) -> Option<Remote> {
        let number = v["number"].as_u64()?;
        let prs = v["pull_requests"]
            .as_array()?
            .iter()
            .filter_map(|p| {
                let n = p["number"].as_u64()?;
                let open = p["state"].as_str() != Some("closed") && p["merged_at"].is_null();
                Some((n, open))
            })
            .collect();
        Some(Remote { number, prs })
    }

    pub fn open(&self) -> Vec<u64> {
        self.prs
            .iter()
            .filter(|(_, o)| *o)
            .map(|(n, _)| *n)
            .collect()
    }
}

/// The stack `pr` belongs to. `Err` when the repository has no Stacks API
/// (any error, or an answer that is not a list).
pub(crate) fn stack_of(api: &Api, repo: &str, pr: u64) -> Result<Option<Remote>> {
    let v = api.call(
        "GET",
        &format!("/repos/{repo}/stacks?pull_request={pr}&per_page=1"),
        None,
    )?;
    let Some(list) = v.as_array() else {
        return Err(unsupported());
    };
    Ok(list.first().and_then(Remote::of))
}

/// Whether `e` (from `stack_of`) means the repository has no Stacks API,
/// as opposed to a failure worth retrying (offline, 5xx). A 403 counts:
/// a token without access to the Stacks API (a fine-grained token, an
/// organization that turned it off) must not block every `stack merge`;
/// the plain merge endpoint then refuses a PR that really is stacked, so
/// guessing wrong stops the merge rather than doing the wrong thing.
pub(crate) fn is_unsupported(e: &Error) -> bool {
    matches!(
        e,
        Error::GitHub {
            status: 403 | 404 | 410 | 415,
            ..
        }
    )
}

/// A failure to reach GitHub (no answer, 5xx), not an answer from it.
fn is_transient(e: &Error) -> bool {
    matches!(
        e,
        Error::GitHub {
            status: 0 | 500..=599,
            ..
        }
    )
}

fn unsupported() -> Error {
    Error::GitHub {
        status: 404,
        message: "no Stacks API on this repository".into(),
    }
}

/// Make the GitHub stack holding `chain` (open PRs, bottom first, at least
/// two) exactly that chain. Never touches merged PRs: a stack whose bottom
/// merged keeps it, and the rest stays linked.
pub(crate) fn link(api: &Api, repo: &str, chain: &[u64]) -> StackLink {
    let mut out = StackLink {
        prs: chain.to_vec(),
        ..Default::default()
    };
    match link_inner(api, repo, chain) {
        Ok((number, action)) => {
            out.number = Some(number);
            out.action = action.into();
        }
        Err(e) => {
            out.action = "failed".into();
            out.message = Some(e.to_string());
        }
    }
    out
}

fn link_inner(api: &Api, repo: &str, chain: &[u64]) -> Result<(u64, &'static str)> {
    let bottom = stack_of(api, repo, chain[0])?;
    if let Some(s) = &bottom {
        let open = s.open();
        if open == chain {
            return Ok((s.number, "unchanged"));
        }
        if chain.starts_with(&open) && !open.is_empty() {
            let rest = &chain[open.len()..];
            match add(api, repo, s.number, rest) {
                Ok(()) => return Ok((s.number, "extended")),
                Err(_) => {
                    // A PR above is in another stack: free it, then retry.
                    free(api, repo, rest, Some(s.number))?;
                    add(api, repo, s.number, rest)?;
                    return Ok((s.number, "extended"));
                }
            }
        }
        // Another order or shape: unstack (merged PRs stay in it) and
        // link the chain anew.
        unstack(api, repo, s.number)?;
    }
    let action = if bottom.is_some() {
        "recreated"
    } else {
        "created"
    };
    match create(api, repo, chain) {
        Ok(n) => Ok((n, action)),
        Err(_) => {
            free(api, repo, &chain[1..], None)?;
            Ok((create(api, repo, chain)?, "recreated"))
        }
    }
}

fn create(api: &Api, repo: &str, chain: &[u64]) -> Result<u64> {
    let v = api.call(
        "POST",
        &format!("/repos/{repo}/stacks"),
        Some(json!({ "pull_requests": chain })),
    )?;
    v["number"].as_u64().ok_or_else(|| Error::GitHub {
        status: 0,
        message: format!("creating a stack of {chain:?} returned no stack number"),
    })
}

fn add(api: &Api, repo: &str, number: u64, prs: &[u64]) -> Result<()> {
    api.call(
        "POST",
        &format!("/repos/{repo}/stacks/{number}/add"),
        Some(json!({ "pull_requests": prs })),
    )
    .map(|_| ())
}

pub(crate) fn unstack(api: &Api, repo: &str, number: u64) -> Result<()> {
    api.call(
        "POST",
        &format!("/repos/{repo}/stacks/{number}/unstack"),
        Some(json!({})),
    )
    .map(|_| ())
}

/// Unstack the stacks other than `keep` that hold any of `prs`.
fn free(api: &Api, repo: &str, prs: &[u64], keep: Option<u64>) -> Result<()> {
    let mut done = Vec::new();
    for &pr in prs {
        if let Some(s) = stack_of(api, repo, pr)? {
            if Some(s.number) != keep && !done.contains(&s.number) {
                unstack(api, repo, s.number)?;
                done.push(s.number);
            }
        }
    }
    Ok(())
}

/// How an asynchronous merge ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Merged; the merge commit when GitHub said.
    Merged(Option<String>),
    /// Added to the merge queue: it merges when the queue gets to it.
    Enqueued,
    Failed(String),
    /// Still running when the wait ran out.
    Pending(String),
}

/// Merge `pr` and every open PR below it in its stack, as one operation
/// (`PUT /pulls/{pr}/merge-async`), with the head it must still have, then
/// wait for the result. A merge queue on the trunk takes it instead
/// (`merge_action: default`), and then the queue picks the method.
pub(crate) fn merge_async(
    api: &Api,
    repo: &str,
    pr: u64,
    head: &str,
    method: &str,
) -> MergeOutcome {
    let r = api.call_status(
        "PUT",
        &format!("/repos/{repo}/pulls/{pr}/merge-async"),
        Some(json!({
            "sha": head,
            "merge_method": method,
            "merge_action": "default",
        })),
    );
    let (status, v) = match r {
        Ok(x) => x,
        Err(e) => return MergeOutcome::Failed(e.to_string()),
    };
    // 409: a merge request for it is already running; follow that one.
    if !(200..300).contains(&status) && status != 409 {
        let msg = v["details"]["message"]
            .as_str()
            .or(v["message"].as_str())
            .unwrap_or("no reason given");
        return MergeOutcome::Failed(format!("{msg} (HTTP {status})"));
    }
    let timeout = std::env::var(MERGE_TIMEOUT_ENV)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(300);
    let started = Instant::now();
    let mut v = v;
    loop {
        match outcome(&v) {
            Some(o) => return o,
            None => {
                let Some(uuid) = v["details"]["uuid"].as_str().map(str::to_string) else {
                    return MergeOutcome::Failed(format!("GitHub answered {v}"));
                };
                if started.elapsed() >= Duration::from_secs(timeout) {
                    return MergeOutcome::Pending(uuid);
                }
                std::thread::sleep(poll_interval());
                v = match api.call(
                    "GET",
                    &format!("/repos/{repo}/pulls/{pr}/merge-async/{uuid}"),
                    None,
                ) {
                    Ok(next) => next,
                    // The merge goes on at GitHub whether or not we can ask
                    // about it: keep asking until the wait runs out rather
                    // than call a merge failed that may well have landed.
                    Err(e) if is_transient(&e) => v,
                    Err(e) => return MergeOutcome::Failed(e.to_string()),
                };
            }
        }
    }
}

fn poll_interval() -> Duration {
    if cfg!(test) {
        Duration::from_millis(20)
    } else {
        Duration::from_secs(2)
    }
}

fn outcome(v: &Value) -> Option<MergeOutcome> {
    let msg = || {
        v["details"]["message"]
            .as_str()
            .unwrap_or("no reason given")
            .to_string()
    };
    match v["status"].as_str()? {
        "merged" => Some(MergeOutcome::Merged(
            v["details"]["sha"].as_str().map(str::to_string),
        )),
        "enqueued" => Some(MergeOutcome::Enqueued),
        "failed" => Some(MergeOutcome::Failed(msg())),
        _ => None,
    }
}

/// A chain's branches and their PRs, bottom first.
pub type Chain = Vec<(String, u64)>;

/// Linear chains of `prs` (branch, parent, PR) rooted on `trunk`: from
/// each branch on the trunk up while exactly one child has a PR. A parent
/// with several children ends its chain there; the children are left
/// unlinked (GitHub stacks are linear).
pub fn chains(
    trunk: &str,
    branches: &[(String, String, u64)],
) -> (Vec<Chain>, Vec<(String, String)>) {
    let children = |p: &str| -> Vec<&(String, String, u64)> {
        branches.iter().filter(|(_, par, _)| par == p).collect()
    };
    let mut out = Vec::new();
    let mut unlinked = Vec::new();
    for root in children(trunk) {
        let mut chain = vec![(root.0.clone(), root.2)];
        let mut cur = root.0.clone();
        loop {
            let kids = children(&cur);
            match kids.len() {
                0 => break,
                1 => {
                    chain.push((kids[0].0.clone(), kids[0].2));
                    cur = kids[0].0.clone();
                }
                _ => {
                    // Everything above a fork stays base-chained.
                    let mut stack: Vec<&str> = kids.iter().map(|k| k.0.as_str()).collect();
                    while let Some(b) = stack.pop() {
                        unlinked.push((b.to_string(), "fork".to_string()));
                        stack.extend(children(b).iter().map(|k| k.0.as_str()));
                    }
                    break;
                }
            }
        }
        out.push(chain);
    }
    (out, unlinked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(n: &str, p: &str, pr: u64) -> (String, String, u64) {
        (n.into(), p.into(), pr)
    }

    #[test]
    fn chains_are_linear_and_stop_at_forks() {
        let (c, u) = chains(
            "main",
            &[
                b("a", "main", 1),
                b("b", "a", 2),
                b("c", "b", 3),
                b("x", "main", 4),
                b("y", "x", 5),
                b("z", "x", 6),
                b("z2", "z", 7),
            ],
        );
        assert_eq!(
            c,
            vec![
                vec![("a".into(), 1), ("b".into(), 2), ("c".into(), 3)],
                vec![("x".into(), 4)],
            ]
        );
        let mut u: Vec<_> = u.into_iter().map(|(n, _)| n).collect();
        u.sort();
        assert_eq!(u, vec!["y", "z", "z2"]);
    }

    #[test]
    fn off_switch() {
        if std::env::var(ENV).is_ok() {
            return;
        }
        assert!(!wanted(None));
        assert!(wanted(Some("on")));
        assert!(wanted(Some("auto")));
        assert!(!wanted(Some("off")));
        assert!(!wanted(Some("false")));
    }

    #[test]
    fn remote_stack_open_prs() {
        let s = Remote::of(&json!({
            "number": 7,
            "pull_requests": [
                { "number": 1, "state": "closed", "merged_at": "2026-11-30T00:00:00Z" },
                { "number": 2, "state": "open", "merged_at": null },
                { "number": 3, "state": "open", "merged_at": null },
            ]
        }))
        .unwrap();
        assert_eq!(s.number, 7);
        assert_eq!(s.open(), vec![2, 3]);
    }

    #[test]
    fn async_outcomes() {
        assert_eq!(
            outcome(&json!({ "status": "merged", "details": { "message": "ok", "sha": "abc" } })),
            Some(MergeOutcome::Merged(Some("abc".into())))
        );
        assert_eq!(
            outcome(&json!({ "status": "enqueued", "details": { "message": "q" } })),
            Some(MergeOutcome::Enqueued)
        );
        assert_eq!(
            outcome(&json!({ "status": "failed", "details": { "message": "rule" } })),
            Some(MergeOutcome::Failed("rule".into()))
        );
        assert_eq!(
            outcome(&json!({ "status": "pending", "details": { "uuid": "u" } })),
            None
        );
    }

    /// A server that answers each connection with the next of `script`
    /// (`None`: hang up without an answer) and records the methods it saw.
    fn scripted(
        script: Vec<Option<(u16, Value)>>,
    ) -> (Api, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut api = Api::new("t".into());
        api.set_base(&format!("http://{}", listener.local_addr().unwrap()));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for answer in script {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0u8; len]).unwrap();
                let method = first.split(' ').next().unwrap().to_string();
                log.lock().unwrap().push(method);
                if let Some((status, v)) = answer {
                    let text = v.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                        text.len()
                    );
                }
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = reader.read(&mut [0u8; 64]);
            }
        });
        (api, seen)
    }

    #[test]
    fn a_dropped_read_is_asked_again_but_a_write_never_is() {
        let (api, seen) = scripted(vec![None, Some((200, json!([]))), None]);
        assert_eq!(stack_of(&api, "o/r", 1).unwrap(), None);
        assert!(create(&api, "o/r", &[1, 2]).is_err());
        assert_eq!(*seen.lock().unwrap(), vec!["GET", "GET", "POST"]);
    }

    #[test]
    fn a_merge_is_followed_through_an_outage() {
        let pending = json!({ "status": "pending", "details": { "message": "", "uuid": "u" } });
        let merged = json!({ "status": "merged", "details": { "message": "", "sha": "abc" } });
        let (api, seen) = scripted(vec![
            Some((202, pending)),
            None,
            None,
            Some((502, json!({ "message": "Bad gateway" }))),
            Some((200, merged)),
        ]);
        assert_eq!(
            merge_async(&api, "o/r", 1, "head", "squash"),
            MergeOutcome::Merged(Some("abc".into()))
        );
        assert_eq!(*seen.lock().unwrap(), ["PUT", "GET", "GET", "GET", "GET"]);
    }
}
