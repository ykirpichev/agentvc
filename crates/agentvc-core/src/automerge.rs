//! Merge when ready: `stack merge --wait` and `--when-ready`.
//!
//! `stack merge` stops at the first PR that is not ready, which after every
//! merge is the next one: it was pushed again and its checks restart. Here
//! the same merge runs in rounds until the stack has landed. Between rounds
//! nothing is held, so the workspace stays usable.
//!
//! What was asked for is what merges: each branch's own change is pinned when
//! the merge is asked for. A restack keeps the pin; an edit, by a person or an
//! agent, ends the merge with `changed`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha1::{Digest, Sha1};

use crate::error::{Error, Result};
use crate::github::Api;
use crate::stack::{MergeOptions, MergeStop, MergedPr, Window};

/// How long a freshly pushed PR may show no checks before that counts as "it
/// has none": GitHub takes a moment to start them.
const CHECKS_GRACE: i64 = 120;

/// Rounds in a row GitHub may refuse the merge itself. Right after a push it
/// often does ("Base branch was modified").
const MERGE_TRIES: u32 = 4;

/// A merge asked for ahead of time, kept in `stack.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutoMerge {
    /// Merge everything up to this branch.
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// When it was asked for (unix seconds).
    pub at: i64,
    /// Each branch's own change at that time, by [`Window::change_id`].
    pub pins: BTreeMap<String, String>,
    /// What it waits for, as of the last round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<MergeStop>,
    /// Why it gave up. It stays listed, doing nothing, until it is asked for
    /// again or cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<MergeStop>,
    /// The PR head seen without checks, and since when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare: Option<(String, i64)>,
    /// Merges GitHub refused in a row.
    #[serde(default)]
    pub refused: u32,
}

/// How a round left the merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// Not ready yet ([`AutoMerge::waiting`] says why): try again later.
    Waiting,
    /// Everything up to the branch is merged, or in the merge queue.
    Done,
    /// It will not merge without a person ([`AutoMerge::stopped`]).
    Stopped,
}

/// What a wait can end. Failing checks and requested changes can turn
/// around without the change itself changing (a re-run, a second look).
fn may_pass(code: &str) -> bool {
    matches!(
        code,
        "checks_pending"
            | "checks_failed"
            | "changes_requested"
            | "blocked"
            | "pr_draft"
            | "merge_pending"
    )
}

fn stop(branch: &str, number: Option<u64>, code: &str, message: String) -> MergeStop {
    MergeStop {
        branch: branch.into(),
        number,
        code: code.into(),
        message,
    }
}

impl AutoMerge {
    /// Ask for a merge up to `branch` of `w`. Every branch on the way needs
    /// a PR that holds what is here.
    pub fn new(w: &Window, opts: &MergeOptions) -> Result<AutoMerge> {
        let branch = w.merge_target(opts)?;
        let mut pins = BTreeMap::new();
        for name in w.merge_chain(&branch) {
            let b = w.tracked(&name).expect("tracked");
            let err = |code: &'static str, message: String| Error::Stack {
                code,
                message,
                details: Some(json!({ "branch": name })),
            };
            if b.pr.is_none() {
                return Err(err(
                    "no_pr",
                    format!("{name} has no PR yet; run `agentvc stack submit`"),
                ));
            }
            if b.pushed.is_some() && b.pushed != w.branch_tip(&name) {
                return Err(err(
                    "not_pushed",
                    format!("{name} has local changes not on its PR; run `agentvc stack submit`"),
                ));
            }
            pins.insert(name.clone(), w.change_id(&name)?);
        }
        Ok(AutoMerge {
            branch,
            method: opts.method.clone(),
            repo: opts.repo.clone(),
            at: crate::space::now(),
            pins,
            waiting: None,
            stopped: None,
            bare: None,
            refused: 0,
        })
    }

    fn give_up(&mut self, s: MergeStop) -> Round {
        self.waiting = None;
        self.stopped = Some(s);
        Round::Stopped
    }

    /// Merge what is ready now. The caller holds the workspace's stack lock.
    pub(crate) fn round(&mut self, w: &mut Window, api: &Api) -> (Vec<MergedPr>, Round) {
        if !w.tracks(&self.branch) {
            return (Vec::new(), Round::Done);
        }
        for name in w.merge_chain(&self.branch) {
            let now = w.change_id(&name).ok();
            if self.pins.get(&name) != now.as_ref() {
                let n = w.tracked(&name).and_then(|b| b.pr);
                let s = stop(
                    &name,
                    n,
                    "changed",
                    format!(
                        "{name} changed since this merge was asked for; look at it, then ask again"
                    ),
                );
                return (Vec::new(), self.give_up(s));
            }
        }
        let now = crate::space::now();
        let waited = self
            .bare
            .as_ref()
            .is_some_and(|(_, since)| now - since >= CHECKS_GRACE);
        let opts = MergeOptions {
            branch: Some(self.branch.clone()),
            method: self.method.clone(),
            repo: self.repo.clone(),
            dry_run: false,
            expect_checks: !waited,
        };
        let (merged, queued, stopped) = match w.merge_stack_with(&opts, api) {
            Ok(r) => (r.merged, !r.queued.is_empty(), r.stopped),
            Err(Error::Stack {
                code,
                message,
                details,
            }) => {
                let details = details.unwrap_or_default();
                let at = details["branch"].as_str().unwrap_or(&self.branch);
                let s = stop(at, details["number"].as_u64(), code, message);
                (Vec::new(), false, Some(s))
            }
            // Offline, rate limited, a git hiccup: nothing says the merge
            // is off.
            Err(e) => {
                let s = stop(&self.branch, None, e.code(), e.to_string());
                self.waiting = Some(s);
                return (Vec::new(), Round::Waiting);
            }
        };
        if !merged.is_empty() {
            self.refused = 0;
        }
        let Some(s) = stopped else {
            debug_assert!(queued || !w.tracks(&self.branch));
            self.waiting = None;
            return (merged, Round::Done);
        };
        // A PR without checks: remember since when, per head.
        let seen = w.tracked(&s.branch).and_then(|b| b.pr_status.clone());
        self.bare = match seen {
            Some(st) if s.code == "checks_pending" && st.checks == "none" => {
                let head = st.head.unwrap_or_default();
                match self.bare.take() {
                    Some((h, since)) if h == head => Some((h, since)),
                    _ => Some((head, now)),
                }
            }
            _ => None,
        };
        let refused = s.code == "merge_failed" && {
            self.refused += 1;
            self.refused < MERGE_TRIES
        };
        if may_pass(&s.code) || refused {
            // `stack merge` ends its message with "run this again ...".
            let message = match s.message.split_once("; run this again") {
                Some((m, _)) => m.to_string(),
                None => s.message,
            };
            self.waiting = Some(MergeStop { message, ..s });
            return (merged, Round::Waiting);
        }
        (merged, self.give_up(s))
    }
}

/// One round for every merge asked for in the workspaces of the space
/// containing `cwd` (the daemon calls this). Skips a workspace an agent works
/// in or whose rebase is stopped. Returns how many changed.
pub fn run_due(cwd: &Path) -> Result<usize> {
    let here = Window::open(cwd)?;
    let mut n = 0;
    for path in crate::workspace::local_paths(&here)? {
        let due = |w: &Window| w.state.auto_merge.iter().any(|a| a.stopped.is_none());
        if !Window::open(&path).is_ok_and(|w| due(&w)) {
            continue;
        }
        let api = Api::new(crate::github::token()?);
        n += run_window(&path, &api)?;
    }
    Ok(n)
}

pub(crate) fn run_window(path: &Path, api: &Api) -> Result<usize> {
    let mut w = Window::open(path)?;
    let _lock = crate::workspace::lock(&w.git_dir)?;
    w = Window::open(path)?;
    if crate::workspace::must_queue(&w).is_some() {
        return Ok(0);
    }
    let mut changed = 0;
    for mut a in w.state.auto_merge.clone() {
        if a.stopped.is_some() {
            continue;
        }
        let before = a.clone();
        let begun = crate::stackundo::begin(path);
        let (merged, round) = a.round(&mut w, api);
        if !merged.is_empty() {
            crate::stackundo::finish(path, &format!("merge --branch {}", a.branch), begun);
        }
        if merged.is_empty() && round == Round::Waiting && a == before {
            continue;
        }
        changed += 1;
        w.state.auto_merge.retain(|x| x.branch != a.branch);
        if round != Round::Done {
            w.state.auto_merge.push(a);
        }
        w.save()?;
    }
    Ok(changed)
}

/// What `stack merge --wait` did.
#[derive(Clone, Debug, Serialize)]
pub struct Waited {
    pub branch: String,
    pub merged: Vec<MergedPr>,
    /// Set when it ended before everything was merged.
    pub stopped: Option<MergeStop>,
    pub seconds: i64,
}

/// `s` as the error a command fails with.
pub fn stopped_error(s: &MergeStop) -> Error {
    let code: &'static str = match s.code.as_str() {
        "checks_failed" => "checks_failed",
        "changes_requested" => "changes_requested",
        "pr_draft" => "pr_draft",
        "not_mergeable" => "not_mergeable",
        "not_pushed" => "not_pushed",
        "no_pr" => "no_pr",
        "pr_closed" => "pr_closed",
        "stack_mismatch" => "stack_mismatch",
        "changed" => "changed",
        "timeout" => "timeout",
        _ => "merge_failed",
    };
    Error::Stack {
        code,
        message: s.message.clone(),
        details: Some(json!(s)),
    }
}

/// `stack merge --wait`: rounds every `every` seconds until the stack is
/// merged, it needs a person, or `timeout` seconds passed. `tell` hears each
/// merge and each new reason to wait. The stack lock is only held during a
/// round.
pub fn wait(
    cwd: &Path,
    opts: &MergeOptions,
    every: u64,
    timeout: u64,
    tell: &mut dyn FnMut(&str),
) -> Result<Waited> {
    let api = Api::new(crate::github::token()?);
    wait_with(cwd, opts, every, timeout, tell, &api)
}

pub(crate) fn wait_with(
    cwd: &Path,
    opts: &MergeOptions,
    every: u64,
    timeout: u64,
    tell: &mut dyn FnMut(&str),
    api: &Api,
) -> Result<Waited> {
    let started = crate::space::now();
    let mut a = AutoMerge::new(&Window::open(cwd)?, opts)?;
    let mut all = Vec::new();
    let mut told = String::new();
    loop {
        let round = {
            let git_dir = Window::open(cwd)?.git_dir;
            let _lock = crate::workspace::lock(&git_dir)?;
            crate::workspace::drain_locked(cwd)?;
            let mut w = Window::open(cwd)?;
            let begun = crate::stackundo::begin(cwd);
            let (merged, round) = a.round(&mut w, api);
            if !merged.is_empty() {
                crate::stackundo::finish(cwd, &format!("merge --branch {}", a.branch), begun);
            }
            for m in &merged {
                tell(&format!("merged {} (#{})", m.branch, m.number));
            }
            all.extend(merged);
            round
        };
        let seconds = crate::space::now() - started;
        let end = |stopped| Waited {
            branch: a.branch.clone(),
            merged: all.clone(),
            stopped,
            seconds,
        };
        match round {
            Round::Done => return Ok(end(None)),
            Round::Stopped => return Ok(end(a.stopped.clone())),
            Round::Waiting => {}
        }
        let why = a.waiting.clone().expect("a wait has a reason");
        // Someone is at the terminal: what needs a person ends the wait.
        if matches!(
            why.code.as_str(),
            "checks_failed" | "changes_requested" | "pr_draft"
        ) {
            return Ok(end(Some(why)));
        }
        if seconds + every as i64 > timeout as i64 {
            let s = stop(
                &why.branch,
                why.number,
                "timeout",
                format!("still waiting after {seconds} s: {}", why.message),
            );
            return Ok(end(Some(s)));
        }
        if why.message != told {
            tell(&format!("waiting: {}", why.message));
            told = why.message;
        }
        std::thread::sleep(std::time::Duration::from_secs(every));
    }
}

impl Window {
    /// Names what a branch itself changes, whatever it sits on: the same
    /// after a restack without conflicts, another after any edit.
    pub(crate) fn change_id(&self, name: &str) -> Result<String> {
        let b = self.tracked(name).ok_or_else(|| Error::Stack {
            code: "not_in_stack",
            message: format!("branch {name} is not in this window's stack"),
            details: Some(json!({ "branch": name })),
        })?;
        let tip = self.branch_tip(name).unwrap_or_default();
        let diff = self.repo.git_raw(&[
            "diff",
            "--unified=0",
            "--binary",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &b.parent_rev,
            &tip,
            "--",
        ])?;
        let mut h = Sha1::new();
        for l in diff.lines() {
            // Where a change sits and which blobs it joins move with the
            // parent. Content lines start with `+` or `-`.
            if !l.starts_with("@@ ") && !l.starts_with("index ") {
                h.update(l.as_bytes());
                h.update(b"\n");
            }
        }
        Ok(hex::encode(h.finalize()))
    }

    /// Merge `branch` and what is below it once they are ready (kept in
    /// `stack.json`; the daemon does it). Asking again renews the pins.
    pub fn merge_when_ready(&mut self, opts: &MergeOptions) -> Result<AutoMerge> {
        let a = AutoMerge::new(self, opts)?;
        self.state.auto_merge.retain(|x| x.branch != a.branch);
        self.state.auto_merge.push(a.clone());
        self.save()?;
        Ok(a)
    }

    /// Call off every merge that `branch` is part of; all with `None`.
    pub fn cancel_merge(&mut self, branch: Option<&str>) -> Result<Vec<String>> {
        let hit = |a: &AutoMerge| branch.is_none_or(|b| a.branch == b || a.pins.contains_key(b));
        let (off, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.state.auto_merge)
            .into_iter()
            .partition(hit);
        self.state.auto_merge = keep;
        if !off.is_empty() {
            self.save()?;
        }
        Ok(off.into_iter().map(|a| a.branch).collect())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::stack::tests::{fake_github_on, git, setup};
    use crate::stack::SubmitOptions;

    fn opts(branch: &str) -> MergeOptions {
        MergeOptions {
            branch: Some(branch.into()),
            repo: Some("o/r".into()),
            ..Default::default()
        }
    }

    /// Branches `m1..mN` stacked in `w1`, each with a file and a PR.
    fn stacked(dir: &Path, api: &Api, n: usize) -> Window {
        let mut w = Window::open(dir).unwrap();
        for i in 1..=n {
            fs::write(dir.join(format!("m{i}.txt")), format!("{i}\n")).unwrap();
            w.create(Some(&format!("m{i}")), Some(&format!("Step {i}")), true)
                .unwrap();
        }
        let sub = SubmitOptions {
            repo: Some("o/r".into()),
            ..Default::default()
        };
        w.submit_with(&sub, Some(api)).unwrap();
        w
    }

    #[test]
    fn merges_in_rounds_as_checks_pass() {
        let f = setup();
        let (api, prs) = fake_github_on(Some(f.origin.clone()));
        let mut w = stacked(&f.w1, &api, 3);
        let set = |i: usize, s: &str| prs.lock().unwrap()[i]["x_checks"] = json!(s);
        set(0, "in_progress");
        w.merge_when_ready(&opts("m2")).unwrap();
        let armed = || Window::open(&f.w1).unwrap().state.auto_merge;

        // Checks run: it waits, and says for what.
        run_window(&f.w1, &api).unwrap();
        let why = armed()[0].waiting.clone().unwrap();
        assert_eq!(
            (why.branch.as_str(), why.code.as_str()),
            ("m1", "checks_pending")
        );
        // A failure does not end it: a re-run may pass.
        set(0, "failure");
        run_window(&f.w1, &api).unwrap();
        assert_eq!(armed()[0].waiting.as_ref().unwrap().code, "checks_failed");

        // m1 passes and merges; m2 was pushed again, its checks run.
        set(0, "success");
        set(1, "in_progress");
        assert_eq!(run_window(&f.w1, &api).unwrap(), 1);
        let w = Window::open(&f.w1).unwrap();
        assert!(!w.tracks("m1") && w.tracks("m2"));
        assert_eq!(armed()[0].waiting.as_ref().unwrap().branch, "m2");

        // Then m2, and the merge is over. m3 was not part of it.
        set(1, "success");
        run_window(&f.w1, &api).unwrap();
        assert!(armed().is_empty());
        let w = Window::open(&f.w1).unwrap();
        assert!(!w.tracks("m2") && w.tracks("m3"));
        assert_eq!(run_window(&f.w1, &api).unwrap(), 0);
    }

    #[test]
    fn an_edit_calls_it_off_and_a_restack_does_not() {
        let f = setup();
        let (api, prs) = fake_github_on(Some(f.origin.clone()));
        let mut w = stacked(&f.w1, &api, 2);
        prs.lock().unwrap()[0]["x_checks"] = json!("in_progress");
        w.merge_when_ready(&opts("m2")).unwrap();

        // The trunk moves and the stack with it: the same changes.
        fs::write(f.w2.join("other.txt"), "x\n").unwrap();
        git(&f.w2, &["add", "-A"]);
        git(&f.w2, &["commit", "-qm", "other"]);
        git(&f.w2, &["push", "-q", "origin", "HEAD:main"]);
        let mut w = Window::open(&f.w1).unwrap();
        let old = w.branch_tip("m2");
        w.sync_with(true, true, false, Some(&api)).unwrap();
        assert_ne!(w.branch_tip("m2"), old);
        let sub = SubmitOptions {
            repo: Some("o/r".into()),
            ..Default::default()
        };
        w.submit_with(&sub, Some(&api)).unwrap();
        run_window(&f.w1, &api).unwrap();
        let w = Window::open(&f.w1).unwrap();
        assert!(w.state.auto_merge[0].stopped.is_none());

        // m2 gets another change, pushed and green: nobody asked for that.
        prs.lock().unwrap()[0]["x_checks"] = json!("success");
        fs::write(f.w1.join("m2.txt"), "2 edited\n").unwrap();
        let mut w = Window::open(&f.w1).unwrap();
        w.modify(None, true, false, false).unwrap();
        w.submit_with(&sub, Some(&api)).unwrap();
        run_window(&f.w1, &api).unwrap();
        let mut w = Window::open(&f.w1).unwrap();
        assert!(w.tracks("m1"), "nothing merged");
        let s = w.state.auto_merge[0].stopped.clone().unwrap();
        assert_eq!((s.branch.as_str(), s.code.as_str()), ("m2", "changed"));
        // It stays off until asked again.
        assert_eq!(run_window(&f.w1, &api).unwrap(), 0);
        assert_eq!(w.cancel_merge(Some("m1")).unwrap(), vec!["m2"]);
        assert!(Window::open(&f.w1).unwrap().state.auto_merge.is_empty());
    }

    #[test]
    fn uncommitted_edits_in_the_folder_survive_it() {
        let f = setup();
        let (api, _prs) = fake_github_on(Some(f.origin.clone()));
        let mut w = stacked(&f.w1, &api, 3);
        w.merge_when_ready(&opts("m1")).unwrap();
        // Work goes on, on m3, not committed: an edit and a new file.
        fs::write(f.w1.join("m3.txt"), "3 in progress\n").unwrap();
        fs::write(f.w1.join("new.txt"), "new\n").unwrap();
        run_window(&f.w1, &api).unwrap();
        let w = Window::open(&f.w1).unwrap();
        assert!(w.state.auto_merge.is_empty() && !w.tracks("m1"));
        assert_eq!(w.current_branch().as_deref(), Some("m3"));
        assert_eq!(
            fs::read_to_string(f.w1.join("m3.txt")).unwrap(),
            "3 in progress\n"
        );
        assert_eq!(git(&f.w1, &["status", "--short"]), "M m3.txt\n?? new.txt");
    }

    #[test]
    fn a_pr_whose_checks_have_not_started_is_not_ready() {
        let f = setup();
        let (api, prs) = fake_github_on(Some(f.origin.clone()));
        let mut w = stacked(&f.w1, &api, 2);
        prs.lock().unwrap()[1]["x_checks"] = json!("none");
        // Plain merge too: m1 had checks, so m2's are only late.
        let r = w.merge_stack_with(&opts("m2"), &api).unwrap();
        assert_eq!(r.merged.len(), 1);
        assert_eq!(r.stopped.unwrap().code, "checks_pending");

        w.merge_when_ready(&opts("m2")).unwrap();
        run_window(&f.w1, &api).unwrap();
        let mut w = Window::open(&f.w1).unwrap();
        assert!(w.tracks("m2"));
        // Still none after the grace: this repository has no checks for it.
        let bare = w.state.auto_merge[0].bare.as_mut().unwrap();
        bare.1 -= CHECKS_GRACE;
        w.save().unwrap();
        run_window(&f.w1, &api).unwrap();
        assert!(!Window::open(&f.w1).unwrap().tracks("m2"));
    }

    #[test]
    fn wait_merges_everything_or_says_what_needs_a_person() {
        let f = setup();
        let (api, prs) = fake_github_on(Some(f.origin.clone()));
        stacked(&f.w1, &api, 2);
        prs.lock().unwrap()[0]["x_checks"] = json!("in_progress");
        // The checks pass once it says it waits for them.
        let mut said = Vec::new();
        let r = wait_with(
            &f.w1,
            &opts("m2"),
            1,
            30,
            &mut |s| {
                said.push(s.to_string());
                prs.lock().unwrap()[0]["x_checks"] = json!("success");
            },
            &api,
        )
        .unwrap();
        assert_eq!(r.merged.len(), 2, "{said:?}");
        assert!(r.stopped.is_none());
        assert!(said[0].starts_with("waiting: checks are still running"));

        git(&f.w1, &["switch", "-q", "--detach", "origin/main"]);
        let f2 = setup();
        let (api, prs) = fake_github_on(Some(f2.origin.clone()));
        stacked(&f2.w1, &api, 1);
        prs.lock().unwrap()[0]["x_checks"] = json!("failure");
        let r = wait_with(&f2.w1, &opts("m1"), 1, 30, &mut |_| {}, &api).unwrap();
        assert_eq!(r.stopped.unwrap().code, "checks_failed");
        prs.lock().unwrap()[0]["x_checks"] = json!("in_progress");
        let r = wait_with(&f2.w1, &opts("m1"), 1, 0, &mut |_| {}, &api).unwrap();
        assert_eq!(r.stopped.unwrap().code, "timeout");
    }
}
