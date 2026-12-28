use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

/// A temporary directory that unmounts overlay views under it before it is
/// deleted (forks use overlayfs when the tests run as root).
struct TestDir(tempfile::TempDir);

impl std::ops::Deref for TestDir {
    type Target = tempfile::TempDir;
    fn deref(&self) -> &tempfile::TempDir {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        agentvc_core::overlay::unmount_under(self.0.path());
    }
}

fn tempdir() -> TestDir {
    TestDir(tempfile::tempdir().unwrap())
}

fn agentvc(dir: &Path, args: &[&str]) -> Value {
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .arg("--json")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "bad json from {args:?}: {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn full_attempt_flow() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("lib.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();

    let v = agentvc(w, &["init"]);
    assert_eq!(v["ok"], true);

    let v = agentvc(w, &["task", "new", "make f return 2"]);
    assert_eq!(v["task"]["id"], 1);

    let fork = |actor: &str| {
        let v = agentvc(
            w,
            &["fork", "--task", "t1", "--actor", actor, "--from", "a1"],
        );
        assert_eq!(v["ok"], true, "{v}");
        (
            v["fork"]["attempt"]["id"].as_i64().unwrap(),
            v["fork"]["attempt"]["view_path"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    };
    let (a, view_a) = fork("agent:one");
    let (b, view_b) = fork("agent:two");

    fs::write(
        Path::new(&view_a).join("lib.rs"),
        "pub fn f() -> u32 { 2 }\n",
    )
    .unwrap();
    fs::write(
        Path::new(&view_b).join("lib.rs"),
        "pub fn f() -> u32 { 1 + 1 }\n",
    )
    .unwrap();
    fs::write(Path::new(&view_b).join("notes.md"), "tried arithmetic\n").unwrap();

    // Snapshot from inside the view: the attempt is detected from the directory.
    let v = agentvc(Path::new(&view_a), &["snapshot", "--meta", "tests=pass"]);
    assert_eq!(v["snapshot"]["attempt_id"], a);
    assert_eq!(v["snapshot"]["meta"]["tests"], "pass");
    agentvc(w, &["snapshot", &format!("a{b}")]);

    let v = agentvc(w, &["diff", &format!("a{a}"), &format!("a{b}")]);
    let paths: Vec<_> = v["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paths, vec!["lib.rs", "notes.md"]);

    let v = agentvc(w, &["promote", &format!("a{a}")]);
    assert_eq!(v["attempt"]["status"], "promoted");
    assert_eq!(v["closed_siblings"], serde_json::json!([b]));

    let v = agentvc(w, &["log", "--task", "1"]);
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2);

    let v = agentvc(w, &["overview"]);
    assert_eq!(v["overview"]["tasks"][0]["winner"], format!("a{a}"));
    let out = w.join("overview.json");
    let v = agentvc(w, &["overview", "--out", out.to_str().unwrap()]);
    assert_eq!(v["tasks"], 1);
    let doc: Value = serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(doc["schema"], "agentvc.overview/1");
    assert_eq!(doc["tasks"][0]["state"], "done");
    fs::remove_file(&out).unwrap();

    // The root working directory never changed.
    assert_eq!(
        fs::read_to_string(w.join("lib.rs")).unwrap(),
        "pub fn f() -> u32 { 1 }\n"
    );
}

#[test]
fn errors_have_stable_codes() {
    let tmp = tempdir();
    let v = agentvc(tmp.path(), &["log"]);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "no_space");
    // doctor and config say what creates the store.
    for cmd in [&["doctor"][..], &["config"][..]] {
        let v = agentvc(tmp.path(), cmd);
        assert_eq!(v["error"]["code"], "no_space", "{cmd:?}: {v}");
        assert_eq!(v["error"]["hint"], "agentvc init", "{cmd:?}: {v}");
    }

    agentvc(tmp.path(), &["init"]);
    let v = agentvc(tmp.path(), &["show", "a99"]);
    assert_eq!(v["error"]["code"], "not_found");
    let v = agentvc(tmp.path(), &["init"]);
    assert_eq!(v["error"]["code"], "space_exists");
}

#[test]
fn run_records_outcome_and_check() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("answer.txt"), "41\n").unwrap();
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "fix the answer"]);

    // A fake agent that edits a file; the check decides the outcome.
    let v = agentvc(
        w,
        &[
            "run",
            "--task",
            "t1",
            "--actor",
            "agent:fake",
            "--check",
            "grep -q 42 answer.txt",
            "--",
            "sh",
            "-c",
            "echo working; echo 42 > answer.txt",
        ],
    );
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["attempt"]["status"], "passed");
    assert_eq!(v["run"]["exit_code"], 0);
    assert_eq!(v["run"]["check_exit_code"], 0);
    assert_eq!(v["snapshot"]["trigger"], "run-exit");
    // The same fork stats `fork --json` reports.
    assert!(v["fork"]["backend"].is_string(), "{v}");
    assert!(v["fork"]["millis"].is_u64(), "{v}");
    assert!(v["fork"]["bytes_copied"].is_u64(), "{v}");
    let log = fs::read_to_string(v["run"]["log_path"].as_str().unwrap()).unwrap();
    assert!(log.contains("working"));

    let v = agentvc(w, &["run", "--task", "t1", "--", "sh", "-c", "exit 2"]);
    assert_eq!(v["attempt"]["status"], "failed");
    assert_eq!(v["run"]["exit_code"], 2);

    // The root working directory is untouched.
    assert_eq!(fs::read_to_string(w.join("answer.txt")).unwrap(), "41\n");
}

#[test]
fn detached_run_finishes_in_background() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("f"), "x\n").unwrap();
    agentvc(w, &["init"]);
    let v = agentvc(
        w,
        &[
            "run",
            "--detach",
            "--",
            "sh",
            "-c",
            "sleep 0.3; echo done > f",
        ],
    );
    assert_eq!(v["ok"], true, "{v}");
    let a = v["attempt"]["id"].as_i64().unwrap();
    assert!(v["pid"].as_u64().is_some());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let ps = agentvc(w, &["ps"]);
        if ps["runs"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run never finished: {ps}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let all = agentvc(w, &["ps", "--all"]);
    assert_eq!(all["runs"][0]["exit_code"], 0);
    let show = agentvc(w, &["show", &format!("a{a}")]);
    let snaps = show["snapshots"].as_array().unwrap();
    assert_eq!(snaps.last().unwrap()["trigger"], "run-exit");
}

#[test]
fn hooks_install_and_snapshot_per_tool_call() {
    use std::io::Write;
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("f"), "1\n").unwrap();
    agentvc(w, &["init"]);
    let v = agentvc(w, &["hooks"]);
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(v["settings"].as_str().unwrap()).unwrap())
            .unwrap();
    let cmd = settings["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(cmd.ends_with(" hook post-tool-use"));

    let v = agentvc(w, &["fork", "--actor", "agent:claude"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    let a = v["fork"]["attempt"]["id"].as_i64().unwrap();
    fs::write(Path::new(&view).join("f"), "2\n").unwrap();

    // Call the hook the way Claude Code does: JSON on stdin, text mode, no output.
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("agentvc"))
        .args(["hook", "post-tool-use"])
        .current_dir(&view)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({ "session_id": "abc", "tool_name": "Write", "cwd": view });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());

    let show = agentvc(w, &["show", &format!("a{a}")]);
    let last = show["snapshots"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(last["trigger"], "tool:Write");
    assert_eq!(last["meta"]["session_id"], "abc");

    // The local settings file is copied into views but never captured.
    let d = agentvc(w, &["diff", &format!("a{a}")]);
    let paths: Vec<_> = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].clone())
        .collect();
    assert_eq!(paths, vec![Value::from("f")]);

    // Outside a space the hook is a silent no-op.
    let other = tempdir();
    let status = std::process::Command::new(assert_cmd::cargo::cargo_bin("agentvc"))
        .args(["hook", "stop"])
        .current_dir(other.path())
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn export_writes_branch_without_touching_worktree() {
    let tmp = tempdir();
    let w = tmp.path();
    git(w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "base"]);
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "bump"]);
    let v = agentvc(w, &["fork", "--task", "t1", "--from", "a1"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2\n").unwrap();

    let v = agentvc(w, &["export", "a2", "--branch", "bump"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        git(w, &["rev-parse", "bump^{tree}"]),
        v["export"]["tree"].as_str().unwrap()
    );
    assert_eq!(git(w, &["show", "bump:lib.rs"]), "2");
    assert_eq!(fs::read_to_string(w.join("lib.rs")).unwrap(), "1\n");
    assert_eq!(git(w, &["status", "--porcelain"]), "");

    // A new state of the attempt parents on the same base, so it does not
    // build on the branch: moving it needs --force.
    fs::write(Path::new(&view).join("lib.rs"), "3\n").unwrap();
    let v = agentvc(w, &["export", "a2", "--branch", "bump"]);
    assert_eq!(v["error"]["code"], "branch_exists");
    let v = agentvc(w, &["export", "a2", "--branch", "bump", "--force"]);
    assert_eq!(v["ok"], true, "{v}");
}

/// A tiny fake of the GitHub REST API. Records `(method, path, body)` and
/// answers the calls `agentvc pr` makes.
/// Requests the fake GitHub API received: `(method, path, json body)`.
type RequestLog = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

/// Whether the fake GitHub reports PR #7 as merged.
static PR_MERGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn fake_github() -> (String, RequestLog) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap().to_string();
            let path = parts.next().unwrap().to_string();
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap();
                    }
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let mut log = seen.lock().unwrap();
            let pulls = |p: &String| p.contains("/pulls");
            let created = log.iter().any(|(m, p, _)| m == "POST" && pulls(p));
            log.push((method.clone(), path.clone(), body));
            // The open PR carries the body it was last sent, like GitHub.
            let last_body = log
                .iter()
                .rev()
                .find(|(m, p, _)| (m == "POST" || m == "PATCH") && pulls(p))
                .map(|(_, _, b)| b["body"].clone())
                .unwrap_or(Value::Null);
            // And the title it was last sent (a PATCH may leave it out).
            let last_title = log
                .iter()
                .rev()
                .find(|(m, p, b)| {
                    (m == "POST" || m == "PATCH") && pulls(p) && b["title"].is_string()
                })
                .map(|(_, _, b)| b["title"].clone())
                .unwrap_or(Value::Null);
            // The one issue comment agentvc keeps (the space), if any.
            let comment = log
                .iter()
                .rev()
                .find(|(m, p, _)| (m == "POST" || m == "PATCH") && p.contains("comments"))
                .map(|(_, _, b)| {
                    serde_json::json!({
                        "id": 99, "body": b["body"],
                        "html_url": "https://github.com/acme/widget/pull/7#issuecomment-99",
                    })
                });
            drop(log);
            let merged = PR_MERGED.load(std::sync::atomic::Ordering::SeqCst);
            let pr = serde_json::json!({
                "number": 7, "html_url": "https://github.com/acme/widget/pull/7",
                "body": last_body, "title": last_title, "state": if merged { "closed" } else { "open" },
                "merged": merged, "draft": false,
                "merged_at": if merged { Value::from("2026-11-26T00:00:00Z") } else { Value::Null },
                "merge_commit_sha": "abc123merge", "head": { "sha": "headsha1" },
            });
            let reply = match (method.as_str(), path.as_str()) {
                ("GET", p) if p.starts_with("/repos/acme/widget/commits/headsha1/check-runs") => {
                    serde_json::json!({ "check_runs": [
                        { "name": "rust", "status": "completed", "conclusion": "failure" },
                        { "name": "ui", "status": "completed", "conclusion": "success" },
                    ]})
                }
                ("GET", "/repos/acme/widget/commits/headsha1/status") => {
                    serde_json::json!({ "statuses": [] })
                }
                ("GET", p) if p.starts_with("/repos/acme/widget/pulls/7/reviews") => {
                    serde_json::json!([{ "user": { "login": "ana" }, "state": "CHANGES_REQUESTED",
                        "body": "Handle the empty case", "submitted_at": "2026-11-26T00:00:00Z" }])
                }
                ("POST", "/graphql") => {
                    serde_json::json!({ "data": { "repository": { "pullRequest": {
                    "reviewThreads": { "nodes": [
                        { "isResolved": false, "isOutdated": false, "path": "lib.rs", "line": 1,
                          "comments": { "nodes": [{ "author": { "login": "ana" },
                            "body": "Off by one here", "url": "https://github.com/acme/widget/pull/7#r1" }] } },
                        { "isResolved": true, "isOutdated": false, "path": "lib.rs", "line": 1,
                          "comments": { "nodes": [] } },
                    ] } } } } })
                }
                ("GET", "/repos/acme/widget") => serde_json::json!({ "default_branch": "main" }),
                ("GET", p) if p.starts_with("/repos/acme/widget/pulls?") => {
                    if created {
                        serde_json::json!([pr])
                    } else {
                        serde_json::json!([])
                    }
                }
                ("GET", p) if p.starts_with("/repos/acme/widget/issues/7/comments") => {
                    serde_json::json!(comment.iter().collect::<Vec<_>>())
                }
                (_, p) if p.contains("comments") => comment.unwrap_or(Value::Null),
                _ => pr,
            };
            let reply = reply.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    (base, log)
}

#[test]
fn pr_pushes_branch_and_opens_pr_with_rejected_attempts() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);

    agentvc(&w, &["init"]);
    agentvc(
        &w,
        &[
            "task",
            "new",
            "make f return 2",
            "--criteria",
            "unit tests pass",
        ],
    );
    let fork = |actor: &str| {
        let v = agentvc(
            &w,
            &["fork", "--task", "t1", "--from", "a1", "--actor", actor],
        );
        v["fork"]["attempt"]["view_path"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let view_a = fork("agent:one");
    let view_b = fork("agent:two");
    fs::write(Path::new(&view_a).join("lib.rs"), "2\n").unwrap();
    fs::write(Path::new(&view_b).join("lib.rs"), "two\n").unwrap();
    agentvc(
        &w,
        &[
            "snapshot",
            "a2",
            "--meta",
            "tests=12/12",
            "--meta",
            "cost=$0.40",
        ],
    );
    agentvc(
        &w,
        &[
            "snapshot",
            "a3",
            "--meta",
            "tests=9/12",
            "--meta",
            "cost=$0.55",
        ],
    );
    // Whoever picks the winner is named in the PR body (#77).
    agentvc(&w, &["config", "user.name", "Ana"]);
    agentvc(&w, &["promote", "a2"]);

    let (api, log) = fake_github();
    let run = |args: &[&str]| -> Value {
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .arg("--json")
            .arg("-C")
            .arg(&w)
            .args(args)
            .env("GITHUB_TOKEN", "test-token")
            .env("AGENTVC_GITHUB_API", &api)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "bad json: {e}\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    };

    let v = run(&["pr", "a2", "--draft"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pr"]["url"], "https://github.com/acme/widget/pull/7");
    assert_eq!(v["pr"]["updated"], false);
    assert_eq!(v["pr"]["base"], "main");
    let commit = v["pr"]["export"]["commit"].as_str().unwrap().to_string();
    assert_eq!(git(&remote, &["rev-parse", "agentvc/a2"]), commit);

    // The whole space went to the remote too, losers included (#56).
    let sync_ref = v["sync"]["git"]["ref"].as_str().unwrap().to_string();
    assert!(sync_ref.starts_with("refs/agentvc/spaces/"), "{v}");
    assert_eq!(
        git(&remote, &["rev-parse", &sync_ref]),
        v["sync"]["git"]["commit"].as_str().unwrap()
    );
    // ...and into a comment on the PR, for machines that can't push it (#64).
    assert_eq!(v["sync"]["pr"]["pr"], 7, "{v}");
    assert_eq!(v["sync"]["pr"]["updated"], false);
    // Another machine rebuilds the same attempt tree from it.
    git(&w, &["push", "-q", "origin", "main"]);
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let v = agentvc(&other, &["init", "--from-remote", "--no-prepare"]);
    assert_eq!(v["ok"], true, "{v}");
    let strip = |mut v: Value| {
        for a in v["attempts"].as_array_mut().unwrap() {
            a.as_object_mut().unwrap().remove("view_path");
            a.as_object_mut().unwrap().remove("backend");
        }
        v
    };
    assert_eq!(
        strip(agentvc(&other, &["log"])),
        strip(agentvc(&w, &["log"]))
    );
    let v = agentvc(&other, &["show", "a3"]);
    assert_eq!(v["attempt"]["reason"], "lost to a2");
    assert_eq!(v["snapshots"].as_array().unwrap().len(), 1);

    // A third machine rebuilds it from the PR comment alone.
    let third = tmp.path().join("third");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            third.to_str().unwrap(),
        ],
    );
    let in_third = |args: &[&str]| -> Value {
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .arg("--json")
            .arg("-C")
            .arg(&third)
            .args(args)
            .env("GITHUB_TOKEN", "test-token")
            .env("AGENTVC_GITHUB_API", &api)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let v = in_third(&[
        "init",
        "--from-pr",
        "7",
        "--repo",
        "acme/widget",
        "--no-prepare",
    ]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["restore"]["rebuilt"], serde_json::json!([2, 3]), "{v}");
    assert_eq!(
        strip(agentvc(&third, &["log"])),
        strip(agentvc(&w, &["log"]))
    );
    let v = agentvc(&third, &["diff", "s1", "a3"]);
    assert_eq!(v["changes"][0]["path"], "lib.rs", "{v}");

    {
        let log = log.lock().unwrap();
        let (_, _, body) = log
            .iter()
            .find(|(m, p, _)| m == "POST" && p.contains("/pulls"))
            .unwrap();
        assert_eq!(body["head"], "agentvc/a2");
        assert_eq!(body["base"], "main");
        assert_eq!(body["draft"], true);
        assert_eq!(body["title"], "make f return 2");
        let text = body["body"].as_str().unwrap();
        assert!(text.contains("unit tests pass"), "{text}");
        assert!(
            text.contains("**a2** by agent:one, promoted by human:ana,"),
            "{text}"
        );
        assert!(text.contains("- Tests: 12/12"), "{text}");
        assert!(
            text.contains("| a3 | abandoned | lost to a2 | agent:two | 9/12 | $0.55 |"),
            "{text}"
        );
    }
    let space = agentvc_core::Space::discover(&w).unwrap();
    assert_eq!(
        space.pr_url(2).unwrap().as_deref(),
        Some("https://github.com/acme/widget/pull/7")
    );

    // Running it again refreshes the branch and updates the open PR.
    let v = run(&["pr", "a2"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pr"]["updated"], true);
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .any(|(m, p, _)| m == "PATCH" && p == "/repos/acme/widget/pulls/7"));

    // Without a token (and no `gh` on PATH) the command fails with a stable
    // code. Skipped on Windows: hiding `gh` relies on a PATH of symlinks.
    #[cfg(unix)]
    {
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let git_path = String::from_utf8(
            std::process::Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        std::os::unix::fs::symlink(git_path.trim(), bin.join("git")).unwrap();
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .args(["--json", "-C"])
            .arg(&w)
            .args(["pr", "a2"])
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .env("PATH", &bin)
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["error"]["code"], "no_token", "{v}");
    }
}

#[test]
fn fork_backend_can_be_forced() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("f"), "1\n").unwrap();
    agentvc(w, &["init"]);
    let v = agentvc(w, &["fork", "--from", "a1", "--backend", "copy"]);
    assert_eq!(v["fork"]["backend"], "copy", "{v}");
    assert_eq!(v["fork"]["attempt"]["backend"], "copy");

    // Auto always reports a backend, and explains anything but reflink.
    let v = agentvc(w, &["fork", "--from", "a1"]);
    let backend = v["fork"]["backend"].as_str().unwrap();
    assert!(["reflink", "overlay", "copy"].contains(&backend), "{v}");
    if backend != "reflink" {
        assert!(v["fork"]["backend_reason"].is_string(), "{v}");
    }
    let view = v["fork"]["attempt"]["view_path"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(Path::new(view).join("f")).unwrap(),
        "1\n"
    );
}

#[test]
fn rebase_onto_moved_main_then_pr_has_only_own_changes() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let other = tmp.path().join("other");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    fs::write(w.join("README.md"), "readme\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["push", "-q", "origin", "main"]);

    agentvc(&w, &["init"]);
    agentvc(&w, &["task", "new", "bump"]);
    let v = agentvc(&w, &["fork", "--task", "t1", "--from", "a1"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    let view = Path::new(&view);
    fs::write(view.join("lib.rs"), "2\n").unwrap();
    fs::write(view.join("README.md"), "readme from a2\n").unwrap();

    // Another PR lands on main meanwhile.
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::write(other.join("README.md"), "readme from main\n").unwrap();
    fs::write(other.join("NEWS.md"), "news\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "other PR"]);
    git(&other, &["push", "-q", "origin", "main"]);
    let main = git(&other, &["rev-parse", "HEAD"]);

    // Conflict: code and paths in --json, nothing changed.
    let before = agentvc(&w, &["show", "a2"])["snapshots"]
        .as_array()
        .unwrap()
        .len();
    let v = agentvc(&w, &["rebase", "a2"]);
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["error"]["code"], "conflict");
    assert_eq!(v["error"]["paths"], serde_json::json!(["README.md"]));
    assert_eq!(v["error"]["onto"], main);
    assert_eq!(
        agentvc(&w, &["show", "a2"])["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        before
    );
    assert_eq!(
        fs::read_to_string(view.join("README.md")).unwrap(),
        "readme from a2\n"
    );

    // --keep-conflicts writes markers; fix, snapshot, then pr.
    let v = agentvc(&w, &["rebase", "a2", "--keep-conflicts"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["rebase"]["onto"], main);
    assert_eq!(v["rebase"]["onto_ref"], "origin/main");
    assert_eq!(v["rebase"]["conflicts"], serde_json::json!(["README.md"]));
    assert_eq!(v["rebase"]["status"], "exploring");
    assert!(fs::read_to_string(view.join("README.md"))
        .unwrap()
        .contains("<<<<<<<"));
    assert_eq!(fs::read_to_string(view.join("NEWS.md")).unwrap(), "news\n");
    fs::write(view.join("README.md"), "readme from main and a2\n").unwrap();
    assert_eq!(agentvc(&w, &["snapshot", "a2"])["ok"], true);

    let v = agentvc(&w, &["diff", "a2"]);
    assert_eq!(v["from"], format!("git:{main}"));
    let paths: Vec<&str> = v["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["README.md", "lib.rs"]);
    agentvc(&w, &["promote", "a2"]);

    let (api, _log) = fake_github();
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .arg("--json")
        .arg("-C")
        .arg(&w)
        .args(["pr", "a2"])
        .env("GITHUB_TOKEN", "test-token")
        .env("AGENTVC_GITHUB_API", &api)
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    // The pushed commit sits on the new main and reverts nothing.
    assert_eq!(git(&remote, &["rev-parse", "agentvc/a2^"]), main);
    assert_eq!(
        git(&remote, &["diff", "--name-only", "main", "agentvc/a2"]),
        "README.md\nlib.rs"
    );
}

/// chmod +x where there is such a thing (git runs hooks through sh on
/// Windows regardless).
fn make_executable(_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn agentvc_text(dir: &Path, args: &[&str]) -> String {
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn diff_patch_covers_modified_added_deleted_binary_and_working_state() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("lib.rs"), "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
    fs::write(w.join("gone.txt"), "bye\n").unwrap();
    fs::write(w.join("logo.png"), b"\x89PNG\x00\x00old").unwrap();
    agentvc(w, &["init", "--no-prepare"]);
    let v = agentvc(w, &["fork", "--from", "a1"]);
    let view = Path::new(v["fork"]["attempt"]["view_path"].as_str().unwrap()).to_path_buf();
    fs::write(view.join("lib.rs"), "fn a() {}\nfn b2() {}\nfn c() {}\n").unwrap();
    fs::remove_file(view.join("gone.txt")).unwrap();
    fs::write(view.join("new.txt"), "hello\n").unwrap();
    fs::write(view.join("logo.png"), b"\x89PNG\x00\x00new").unwrap();

    // No refs inside the view: the working state, with no snapshot taken.
    let text = agentvc_text(&view, &["diff", "--patch"]);
    assert!(
        text.contains(
            "--- a/lib.rs\n+++ b/lib.rs\n@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn b2() {}\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "deleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "new file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hello\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("Binary files a/logo.png and b/logo.png differ\n"),
        "{text}"
    );
    assert!(
        !text.contains("PNG"),
        "binary content must not be dumped: {text}"
    );
    assert_eq!(
        agentvc(w, &["show", "a2"])["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let stat = agentvc_text(&view, &["diff", "--stat"]);
    assert!(stat.contains(" logo.png | Bin"), "{stat}");
    assert!(
        stat.contains("4 files changed, 2 insertions(+), 2 deletions(-)"),
        "{stat}"
    );

    // Between refs, with hunks in JSON.
    agentvc(w, &["snapshot", "a2"]);
    let v = agentvc(w, &["diff", "a1", "a2", "--patch"]);
    let changes = v["changes"].as_array().unwrap();
    let by = |p: &str| changes.iter().find(|c| c["path"] == p).unwrap().clone();
    assert_eq!(by("lib.rs")["kind"], "modified");
    assert_eq!(by("lib.rs")["hunks"][0]["lines"][1], "-fn b() {}");
    assert_eq!(by("lib.rs")["hunks"][0]["old_start"], 1);
    assert_eq!(by("gone.txt")["kind"], "removed");
    assert_eq!(by("new.txt")["kind"], "added");
    assert_eq!(by("logo.png")["binary"], true);
    assert_eq!(by("logo.png")["hunks"].as_array().unwrap().len(), 0);

    // --stat in JSON keeps counts and drops hunks; plain diff is unchanged.
    let v = agentvc(w, &["diff", "a2", "--stat"]);
    assert_eq!(v["from"], "s1");
    assert_eq!(v["changes"][0]["hunks"].as_array().unwrap().len(), 0);
    let v = agentvc(w, &["diff", "a2"]);
    assert!(v["changes"][0].get("hunks").is_none());
}

/// `agentvc` with `--json -C dir`, talking to the fake GitHub at `api`.
fn agentvc_gh(dir: &Path, api: &str, env: &[(&str, &str)], args: &[&str]) -> Value {
    let mut cmd = Command::cargo_bin("agentvc").unwrap();
    cmd.arg("--json")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GITHUB_TOKEN", "test-token")
        .env("AGENTVC_GITHUB_API", api)
        .env_remove("AGENTVC_PR_BRANCH")
        .env_remove("AGENTVC_PR_BASE")
        .env_remove("AGENTVC_PR_BODY_PREFIX");
    for v in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env_remove(v);
    }
    cmd.envs(env.iter().copied());
    let out = cmd.output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "bad json: {e}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn pr_from_a_thread_branch_keeps_prefix_trailers_and_checkout() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    // A cloud thread: its own branch is checked out and is the only one it
    // may push to.
    git(&w, &["checkout", "-q", "-b", "claude/thread"]);
    agentvc(&w, &["init", "--no-prepare"]);

    let v = agentvc(&w, &["config", "pr.branch", "claude/thread"]);
    assert_eq!(v["config"]["values"][0], "claude/thread", "{v}");
    agentvc(
        &w,
        &[
            "config",
            "pr.trailer",
            "Co-Authored-By: Bot <bot@example.com>",
            "--add",
        ],
    );
    let v = agentvc(&w, &["config", "nope", "x"]);
    assert_eq!(v["error"]["code"], "bad_config_key", "{v}");
    let v = agentvc(&w, &["config"]);
    assert_eq!(
        v["config"].as_array().unwrap().len(),
        agentvc_core::config::KEYS.len(),
        "{v}"
    );

    agentvc(&w, &["task", "new", "make f return 2"]);
    let v = agentvc(&w, &["fork", "--task", "t1", "--from", "a1"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2\n").unwrap();
    agentvc(&w, &["promote", "a2"]);
    fs::write(tmp.path().join("prefix.md"), "_Requested by **Yury**_\n").unwrap();

    let (api, log) = fake_github();
    let prefix = tmp.path().join("prefix.md");
    let v = agentvc_gh(
        &w,
        &api,
        &[],
        &[
            "pr",
            "a2",
            "--body-prefix",
            prefix.to_str().unwrap(),
            "--trailer",
            "Claude-Session: https://example.com/s/1",
        ],
    );
    assert_eq!(v["ok"], true, "{v}");
    let commit = v["pr"]["export"]["commit"].as_str().unwrap().to_string();
    assert_eq!(v["pr"]["export"]["branch"], "claude/thread");
    assert_eq!(v["pr"]["export"]["checkout_updated"], true);
    // No --force, no detach: the checked-out branch and its checkout moved.
    assert_eq!(git(&w, &["rev-parse", "HEAD"]), commit);
    assert_eq!(
        git(&w, &["symbolic-ref", "--short", "HEAD"]),
        "claude/thread"
    );
    assert_eq!(
        git(&w, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    assert_eq!(fs::read_to_string(w.join("lib.rs")).unwrap(), "2\n");
    assert_eq!(git(&remote, &["rev-parse", "claude/thread"]), commit);
    let msg = git(&w, &["log", "-1", "--format=%B"]);
    assert!(
        msg.ends_with(
            "Co-Authored-By: Bot <bot@example.com>\nClaude-Session: https://example.com/s/1"
        ),
        "{msg}"
    );
    {
        let log = log.lock().unwrap();
        let (_, _, body) = log
            .iter()
            .find(|(m, p, _)| m == "POST" && p.contains("/pulls"))
            .unwrap();
        assert_eq!(body["head"], "claude/thread");
        let text = body["body"].as_str().unwrap();
        assert!(
            text.starts_with("_Requested by **Yury**_\n\n<!-- agentvc:begin"),
            "{text}"
        );
        assert!(text.trim_end().ends_with("<!-- agentvc:end -->"), "{text}");
    }

    // A review fix continued from a2: same branch, no flags, prefix kept.
    let v = agentvc(&w, &["fork", "--from", "a2"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2 // reviewed\n").unwrap();
    agentvc(&w, &["promote", "a3"]);
    let v = agentvc_gh(&w, &api, &[], &["pr", "a3"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pr"]["updated"], true);
    assert_eq!(
        git(&w, &["rev-parse", "HEAD"]),
        v["pr"]["export"]["commit"].as_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(w.join("lib.rs")).unwrap(),
        "2 // reviewed\n"
    );
    assert_eq!(
        git(&w, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    {
        let log = log.lock().unwrap();
        let (_, _, body) = log
            .iter()
            .rfind(|(m, p, _)| m == "PATCH" && p.contains("/pulls"))
            .unwrap();
        let text = body["body"].as_str().unwrap();
        assert!(
            text.starts_with("_Requested by **Yury**_\n\n<!-- agentvc:begin"),
            "{text}"
        );
        assert!(text.contains("a3"), "{text}");
    }

    // A push the remote refuses (as the cloud git proxy does with 403) has
    // its own code.
    let hook = remote.join("hooks/pre-receive");
    fs::write(
        &hook,
        "#!/bin/sh\necho 'The requested URL returned error: 403' >&2\nexit 1\n",
    )
    .unwrap();
    make_executable(&hook);
    let v = agentvc_gh(
        &w,
        &api,
        &[("AGENTVC_PR_BRANCH", "not-mine")],
        &["pr", "a3"],
    );
    assert_eq!(v["error"]["code"], "push_not_allowed", "{v}");
}

/// A space whose `claude/thread` branch pushes to a bare remote, with t1
/// promoted as a2. Returns (tempdir, work dir).
fn thread_space_with_promoted_a2() -> (TestDir, std::path::PathBuf) {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["checkout", "-q", "-b", "claude/thread"]);
    agentvc(&w, &["init", "--no-prepare"]);
    agentvc(&w, &["config", "pr.branch", "claude/thread"]);
    agentvc(&w, &["task", "new", "make f return 2"]);
    fork_edit_promote(&w, &["fork", "--task", "t1", "--from", "a1"], "2\n");
    (tmp, w)
}

/// Fork with `args`, write `lib.rs` in the new view, promote it.
fn fork_edit_promote(w: &Path, args: &[&str], text: &str) -> i64 {
    let v = agentvc(w, args);
    let id = v["fork"]["attempt"]["id"].as_i64().unwrap();
    let view = v["fork"]["attempt"]["view_path"].as_str().unwrap();
    fs::write(Path::new(view).join("lib.rs"), text).unwrap();
    let v = agentvc(w, &["promote", &format!("a{id}")]);
    assert_eq!(v["ok"], true, "{v}");
    id
}

/// The JSON body of the last request to the PRs endpoint with `method`.
fn last_pulls_call(log: &RequestLog, method: &str) -> Value {
    let log = log.lock().unwrap();
    log.iter()
        .rfind(|(m, p, _)| m == method && p.contains("/pulls"))
        .map(|(_, _, b)| b.clone())
        .unwrap()
}

#[test]
fn pr_body_suffix_ends_the_body_and_survives_follow_ups() {
    let (tmp, w) = thread_space_with_promoted_a2();
    let footer = "🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\nhttps://claude.ai/code/session_1\n";
    fs::write(w.join(".agentvc/footer.md"), footer).unwrap();
    let v = agentvc(&w, &["config", "pr.body-suffix", ".agentvc/footer.md"]);
    assert_eq!(v["ok"], true, "{v}");
    let header = tmp.path().join("header.md");
    fs::write(&header, "Requested by Yury\nVia a thread\n").unwrap();

    let (api, log) = fake_github();
    let v = agentvc_gh(
        &w,
        &api,
        &[],
        &["pr", "a2", "--body-prefix", header.to_str().unwrap()],
    );
    assert_eq!(v["ok"], true, "{v}");
    let text = last_pulls_call(&log, "POST")["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.starts_with("Requested by Yury\nVia a thread\n\n<!-- agentvc:begin"));
    assert!(
        text.ends_with("<!-- agentvc:footer -->\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\nhttps://claude.ai/code/session_1\n"),
        "{text}"
    );

    // A review fix with no flags and no config for the footer: the PR keeps
    // header and footer, and the footer stays last.
    agentvc(&w, &["config", "pr.body-suffix", "--unset"]);
    fork_edit_promote(&w, &["fork", "--from", "a2"], "2 // reviewed\n");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a3"]);
    assert_eq!(v["pr"]["updated"], true, "{v}");
    let text = last_pulls_call(&log, "PATCH")["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("a3"), "{text}");
    assert!(text.starts_with("Requested by Yury\n"), "{text}");
    assert!(text.trim_end().ends_with("session_1"), "{text}");

    // --body-suffix replaces the footer, still once and last.
    let other = tmp.path().join("footer2.md");
    fs::write(&other, "https://claude.ai/code/session_2\n").unwrap();
    let v = agentvc_gh(
        &w,
        &api,
        &[],
        &["pr", "a3", "--body-suffix", other.to_str().unwrap()],
    );
    assert_eq!(v["ok"], true, "{v}");
    let text = last_pulls_call(&log, "PATCH")["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!text.contains("session_1"), "{text}");
    assert!(text.trim_end().ends_with("session_2"), "{text}");
    assert_eq!(text.matches("<!-- agentvc:footer -->").count(), 1);
}

#[test]
fn pr_keeps_a_hand_edited_footer_below_the_end_marker_verbatim() {
    let (_tmp, w) = thread_space_with_promoted_a2();
    let (api, log) = fake_github();
    let v = agentvc_gh(&w, &api, &[], &["pr", "a2"]);
    assert_eq!(v["ok"], true, "{v}");
    let footer = "🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\nhttps://claude.ai/code/session_01BiofQWyFLrFt9JBdnoyeNA";
    for (i, eol) in ["\n", "\r\n"].into_iter().enumerate() {
        // Someone appends the footer by hand on GitHub (which may send the
        // body back with CRLF line ends).
        let body = {
            let log = log.lock().unwrap();
            log.iter()
                .rfind(|(m, p, b)| {
                    (m == "POST" || m == "PATCH") && p.contains("/pulls") && b["body"].is_string()
                })
                .map(|(_, _, b)| b["body"].clone())
                .unwrap()
        };
        let body = body.as_str().unwrap();
        let generated_end =
            body.find("<!-- agentvc:end -->").unwrap() + "<!-- agentvc:end -->".len();
        let edited = format!("{}\n\n{footer}", &body[..generated_end]).replace('\n', eol);
        log.lock().unwrap().push((
            "PATCH".into(),
            "/repos/acme/widget/pulls/7".into(),
            serde_json::json!({ "body": edited }),
        ));
        let id = fork_edit_promote(
            &w,
            &["fork", "--from", &format!("a{}", i + 2)],
            &format!("2 // fix {i}\n"),
        );
        let v = agentvc_gh(&w, &api, &[], &["pr", &format!("a{id}")]);
        assert_eq!(v["pr"]["updated"], true, "{v}");
        let text = last_pulls_call(&log, "PATCH")["body"]
            .as_str()
            .unwrap()
            .to_string();
        let expected_tail = format!("<!-- agentvc:end -->\n\n{footer}").replace('\n', eol);
        assert!(text.ends_with(&expected_tail), "{eol:?}: {text:?}");
        assert!(text.contains(&format!("a{id}")), "{text}");
    }
}

#[test]
fn pr_titles_follow_own_task_and_keep_given_or_edited_titles() {
    let (_tmp, w) = thread_space_with_promoted_a2();
    let (api, log) = fake_github();

    // --title on the first PR is the title and the commit subject.
    let v = agentvc_gh(&w, &api, &[], &["pr", "a2", "--title", "Fix f, properly"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pr"]["title_source"], "flag");
    assert_eq!(last_pulls_call(&log, "POST")["title"], "Fix f, properly");

    // A review-fix fork does not repeat --title: the title stays, and so
    // does the commit subject.
    fork_edit_promote(&w, &["fork", "--from", "a2"], "2 // reviewed\n");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a3"]);
    assert_eq!(v["pr"]["updated"], true, "{v}");
    assert_eq!(v["pr"]["title"], "Fix f, properly", "{v}");
    assert_eq!(v["pr"]["title_source"], "kept");
    assert!(last_pulls_call(&log, "PATCH").get("title").is_none());
    assert_eq!(
        git(&w, &["log", "-1", "--format=%s", "claude/thread"]),
        "Fix f, properly"
    );

    // Someone retitles the PR on GitHub: later runs leave that title...
    log.lock().unwrap().push((
        "PATCH".into(),
        "/repos/acme/widget/pulls/7".into(),
        serde_json::json!({ "title": "f: return 2 (human)" }),
    ));
    fork_edit_promote(&w, &["fork", "--from", "a3"], "2 // again\n");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a4"]);
    assert_eq!(v["pr"]["title"], "f: return 2 (human)", "{v}");
    assert_eq!(v["pr"]["title_source"], "kept");
    assert!(last_pulls_call(&log, "PATCH").get("title").is_none());

    // ...unless --title says otherwise.
    let v = agentvc_gh(&w, &api, &[], &["pr", "a4", "--title", "Final"]);
    assert_eq!(v["pr"]["title_source"], "flag", "{v}");
    assert_eq!(last_pulls_call(&log, "PATCH")["title"], "Final");
}

#[test]
fn pr_of_a_fork_into_a_new_task_takes_its_own_task_title() {
    let (_tmp, w) = thread_space_with_promoted_a2();
    let (api, log) = fake_github();
    let v = agentvc_gh(&w, &api, &[], &["pr", "a2"]);
    assert_eq!(v["pr"]["title"], "make f return 2", "{v}");
    assert_eq!(v["pr"]["title_source"], "task");

    // A fork of the promoted a2 into a new task continues the same branch:
    // the PR agentvc titled after t1 now carries t2's goal, body included.
    agentvc(&w, &["task", "new", "make g return 3"]);
    fork_edit_promote(&w, &["fork", "--task", "t2", "--from", "a2"], "3\n");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a3"]);
    assert_eq!(v["pr"]["updated"], true, "{v}");
    assert_eq!(v["pr"]["title"], "make g return 3", "{v}");
    assert_eq!(v["pr"]["title_source"], "task");
    let patch = last_pulls_call(&log, "PATCH");
    assert_eq!(patch["title"], "make g return 3");
    assert!(
        patch["body"]
            .as_str()
            .unwrap()
            .contains("**t2**: make g return 3"),
        "{patch}"
    );
    assert_eq!(
        git(&w, &["log", "-1", "--format=%s", "claude/thread"]),
        "make g return 3"
    );

    // A review fix of a3 (no --task) stays on t2, not a2's t1.
    fork_edit_promote(&w, &["fork", "--from", "a3"], "3 // reviewed\n");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a4"]);
    assert_eq!(v["pr"]["title"], "make g return 3", "{v}");
}

#[test]
fn status_shows_attempt_in_a_view_and_space_outside() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("a.txt"), "a\n").unwrap();
    agentvc(w, &["init", "--no-prepare"]);
    agentvc(w, &["task", "new", "add b"]);
    let v = agentvc(
        w,
        &[
            "fork",
            "--task",
            "t1",
            "--from",
            "a1",
            "--actor",
            "agent:one",
        ],
    );
    let view = Path::new(v["fork"]["attempt"]["view_path"].as_str().unwrap()).to_path_buf();
    agentvc(
        w,
        &[
            "fork",
            "--task",
            "t1",
            "--from",
            "a1",
            "--actor",
            "agent:two",
        ],
    );
    fs::write(view.join("b.txt"), "b\n").unwrap();

    // Inside a view: that attempt, with what changed since its head.
    let v = agentvc(&view, &["status"]);
    assert_eq!(v["status"]["attempt"]["id"], 2, "{v}");
    assert_eq!(v["status"]["task"]["goal"], "add b");
    assert_eq!(v["status"]["head"]["id"], 1);
    assert_eq!(v["status"]["changes"][0]["path"], "b.txt");
    assert_eq!(v["status"]["changes"][0]["kind"], "added");
    assert!(v["status"]["runs"].as_array().unwrap().is_empty());
    let text = agentvc_text(&view, &["status"]);
    assert!(text.contains("task     t1  add b"), "{text}");
    assert!(text.contains("  A  b.txt"), "{text}");
    // Not a git repo: no upstream to be behind.
    assert!(v["status"]["upstream"].is_null());

    // In the host checkout: the space.
    agentvc(w, &["mark", "a3", "passed"]);
    let v = agentvc(w, &["status"]);
    assert_eq!(v["status"]["needs_review"], serde_json::json!([3]), "{v}");
    assert_eq!(
        v["status"]["open_tasks"][0]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let text = agentvc_text(w, &["status"]);
    assert!(
        text.contains("a3  passed  agent:two  <- needs review"),
        "{text}"
    );
    assert!(text.contains("needs review: a3"), "{text}");

    // An explicit attempt works anywhere.
    assert_eq!(agentvc(w, &["status", "a2"])["status"]["attempt"]["id"], 2);
}

#[test]
fn sync_falls_back_to_the_pr_comment_when_the_push_is_refused() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["push", "-q", "origin", "main"]);
    agentvc(&w, &["init", "--no-prepare"]);
    agentvc(&w, &["task", "new", "t"]);
    let v = agentvc(&w, &["fork", "--task", "t1", "--actor", "agent:one"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2\n").unwrap();
    agentvc(&w, &["snapshot", "a2"]);

    // Refuse every push except branches, like a cloud session's git proxy.
    let hook = remote.join("hooks/pre-receive");
    fs::write(
        &hook,
        "#!/bin/sh\nwhile read old new ref; do case \"$ref\" in refs/heads/*) ;; \
         *) echo 'The requested URL returned error: 403' >&2; exit 1;; esac; done\n",
    )
    .unwrap();
    make_executable(&hook);

    let (api, _log) = fake_github();
    // No PR yet: nothing could be saved.
    let v = agentvc_gh(&w, &api, &[], &["sync", "--auto"]);
    assert_eq!(v["error"]["code"], "not_saved", "{v}");
    let v = agentvc_gh(&w, &api, &[], &["pr", "a2", "--branch", "thread"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["sync"]["git_error"]["code"], "push_not_allowed", "{v}");
    assert_eq!(v["sync"]["pr"]["pr"], 7, "{v}");
    // Later automatic saves skip the refused push and edit the comment.
    let v = agentvc_gh(&w, &api, &[], &["abandon", "a2", "--reason", "x"]);
    assert!(v["sync"]["git_error"].is_null(), "{v}");
    assert_eq!(v["sync"]["pr"]["updated"], true, "{v}");

    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let v = agentvc_gh(
        &other,
        &api,
        &[],
        &[
            "init",
            "--from-pr",
            "https://github.com/acme/widget/pull/7",
            "--no-prepare",
        ],
    );
    assert_eq!(v["ok"], true, "{v}");
    let v = agentvc(&other, &["show", "a2"]);
    assert_eq!(v["attempt"]["reason"], "x");
    let v = agentvc(&other, &["diff", "s1", "a2"]);
    assert_eq!(v["changes"][0]["path"], "lib.rs", "{v}");

    // Every PR's space merged into a third clone's own space.
    let third = tmp.path().join("third");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            third.to_str().unwrap(),
        ],
    );
    let v = agentvc_gh(
        &third,
        &api,
        &[],
        &["import", "--all-prs", "--repo", "acme/widget"],
    );
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["created"], true, "{v}");
    assert_eq!(v["imports"][0]["import"]["outcome"], "imported", "{v}");
    let v = agentvc_gh(
        &third,
        &api,
        &[],
        &["import", "--all-prs", "--repo", "acme/widget"],
    );
    assert_eq!(v["imports"][0]["import"]["outcome"], "unchanged", "{v}");
    let v = agentvc(&third, &["overview"]);
    let task = &v["overview"]["tasks"][0];
    assert_eq!(task["source"], "acme/widget#7", "{v}");
    assert_eq!(task["attempts"][0]["reason"], "x", "{v}");
}

#[test]
fn op_log_and_undo_promote_then_redo() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("lib.rs"), "pub fn f() {}\n").unwrap();
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "goal"]);
    agentvc(w, &["fork", "--task", "t1", "--actor", "agent:a"]);
    agentvc(w, &["fork", "--task", "t1", "--actor", "agent:b"]);
    agentvc(w, &["promote", "a2"]);

    let log = agentvc(w, &["op", "log"]);
    let ops = log["operations"].as_array().unwrap();
    assert_eq!(ops[0]["kind"], "attempt.promoted");
    assert_eq!(ops[0]["undoable"], true);
    let promote = ops[0]["id"].as_i64().unwrap();

    let u = agentvc(w, &["undo"]);
    assert_eq!(u["ok"], true);
    assert_eq!(u["undid"]["id"], promote);
    let a3 = agentvc(w, &["show", "a3"]);
    assert_eq!(a3["attempt"]["status"], "exploring");

    let again = agentvc(w, &["undo", &promote.to_string()]);
    assert_eq!(again["error"]["code"], "already_undone");
    assert_eq!(again["error"]["by"], u["op"]);

    let redo = agentvc(w, &["undo", &format!("op{}", u["op"])]);
    assert_eq!(redo["ok"], true);
    let a3 = agentvc(w, &["show", "a3"]);
    assert_eq!(a3["attempt"]["status"], "abandoned");
    let log = agentvc(w, &["op", "log", "--limit", "3"]);
    assert_eq!(log["operations"].as_array().unwrap().len(), 3);
    assert_eq!(log["operations"][0]["kind"], "undo");
    assert_eq!(log["operations"][1]["undone_by"], redo["op"]);
}

#[test]
fn doctor_and_gc_report_and_exit_codes() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("lib.rs"), "pub fn f() {}\n").unwrap();
    agentvc(w, &["init", "--no-prepare"]);
    let fork = agentvc(w, &["fork", "--backend", "copy"]);
    let view = fork["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "pub fn g() {}\n").unwrap();
    agentvc(w, &["snapshot", "a2"]);

    let v = agentvc(w, &["doctor", "--offline"]);
    assert_eq!(v["ok"], true);
    assert_eq!(v["doctor"]["errors"], 0);

    let v = agentvc(w, &["gc", "--dry-run"]);
    assert_eq!(v["gc"]["dry_run"], true);
    assert!(v["gc"]["objects_packed"].as_u64().unwrap() > 0);
    let v = agentvc(w, &["gc"]);
    assert_eq!(v["gc"]["after"]["packs"], 1);
    assert_eq!(v["gc"]["after"]["loose"], 0);
    // Everything still reads from the pack.
    let v = agentvc(w, &["diff", "a1", "a2"]);
    assert_eq!(v["changes"][0]["path"], "lib.rs");

    // A broken view: doctor fails (with --json too) until --repair fixes it.
    fs::remove_dir_all(&view).unwrap();
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .args(["--json", "-C"])
        .arg(w)
        .args(["doctor", "--offline"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["doctor"]["findings"][0]["code"], "missing_view");
    assert_eq!(v["doctor"]["findings"][0]["severity"], "error");
    let v = agentvc(w, &["doctor", "--offline", "--repair"]);
    assert_eq!(v["doctor"]["errors"], 0);
    assert_eq!(v["doctor"]["repaired"], 1);
    assert_eq!(
        fs::read_to_string(Path::new(&view).join("lib.rs")).unwrap(),
        "pub fn g() {}\n"
    );
}

#[test]
fn git_works_in_views_and_commits_become_snapshots() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remote.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    fs::write(w.join("README.md"), "readme\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["push", "-q", "origin", "main"]);
    let base = git(&w, &["rev-parse", "HEAD"]);

    agentvc(&w, &["init"]);
    let v = agentvc(&w, &["fork", "--from", "a1"]);
    assert_eq!(v["fork"]["git"]["head"], base, "{v}");
    assert_eq!(v["fork"]["git"]["capture_commits"], true, "{v}");
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    let view = Path::new(&view);

    // git status and git diff show the attempt's changes, like agentvc diff.
    fs::write(view.join("lib.rs"), "2\n").unwrap();
    fs::write(view.join("new.rs"), "new\n").unwrap();
    assert_eq!(git(view, &["status", "--porcelain"]), "M lib.rs\n?? new.rs");
    agentvc(view, &["snapshot"]);
    let d = agentvc(&w, &["diff", "a2"]);
    let paths: Vec<&str> = d["changes"]
        .as_array()
        .unwrap_or_else(|| panic!("{d}"))
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["lib.rs", "new.rs"]);
    assert!(git(view, &["diff"]).contains("+2"));
    assert_eq!(git(view, &["log", "--format=%s"]), "base");
    assert_eq!(git(&w, &["worktree", "list"]).lines().count(), 1);

    // A commit in the view runs the real hook and is recorded as a snapshot.
    git(view, &["add", "-A"]);
    git(view, &["commit", "-q", "-m", "two"]);
    let commit = git(view, &["rev-parse", "HEAD"]);
    let snaps = agentvc(&w, &["show", "a2"])["snapshots"].clone();
    let last = snaps.as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["trigger"], "git-commit", "{snaps}");
    assert_eq!(last["meta"]["git_commit"], commit);
    assert_eq!(last["meta"]["message"], "two");
    assert_eq!(
        git(&w, &["rev-parse", "main"]),
        base,
        "host branch untouched"
    );

    // After a rebase, the view's HEAD is the new base.
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::write(other.join("NEWS.md"), "news\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "other PR"]);
    git(&other, &["push", "-q", "origin", "main"]);
    let main = git(&other, &["rev-parse", "HEAD"]);
    let v = agentvc(&w, &["rebase", "a2"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(git(view, &["rev-parse", "HEAD"]), main);
    assert_eq!(git(view, &["status", "--porcelain"]), "M lib.rs\n?? new.rs");

    // Abandoning removes the link and its gitdir.
    agentvc(&w, &["abandon", "a2", "--reason", "test"]);
    assert!(!w.join(".agentvc/git/a2").exists());
    assert_eq!(git(&w, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn land_with_verify_reports_hook_failures_then_lands() {
    let tmp = tempdir();
    let w = tmp.path();
    git(w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "pub fn f() {}\n").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "base"]);
    agentvc(w, &["init", "--no-prepare"]);
    agentvc(w, &["task", "new", "edit lib"]);
    let fork = agentvc(w, &["fork", "--task", "t1", "--actor", "agent:x"]);
    let view = std::path::PathBuf::from(fork["fork"]["attempt"]["view_path"].as_str().unwrap());
    fs::write(view.join("lib.rs"), "pub fn f() -> u8 { 2 }\n").unwrap();
    let hook = w.join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\necho 'lint: bad style' >&2\nexit 1\n").unwrap();
    make_executable(&hook);
    let before = git(w, &["rev-parse", "main"]);

    let v = agentvc(w, &["land", "a2", "--verify"]);
    assert_eq!(v["error"]["code"], "hook_failed", "{v}");
    assert_eq!(v["error"]["hook"], "pre-commit");
    assert_eq!(v["error"]["exit_code"], 1);
    assert!(v["error"]["output"]
        .as_str()
        .unwrap()
        .contains("lint: bad style"));
    assert_eq!(git(w, &["rev-parse", "main"]), before);

    let v = agentvc(w, &["land", "a2"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["land"]["branch"], "main");
    assert_eq!(v["land"]["previous"], before.as_str());
    assert_eq!(
        git(w, &["rev-parse", "main"]),
        v["land"]["commit"].as_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(w.join("lib.rs")).unwrap(),
        "pub fn f() -> u8 { 2 }\n"
    );
    let st = agentvc(w, &["status", "a2"]);
    assert_eq!(st["status"]["landed"]["branch"], "main");
}

#[test]
fn fork_from_worktree_and_apply_round_trip() {
    let tmp = tempdir();
    let w = tmp.path();
    git(w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    fs::write(w.join("old.rs"), "old\n").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "base"]);
    agentvc(w, &["init", "--no-prepare"]);

    fs::write(w.join("lib.rs"), "2\n").unwrap();
    fs::remove_file(w.join("old.rs")).unwrap();
    fs::write(w.join("new.rs"), "new\n").unwrap();
    let v = agentvc(
        w,
        &["fork", "--from-worktree", "--move", "--backend", "copy"],
    );
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["worktree"]["moved"].as_array().unwrap().len(), 3, "{v}");
    let id = v["fork"]["attempt"]["id"].as_i64().unwrap();
    assert_eq!(git(w, &["status", "--porcelain"]), "");
    let d = agentvc(w, &["diff", &format!("a{id}")]);
    assert_eq!(d["changes"].as_array().unwrap().len(), 3, "{d}");

    // A local edit to one of the files blocks apply.
    fs::write(w.join("lib.rs"), "local\n").unwrap();
    let v = agentvc(w, &["apply", &format!("a{id}")]);
    assert_eq!(v["error"]["code"], "dirty_worktree", "{v}");
    assert_eq!(v["error"]["paths"][0], "lib.rs");
    fs::write(w.join("lib.rs"), "1\n").unwrap();

    let v = agentvc(w, &["apply", &format!("a{id}")]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(fs::read_to_string(w.join("lib.rs")).unwrap(), "2\n");
    assert_eq!(fs::read_to_string(w.join("new.rs")).unwrap(), "new\n");
    assert!(!w.join("old.rs").exists());
    assert_eq!(git(w, &["diff", "--cached", "--name-only"]), "");
}

#[test]
fn tags_name_snapshots_and_work_as_refs() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    agentvc(w, &["init", "--no-prepare"]);
    let v = agentvc(w, &["fork", "--backend", "copy"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2\n").unwrap();

    let v = agentvc(w, &["tag", "known-good", "a2", "--note", "before refactor"]);
    assert_eq!(v["tag"]["name"], "known-good", "{v}");
    let snap = v["tag"]["snapshot_id"].as_i64().unwrap();
    let v = agentvc(w, &["tag", "known-good", "a1"]);
    assert_eq!(v["error"]["code"], "exists");
    let v = agentvc(w, &["tag", "s3", "a1"]);
    assert_eq!(v["error"]["code"], "bad_tag_name");

    fs::write(Path::new(&view).join("lib.rs"), "3\n").unwrap();
    agentvc(w, &["snapshot", "a2"]);
    let d = agentvc(w, &["diff", "known-good", "a2"]);
    assert_eq!(d["changes"][0]["path"], "lib.rs", "{d}");
    let f = agentvc(w, &["fork", "--from", "known-good", "--backend", "copy"]);
    let fview = f["fork"]["attempt"]["view_path"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(Path::new(fview).join("lib.rs")).unwrap(),
        "2\n"
    );
    assert_eq!(f["fork"]["parent_snapshot"]["id"], snap);

    assert!(agentvc_text(w, &["log"]).contains("#known-good"));
    assert!(agentvc_text(w, &["show", "known-good"]).contains("#known-good"));
    let l = agentvc(w, &["tag", "--list"]);
    assert_eq!(l["tags"][0]["note"], "before refactor");
    agentvc(w, &["tag", "-d", "known-good"]);
    let v = agentvc(w, &["diff", "known-good", "a2"]);
    assert_eq!(v["error"]["code"], "not_found");
}

#[test]
fn take_files_and_hunks_then_merge_conflicts_with_a_code() {
    let tmp = tempdir();
    let w = tmp.path();
    git(w, &["init", "-q", "-b", "main"]);
    let lines: String = (1..=20).map(|i| format!("{i}\n")).collect();
    fs::write(w.join("lib.rs"), &lines).unwrap();
    fs::write(w.join("README.md"), "readme\n").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "base"]);
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "t"]);
    let fork = || {
        let v = agentvc(w, &["fork", "--task", "t1", "--from", "a1"]);
        v["fork"]["attempt"]["view_path"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (va, vb) = (fork(), fork());
    let (va, vb) = (Path::new(&va), Path::new(&vb));
    fs::create_dir_all(vb.join("tests")).unwrap();
    fs::write(vb.join("tests/t.rs"), "test\n").unwrap();
    fs::write(
        vb.join("lib.rs"),
        lines.replace("2\n", "two\n").replace("18\n", "eighteen\n"),
    )
    .unwrap();
    fs::write(vb.join("README.md"), "b\n").unwrap();
    agentvc(w, &["snapshot", "a3"]);

    // The hunk numbering is the one diff --patch shows.
    let patch = agentvc_text(w, &["diff", "a3", "--patch"]);
    assert_eq!(patch.matches("@@ -").count(), 4, "{patch}");

    let v = agentvc(
        w,
        &[
            "take", "a3", "--into", "a2", "--paths", "tests/**", "--hunks", "lib.rs:1",
        ],
    );
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["take"]["snapshot"]["meta"]["source"], "a3");
    assert_eq!(fs::read_to_string(va.join("tests/t.rs")).unwrap(), "test\n");
    let lib = fs::read_to_string(va.join("lib.rs")).unwrap();
    assert!(lib.contains("two\n") && lib.contains("\n18\n"), "{lib}");
    assert_eq!(
        fs::read_to_string(va.join("README.md")).unwrap(),
        "readme\n"
    );

    // Inside a2's view, --into defaults to it.
    fs::write(va.join("README.md"), "a\n").unwrap();
    let v = agentvc(va, &["merge", "a3"]);
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["error"]["code"], "conflict");
    assert_eq!(v["error"]["paths"], serde_json::json!(["README.md"]));
    assert_eq!(fs::read_to_string(va.join("README.md")).unwrap(), "a\n");

    let v = agentvc(w, &["merge", "a3", "--into", "a2", "--keep-conflicts"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["take"]["conflicts"], serde_json::json!(["README.md"]));
    assert!(fs::read_to_string(va.join("README.md"))
        .unwrap()
        .contains("<<<<<<<"));
    assert_eq!(
        agentvc(w, &["show", "a3"])["attempt"]["status"],
        "exploring"
    );
}

#[test]
fn log_filters_and_blame() {
    let tmp = tempdir();
    let w = tmp.path();
    git(w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("x.py"), "one\ntwo\n").unwrap();
    git(w, &["add", "-A"]);
    git(w, &["commit", "-q", "-m", "base"]);
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "parser"]);
    let fork = |actor: &str, from: &str| {
        let v = agentvc(
            w,
            &["fork", "--task", "t1", "--actor", actor, "--from", from],
        );
        v["fork"]["attempt"]["view_path"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let va = fork("agent:claude", "a1");
    fs::write(Path::new(&va).join("x.py"), "one\nTWO\n").unwrap();
    agentvc(w, &["snapshot", "a2", "--meta", "tests=pass"]);
    let vb = fork("agent:codex", "a1");
    fs::write(Path::new(&vb).join("other.txt"), "x\n").unwrap();
    agentvc(w, &["snapshot", "a3", "--meta", "tests=pass"]);

    let v = agentvc(
        w,
        &[
            "log",
            "--task",
            "t1",
            "--touched",
            "x.py",
            "--meta",
            "tests=pass",
        ],
    );
    let ids: Vec<i64> = v["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [2]);
    let v = agentvc(w, &["log", "--actor", "agent:codex", "--since", "1h"]);
    assert_eq!(v["rows"][0]["id"], 3, "{v}");
    let v = agentvc(w, &["log", "--since", "soon"]);
    assert_eq!(v["error"]["code"], "bad_query", "{v}");

    // Inside a2's view: blame includes unsnapshotted work.
    fs::write(Path::new(&va).join("x.py"), "one\nTWO\nthree\n").unwrap();
    let v = agentvc(Path::new(&va), &["blame", "x.py"]);
    let kinds: Vec<&str> = v["blame"]["lines"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|l| l["origin"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["git", "snapshot", "working"]);
    assert_eq!(v["blame"]["lines"][1]["origin"]["attempt"], 2);
    let text = agentvc_text(w, &["blame", "x.py", "a2", "--no-working"]);
    assert!(text.contains("agent:claude"), "{text}");
    assert!(!text.contains("three"), "{text}");
}

/// Two people on two machines share a space (#77): actions carry their
/// names, `sync` merges what the other added, and a status both changed is
/// a `sync_conflict` naming the attempt and both values.
#[test]
fn two_people_sync_one_space() {
    let tmp = tempdir();
    let remote = tmp.path().join("remote.git");
    git(
        tmp.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    let ana = tmp.path().join("ana");
    git(
        tmp.path(),
        &["init", "-q", "-b", "main", ana.to_str().unwrap()],
    );
    git(&ana, &["config", "user.name", "Ana Lee"]);
    std::fs::write(ana.join("lib.rs"), "fn f() {}\n").unwrap();
    git(&ana, &["add", "-A"]);
    git(&ana, &["commit", "-q", "-m", "base"]);
    git(&ana, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&ana, &["push", "-q", "origin", "main"]);
    assert_eq!(agentvc(&ana, &["init", "--no-prepare"])["ok"], true);
    agentvc(&ana, &["task", "new", "goal"]);
    for actor in ["agent:x", "agent:y"] {
        let v = agentvc(
            &ana,
            &[
                "fork",
                "--task",
                "t1",
                "--from",
                "a1",
                "--actor",
                actor,
                "--backend",
                "copy",
            ],
        );
        assert_eq!(v["ok"], true, "{v}");
    }
    // A person forking is themselves, from git config or `user.name`.
    let v = agentvc(
        &ana,
        &["fork", "--task", "t1", "--from", "a1", "--backend", "copy"],
    );
    assert_eq!(v["fork"]["attempt"]["actor"], "human:ana-lee", "{v}");
    assert_eq!(agentvc(&ana, &["sync"])["ok"], true);

    let bo = tmp.path().join("bo");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            bo.to_str().unwrap(),
        ],
    );
    let v = agentvc(&bo, &["init", "--from-remote", "--no-prepare"]);
    assert_eq!(v["ok"], true, "{v}");
    // Bo's name is this machine's setting; it doesn't travel with the space.
    agentvc(&bo, &["config", "user.name", "Bo"]);

    agentvc(&ana, &["abandon", "a2", "--reason", "ana: no"]);
    agentvc(&bo, &["mark", "a3", "passed"]);
    agentvc(
        &bo,
        &[
            "fork",
            "--task",
            "t1",
            "--from",
            "a1",
            "--actor",
            "agent:bo",
            "--backend",
            "copy",
        ],
    );
    assert_eq!(agentvc(&ana, &["sync"])["ok"], true);
    let v = agentvc(&bo, &["sync"]);
    assert!(
        v["sync"]["git"]["merged"]["updated"].as_u64().unwrap() > 0,
        "{v}"
    );
    assert_eq!(agentvc(&ana, &["sync"])["ok"], true);
    let outline = |dir: &Path| {
        let mut v: Vec<(String, String)> = agentvc(dir, &["log"])["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    a["actor"].as_str().unwrap().into(),
                    a["status"].as_str().unwrap().into(),
                )
            })
            .collect();
        v.sort();
        v
    };
    assert_eq!(outline(&ana), outline(&bo));
    assert!(outline(&ana).contains(&("agent:bo".into(), "exploring".into())));
    assert!(outline(&ana).contains(&("agent:x".into(), "abandoned".into())));
    assert!(outline(&ana).contains(&("agent:y".into(), "passed".into())));
    // Who did what is in the operation log on both machines.
    let ops = agentvc(&ana, &["op", "log"]).to_string();
    assert!(
        ops.contains("human:ana-lee") && ops.contains("human:bo"),
        "{ops}"
    );

    // Both close a3 differently.
    agentvc(&ana, &["abandon", "a3", "--reason", "dup"]);
    agentvc(&bo, &["promote", "a3"]);
    assert_eq!(agentvc(&bo, &["sync"])["ok"], true);
    let v = agentvc(&ana, &["sync"]);
    assert_eq!(v["error"]["code"], "sync_conflict", "{v}");
    assert_eq!(v["error"]["conflicts"][0]["what"], "a3");
    assert_eq!(v["error"]["conflicts"][0]["ours"], "abandoned");
    assert_eq!(v["error"]["conflicts"][0]["theirs"], "promoted");
    let v = agentvc(&ana, &["sync", "--prefer", "theirs"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        agentvc(&ana, &["show", "a3"])["attempt"]["status"],
        "promoted"
    );
}

#[test]
fn pr_refresh_brings_checks_reviews_comments_and_the_merge_back() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    agentvc(&w, &["init", "--no-prepare"]);
    agentvc(&w, &["task", "new", "make it 2"]);
    let v = agentvc(&w, &["fork", "--task", "t1", "--actor", "agent:one"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(Path::new(&view).join("lib.rs"), "2\n").unwrap();
    agentvc(&w, &["promote", "a2"]);

    let (api, _log) = fake_github();
    let run = |args: &[&str]| -> Value {
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .arg("--json")
            .arg("-C")
            .arg(&w)
            .args(args)
            .env("GITHUB_TOKEN", "test-token")
            .env("AGENTVC_GITHUB_API", &api)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr)))
    };
    let v = run(&["pr", "a2", "--repo", "acme/widget", "--no-sync"]);
    assert_eq!(v["ok"], true, "{v}");

    // Before any refresh the PR is listed as open, not refreshed yet.
    let st = run(&["status"]);
    assert_eq!(
        st["status"]["open_prs"][0]["attempts"],
        serde_json::json!([2])
    );
    assert!(st["status"]["open_prs"][0]["feedback"].is_null());

    let v = run(&["pr", "--refresh", "a2"]);
    assert_eq!(v["ok"], true, "{v}");
    let f = &v["refreshed"][0]["feedback"];
    assert_eq!(f["state"], "open");
    assert_eq!(f["checks"]["state"], "fail");
    assert_eq!(f["checks"]["failing"], serde_json::json!(["rust"]));
    assert_eq!(f["decision"], "changes_requested");
    assert_eq!(f["unresolved"], 1);

    let st = run(&["status", "a2"]);
    assert_eq!(st["status"]["pr"]["unresolved"], 1);
    assert_eq!(st["status"]["pr"]["threads"][0]["path"], "lib.rs");

    // The next agent, in a fork of a2, gets the review.
    let v = run(&["fork", "--from", "a2", "--actor", "agent:two"]);
    assert_eq!(v["fork"]["review"]["unresolved"], 1, "{v}");
    assert_eq!(v["fork"]["review"]["decision"], "changes_requested");
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .arg("-C")
        .arg(&w)
        .args(["comments", "a3"])
        .output()
        .unwrap();
    let md = String::from_utf8_lossy(&out.stdout);
    assert!(md.contains("## Changes requested by ana"), "{md}");
    assert!(
        md.contains("## lib.rs:1\n\n**ana**: Off by one here"),
        "{md}"
    );

    // Merged: the merge commit is recorded once and the PR leaves status.
    PR_MERGED.store(true, std::sync::atomic::Ordering::SeqCst);
    let v = run(&["pr", "--refresh"]);
    assert_eq!(v["refreshed"][0]["newly_merged"], true, "{v}");
    assert_eq!(v["refreshed"][0]["feedback"]["merge_commit"], "abc123merge");
    let st = run(&["status"]);
    assert_eq!(st["status"]["open_prs"], serde_json::json!([]));
    let v = run(&["pr", "--refresh"]);
    assert_eq!(v["refreshed"], serde_json::json!([]));
    PR_MERGED.store(false, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn annotate_and_check_show_up_in_show_and_log() {
    let tmp = tempdir();
    let w = tmp.path();
    fs::write(w.join("a.txt"), "one\n").unwrap();
    agentvc(w, &["init"]);
    agentvc(w, &["task", "new", "demo"]);
    let v = agentvc(w, &["fork", "--task", "t1", "--actor", "agent:claude"]);
    let view = v["fork"]["attempt"]["view_path"]
        .as_str()
        .unwrap()
        .to_string();

    // From inside the view the agent records as itself.
    let v = agentvc(
        Path::new(&view),
        &[
            "annotate",
            "--model",
            "opus",
            "--cost-usd",
            "0.3",
            "--tokens-in",
            "1000",
            "--tokens-out",
            "200",
            "--note",
            "first pass",
        ],
    );
    assert_eq!(v["annotation"]["actor"], "agent:claude");
    agentvc(
        w,
        &[
            "annotate",
            "a2",
            "--cost-usd",
            "0.12",
            "--transcript",
            "https://example.com/t/1",
        ],
    );
    let v = agentvc(w, &["annotate", "a2"]);
    assert_eq!(v["error"]["code"], "bad_annotation");

    let v = agentvc(
        w,
        &[
            "check",
            "a2",
            "--",
            "echo",
            "test result: ok. 7 passed; 0 failed; 0 ignored",
        ],
    );
    assert_eq!(v["check"]["passed"], true, "{v}");
    assert_eq!(v["check"]["tests"]["passed"], 7);
    assert_eq!(v["status"], "passed");
    assert_eq!(v["cached"], false);
    let v = agentvc(
        w,
        &[
            "check",
            "a2",
            "--",
            "echo",
            "test result: ok. 7 passed; 0 failed; 0 ignored",
        ],
    );
    assert_eq!(v["cached"], true);

    let v = agentvc(w, &["show", "a2"]);
    assert!((v["agent"]["cost_usd"].as_f64().unwrap() - 0.42).abs() < 1e-9);
    assert_eq!(v["agent"]["tokens_in"], 1000);
    assert_eq!(v["agent"]["notes"][0]["text"], "first pass");
    assert_eq!(v["agent"]["transcripts"][0], "https://example.com/t/1");
    assert_eq!(v["attempt"]["model"], "opus");
    assert_eq!(v["checks"][0]["stale"], false);

    // A check result is metadata for `log`: `--meta tests=pass`.
    let v = agentvc(w, &["log", "--meta", "tests=pass"]);
    assert_eq!(v["rows"][0]["id"], 2);
    assert!((v["rows"][0]["cost_usd"].as_f64().unwrap() - 0.42).abs() < 1e-9);

    // After a change, the result is stale until checked again.
    fs::write(Path::new(&view).join("a.txt"), "two\n").unwrap();
    agentvc(w, &["snapshot", "a2"]);
    let v = agentvc(w, &["show", "a2"]);
    assert_eq!(v["checks"][0]["stale"], true);
    let v = agentvc(
        w,
        &["check", "a2", "--name", "lint", "--no-mark", "--", "exit 3"],
    );
    assert_eq!(v["check"]["exit_code"], 3);
    assert_eq!(v["status"], "passed");

    let text = Command::cargo_bin("agentvc")
        .unwrap()
        .arg("-C")
        .arg(w)
        .args(["log"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.contains("lint:fail tests:pass? $0.42"), "{text}");
}

/// `agentvc` with a private `$AGENTVC_HOME`, so the checkouts registry is
/// the test's own.
fn agentvc_home(home: &Path, dir: &Path, args: &[&str]) -> Value {
    let out = Command::cargo_bin("agentvc")
        .unwrap()
        .env("AGENTVC_HOME", home)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .arg("--json")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "bad json from {args:?}: {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

#[test]
fn clones_of_one_repo_share_a_space_of_workspaces() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let origin = tmp.path().join("origin.git");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let seed = tmp.path().join("seed");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "seed"]);
    fs::write(seed.join("README"), "hi\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "init"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    let a = tmp.path().join("mono-1");
    let b = tmp.path().join("mono-2");
    for d in ["mono-1", "mono-2"] {
        git(tmp.path(), &["clone", "--quiet", "origin.git", d]);
    }
    fs::write(a.join("a.txt"), "a\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "feat-a", "-a", "-m", "a"]);
    assert_eq!(r["ok"], true, "{r}");
    fs::write(b.join("b.txt"), "b\n").unwrap();
    let r = agentvc_home(&home, &b, &["stack", "create", "feat-b", "-a", "-m", "b"]);
    assert_eq!(r["ok"], true, "{r}");

    // Both checkouts join the space named after their remote.
    let s = agentvc_home(&home, &b, &["workspace", "space"]);
    let want = agentvc_core::view::canonical(&origin)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(s["space"], want.as_str(), "{s}");
    assert_eq!(s["source"], "remote");
    let l = agentvc_home(&home, &a, &["workspace", "ls"]);
    assert_eq!(l["space"], want.as_str(), "{l}");
    let ws = l["workspaces"].as_array().unwrap();
    assert_eq!(ws.len(), 2, "{l}");
    let (mine, theirs) = (&ws[0], &ws[1]);
    assert_eq!(mine["here"], true);
    assert_eq!(mine["other_checkout"], false);
    assert_eq!(theirs["other_checkout"], true);
    assert_eq!(theirs["name"], "mono-2");
    assert_eq!(theirs["branches"][0]["name"], "feat-b");
    let bid = theirs["id"].as_str().unwrap().to_string();

    // Edits reach the other checkout's stack.
    let r = agentvc_home(
        &home,
        &a,
        &["stack", "rename", "feat-b", "feat-b2", "--workspace", &bid],
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(git(&b, &["branch", "--show-current"]), "feat-b2");

    // A branch can be handed to another clone of the space (#205): its
    // commits are copied there and its stack record moves.
    let tip = git(&a, &["rev-parse", "feat-a"]);
    let r = agentvc_home(&home, &a, &["stack", "give", "feat-a", "--to", &bid]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["moved"][0], "feat-a", "{r}");
    assert_eq!(git(&b, &["rev-parse", "feat-a"]), tip);
    let lb = agentvc_home(&home, &b, &["stack", "log"]);
    let names: Vec<&str> = lb["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"feat-a"), "{lb}");
    let la = agentvc_home(&home, &a, &["stack", "log"]);
    assert!(la["branches"].as_array().unwrap().is_empty(), "{la}");
    // ...but not to a checkout of another space.
    let other = tmp.path().join("other");
    git(tmp.path(), &["init", "--quiet", "-b", "main", "other"]);
    fs::write(other.join("o"), "o\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "--quiet", "-m", "o"]);
    let r = agentvc_home(&home, &b, &["stack", "give", "feat-a", "--to", "../other"]);
    assert_eq!(r["error"]["code"], "other_repository", "{r}");

    // A checkout can leave for a space of its own.
    let s = agentvc_home(&home, &b, &["workspace", "space", "solo"]);
    assert_eq!(s["space"], "solo");
    assert_eq!(s["source"], "config");
    let l = agentvc_home(&home, &a, &["workspace", "ls"]);
    assert_eq!(l["workspaces"].as_array().unwrap().len(), 1, "{l}");
    let s = agentvc_home(&home, &b, &["workspace", "space", "--reset"]);
    assert_eq!(s["checkouts"].as_array().unwrap().len(), 1, "{s}");
}

#[test]
fn stack_get_moves_a_stack_another_checkout_here_tracks() {
    // #275: `stack get` of a stack that another clone on this machine still
    // tracks moves it instead of making a second copy that also restacks
    // and pushes; a stack tracked twice anyway is flagged and held.
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let seed = tmp.path().join("seed");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "seed"]);
    fs::write(seed.join("README"), "hi\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "init"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    let a = tmp.path().join("mono-1");
    let b = tmp.path().join("mono-2");
    for d in ["mono-1", "mono-2"] {
        git(tmp.path(), &["clone", "--quiet", "origin.git", d]);
    }
    fs::write(b.join("one.txt"), "1\n").unwrap();
    let r = agentvc_home(&home, &b, &["stack", "create", "one", "-a", "-m", "one"]);
    assert_eq!(r["ok"], true, "{r}");
    fs::write(b.join("two.txt"), "2\n").unwrap();
    let r = agentvc_home(&home, &b, &["stack", "create", "two", "-a", "-m", "two"]);
    assert_eq!(r["ok"], true, "{r}");
    git(&b, &["checkout", "--quiet", "--detach", "main"]);

    // By branch: the whole stack moves to mono-1.
    let r = agentvc_home(&home, &a, &["stack", "get", "two"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["moved"], serde_json::json!(["one", "two"]), "{r}");
    let la = agentvc_home(&home, &a, &["stack", "log"]);
    assert_eq!(la["branches"].as_array().unwrap().len(), 2, "{la}");
    assert!(la["branches"][0].get("also_tracked_in").is_none(), "{la}");
    let lb = agentvc_home(&home, &b, &["stack", "log"]);
    assert!(lb["branches"].as_array().unwrap().is_empty(), "{lb}");
    assert_eq!(
        git(&a, &["rev-parse", "two"]),
        git(&b, &["rev-parse", "two"])
    );

    // Tracked twice anyway (older versions copied): both say so, and
    // restack leaves it alone in each until one lets go.
    let r = agentvc_home(&home, &b, &["stack", "adopt", "one"]);
    assert_eq!(r["ok"], true, "{r}");
    let la = agentvc_home(&home, &a, &["stack", "log"]);
    let one = &la["branches"][0];
    assert_eq!(one["name"], "one");
    assert_eq!(
        one["also_tracked_in"]
            .as_str()
            .map(|p| p.ends_with("mono-2")),
        Some(true),
        "{la}"
    );
    fs::write(seed.join("main.txt"), "m\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "trunk moves"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    let before = git(&a, &["rev-parse", "two"]);
    let r = agentvc_home(&home, &a, &["stack", "sync"]);
    assert_eq!(r["ok"], true, "{r}");
    let held: Vec<&str> = r["restack"]["held"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|h| h["branch"].as_str().unwrap())
        .collect();
    assert_eq!(held, vec!["one", "two"], "{r}");
    assert_eq!(git(&a, &["rev-parse", "two"]), before);

    // Getting it again settles it: one copy, here.
    let r = agentvc_home(&home, &a, &["stack", "get", "one"]);
    assert_eq!(r["ok"], true, "{r}");
    let lb = agentvc_home(&home, &b, &["stack", "log"]);
    assert!(lb["branches"].as_array().unwrap().is_empty(), "{lb}");
    let r = agentvc_home(&home, &a, &["stack", "sync"]);
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["restack"].get("held").is_none(), "{r}");
    assert_ne!(git(&a, &["rev-parse", "two"]), before, "{r}");
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

#[test]
fn a_clone_of_a_folder_on_a_feature_branch_is_on_trunk_and_copies_get_own_ids() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let a = tmp.path().join("mono-1");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "mono-1"]);
    fs::write(a.join("README"), "hi\n").unwrap();
    git(&a, &["add", "-A"]);
    git(&a, &["commit", "--quiet", "-m", "init"]);
    git(&a, &["push", "--quiet", "origin", "HEAD:main"]);
    // The folder is on a pushed feature branch, with an unpushed one too.
    fs::write(a.join("b.txt"), "b\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "fix-b", "-a", "-m", "b"]);
    assert_eq!(r["ok"], true, "{r}");
    git(&a, &["push", "--quiet", "-u", "origin", "fix-b"]);
    fs::write(a.join("c.txt"), "c\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "local-c", "-a", "-m", "c"]);
    assert_eq!(r["ok"], true, "{r}");

    // #205: the new clone's origin/HEAD and trunk are the source's trunk,
    // not what the source had checked out.
    let r = agentvc_home(
        &home,
        &a,
        &["workspace", "new", "../mono-4", "--clone", "--seed", "off"],
    );
    assert_eq!(r["ok"], true, "{r}");
    let d = tmp.path().join("mono-4");
    assert_eq!(
        git(&d, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/main"
    );
    assert_eq!(git(&d, &["branch", "--show-current"]), "main");
    assert_eq!(git(&d, &["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(
        git(&d, &["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "origin/main"
    );
    // Only the real remote's branches, none of the source's local ones.
    let remotes = git(&d, &["for-each-ref", "--format=%(refname)", "refs/remotes"]);
    assert!(!remotes.contains("local-c"), "{remotes}");
    let l = agentvc_home(&home, &d, &["stack", "log"]);
    assert_eq!(l["trunk"], "main", "{l}");
    assert_eq!(l["base_ref"], "origin/main", "{l}");
    let state: Value =
        serde_json::from_str(&fs::read_to_string(d.join(".git/agentvc/stack.json")).unwrap())
            .unwrap();
    assert_eq!(state["trunk"], "main", "{state}");

    // #205: a `cp -r` of a folder is a new workspace with its own id; the
    // original keeps its id and name.
    let before = agentvc_home(&home, &a, &["workspace", "ls"]);
    let id_of = |l: &Value, name: &str| {
        l["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == name)
            .map(|w| w["id"].as_str().unwrap().to_string())
    };
    let a_id = id_of(&before, "mono-1").expect("listed");
    let copy = tmp.path().join("mono-5");
    copy_dir(&a, &copy);
    let l = agentvc_home(&home, &copy, &["workspace", "ls"]);
    let ids: Vec<&str> = l["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap())
        .collect();
    let mut uniq = ids.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), ids.len(), "{l}");
    assert_eq!(id_of(&l, "mono-1"), Some(a_id.clone()), "{l}");
    let c_id = id_of(&l, "mono-5").expect("the copy is named after its folder");
    assert_ne!(c_id, a_id);
    let la = agentvc_home(&home, &a, &["workspace", "ls"]);
    assert_eq!(id_of(&la, "mono-1"), Some(a_id.clone()), "{la}");
    assert_eq!(id_of(&la, "mono-5"), Some(c_id.clone()), "{la}");

    // A folder that was moved keeps its id.
    let moved = tmp.path().join("mono-6");
    fs::rename(&copy, &moved).unwrap();
    let l = agentvc_home(&home, &moved, &["workspace", "ls"]);
    let here = l["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["here"] == true)
        .cloned()
        .unwrap();
    assert_eq!(here["id"], c_id.as_str(), "{l}");
}

#[test]
fn space_holds_workspaces_and_says_where_each_lives() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "mono.git"],
    );
    let a = tmp.path().join("mono");
    git(tmp.path(), &["clone", "--quiet", "mono.git", "mono"]);
    fs::write(a.join("README"), "hi\n").unwrap();
    git(&a, &["add", "-A"]);
    git(&a, &["commit", "--quiet", "-m", "init"]);
    git(&a, &["push", "--quiet", "origin", "HEAD:main"]);
    git(&a, &["fetch", "--quiet"]);

    // The space has a stable id and a name from its key.
    let s = agentvc_home(&home, &a, &["space"]);
    assert_eq!(s["space"]["name"], "mono", "{s}");
    let id = s["space"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with('s') && id.len() == 9, "{s}");

    // A new worktree and a new clone both say which space they joined.
    let r = agentvc_home(&home, &a, &["workspace", "new", "../mono-wt"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["space"]["id"], id.as_str(), "{r}");
    assert_eq!(r["kind"], "worktree");
    assert_eq!(r["workspace"]["name"], "mono-wt");
    let r = agentvc_home(
        &home,
        &a,
        &[
            "workspace",
            "new",
            "--clone",
            "../mono-b",
            "--name",
            "build-b",
        ],
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["space"]["id"], id.as_str(), "{r}");
    assert_eq!(r["workspace"]["name"], "build-b");
    assert!(tmp.path().join("mono-b/README").exists());
    let r = agentvc_home(&home, &a, &["workspace", "new", "../mono-wt"]);
    assert_eq!(r["error"]["code"], "dir_exists", "{r}");
    let r = agentvc_home(
        &home,
        &a,
        &["workspace", "new", "../other", "--name", "build-b"],
    );
    assert_eq!(r["error"]["code"], "name_taken", "{r}");

    // Every workspace says its folder and machine; the space groups them.
    let l = agentvc_home(&home, &a, &["workspace", "ls"]);
    assert_eq!(l["space_info"]["id"], id.as_str(), "{l}");
    let ws = l["workspaces"].as_array().unwrap();
    assert_eq!(ws.len(), 3, "{l}");
    for w in ws {
        assert_eq!(w["machine"], l["machine"], "{w}");
        assert_eq!(w["this_machine"], true, "{w}");
        assert!(w["folder"].as_str().unwrap().ends_with(
            Path::new(w["path"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        ));
    }
    let s = agentvc_home(&home, &a, &["space", "show"]);
    let groups = s["checkouts"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{s}");
    assert_eq!(groups[0]["workspaces"].as_array().unwrap().len(), 2, "{s}");

    // Renaming keeps the id; the other checkout sees the new name.
    let r = agentvc_home(&home, &a, &["space", "name", "monorepo"]);
    assert_eq!(r["space"]["name"], "monorepo", "{r}");
    assert_eq!(r["space"]["id"], id.as_str());
    let b = tmp.path().join("mono-b");
    let s = agentvc_home(&home, &b, &["space"]);
    assert_eq!(s["space"]["name"], "monorepo", "{s}");
    let all = agentvc_home(&home, &b, &["space", "ls"]);
    assert_eq!(all["spaces"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all["here"], id.as_str());
    let r = agentvc_home(&home, &a, &["space", "name", "--reset"]);
    assert_eq!(r["space"]["name"], "mono", "{r}");

    // `space join` is `workspace space` under its new name.
    let s = agentvc_home(&home, &b, &["space", "join", "solo"]);
    assert_eq!(s["space"], "solo", "{s}");
    assert_eq!(s["space_info"]["name"], "solo");
}

#[test]
fn folders_of_one_github_repo_are_separate_workspaces_in_one_or_more_spaces() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "mono.git"],
    );
    let seed = tmp.path().join("seed");
    git(tmp.path(), &["clone", "--quiet", "mono.git", "seed"]);
    fs::write(seed.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "--quiet", "-m", "init"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    // Two folders, both called `mono`, of one GitHub repo (ssh and https).
    for d in ["a", "b"] {
        fs::create_dir(tmp.path().join(d)).unwrap();
        git(
            &tmp.path().join(d),
            &["clone", "--quiet", "../mono.git", "mono"],
        );
    }
    let a = tmp.path().join("a/mono");
    let b = tmp.path().join("b/mono");
    git(
        &a,
        &["remote", "set-url", "origin", "git@github.com:o/mono.git"],
    );
    git(
        &b,
        &["remote", "set-url", "origin", "https://github.com/o/mono"],
    );
    let sa = agentvc_home(&home, &a, &["space"]);
    let sb = agentvc_home(&home, &b, &["space"]);
    assert_eq!(sa["space"]["key"], "github.com/o/mono", "{sa}");
    assert_eq!(sa["space"]["id"], sb["space"]["id"]);

    // Separate workspaces, with names unique in the space.
    let l = agentvc_home(&home, &a, &["workspace", "ls"]);
    let ws = l["workspaces"].as_array().unwrap();
    assert_eq!(ws.len(), 2, "{l}");
    assert_ne!(ws[0]["id"], ws[1]["id"]);
    let mut names: Vec<&str> = ws.iter().map(|w| w["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["mono", "mono-2"], "{l}");
    // The older folder keeps the name, even when both were first seen in
    // the same second.
    let here = ws.iter().find(|w| w["here"] == true).unwrap();
    assert_eq!(here["name"], "mono", "{l}");
    // ...and the same names seen from the other folder.
    let l2 = agentvc_home(&home, &b, &["workspace", "ls"]);
    let mut names2: Vec<&str> = l2["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect();
    names2.sort();
    assert_eq!(names2, names);

    // A worktree is a workspace of its clone; it can't pick another space.
    let r = agentvc_home(&home, &a, &["workspace", "new", "../wt", "--space", "x"]);
    assert_eq!(r["error"]["code"], "worktree_space", "{r}");
    // Build and dependency folders come along (copied here: tmp has no
    // copy-on-write); tracked files never do.
    fs::create_dir_all(a.join("target/debug")).unwrap();
    fs::write(a.join("target/debug/app"), "bin").unwrap();
    fs::create_dir_all(a.join("pkg/web/node_modules/x")).unwrap();
    fs::write(a.join("pkg/web/node_modules/x/i.js"), "x").unwrap();
    let r = agentvc_home(&home, &a, &["workspace", "new", "../wt", "--seed", "copy"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["kind"], "worktree");
    let wt = tmp.path().join("a/wt");
    assert_eq!(
        fs::read_to_string(wt.join("target/debug/app")).unwrap(),
        "bin"
    );
    assert!(wt.join("pkg/web/node_modules/x/i.js").exists(), "{r}");
    let seeded: Vec<&str> = r["seeded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["path"].as_str().unwrap())
        .collect();
    assert_eq!(seeded, ["target", "pkg/web/node_modules"], "{r}");
    let r = agentvc_home(
        &home,
        &a,
        &["workspace", "new", "../wt-bare", "--seed", "off"],
    );
    assert!(r["seeded"].as_array().unwrap().is_empty(), "{r}");
    assert!(!tmp.path().join("a/wt-bare/target").exists());

    // A clone made from this folder points at the real remote, has only the
    // trunk, and joins the same space; with --space, another one.
    let r = agentvc_home(
        &home,
        &a,
        &[
            "workspace",
            "new",
            "--clone",
            "../../c/mono",
            "--seed",
            "off",
        ],
    );
    assert_eq!(r["ok"], true, "{r}");
    let c = tmp.path().join("c/mono");
    assert_eq!(r["space"]["id"], sa["space"]["id"], "{r}");
    assert_eq!(r["workspace"]["name"], "mono-3", "{r}");
    let url = git(&c, &["remote", "get-url", "origin"]);
    assert!(url.contains("github.com"), "{url}");
    assert_eq!(git(&c, &["branch", "--format=%(refname:short)"]), "main");
    assert!(c.join(".gitignore").exists());
    let r = agentvc_home(
        &home,
        &a,
        &[
            "workspace",
            "new",
            "--clone",
            "../../d/mono",
            "--space",
            "solo",
            "--seed",
            "off",
        ],
    );
    assert_eq!(r["space"]["key"], "solo", "{r}");
    assert_eq!(r["workspace"]["name"], "mono", "{r}");
    let l = agentvc_home(&home, &a, &["workspace", "ls"]);
    assert_eq!(l["workspaces"].as_array().unwrap().len(), 5, "{l}");
    let l = agentvc_home(&home, &tmp.path().join("d/mono"), &["workspace", "ls"]);
    assert_eq!(l["workspaces"].as_array().unwrap().len(), 1, "{l}");
}

#[test]
fn tool_worktrees_nest_under_their_folder_and_prune_keeps_work() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let repo = tmp.path().join("mono");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "mono"]);
    // Newer gits prune in the background, also a worktree still being made.
    git(&repo, &["config", "maintenance.auto", "false"]);
    fs::write(repo.join("README"), "hi\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    git(&repo, &["push", "--quiet", "origin", "HEAD:main"]);
    // Claude Code makes worktrees like these for its sub-agents.
    let wts = repo.join(".claude/worktrees");
    fs::create_dir_all(&wts).unwrap();
    fs::write(repo.join(".git/info/exclude"), ".claude/\n").unwrap();
    for (name, branch) in [
        ("agent-aaa", "wt-a"),
        ("agent-bbb", "wt-b"),
        ("agent-ccc", "wt-c"),
    ] {
        let p = wts.join(name);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                branch,
                p.to_str().unwrap(),
            ],
        );
    }
    // b has uncommitted work, c a commit only its own branch has.
    fs::write(wts.join("agent-bbb/new.txt"), "wip\n").unwrap();
    fs::write(wts.join("agent-ccc/c.txt"), "c\n").unwrap();
    git(&wts.join("agent-ccc"), &["add", "-A"]);
    git(&wts.join("agent-ccc"), &["commit", "--quiet", "-m", "c"]);
    // A plain worktree for an editor window is not a tool's.
    let plain = tmp.path().join("mono-window");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "win",
            plain.to_str().unwrap(),
        ],
    );

    let l = agentvc_home(&home, &repo, &["workspace", "ls"]);
    let ws = l["workspaces"].as_array().unwrap();
    assert_eq!(ws.len(), 5, "{l}");
    let main_id = ws.iter().find(|w| w["kind"] == "main").unwrap()["id"].clone();
    let tools: Vec<&Value> = ws.iter().filter(|w| w["tool"] == "Claude Code").collect();
    assert_eq!(tools.len(), 3, "{l}");
    assert!(tools.iter().all(|w| w["nested_in"] == main_id), "{l}");
    let win = ws.iter().find(|w| w["name"] == "mono-window").unwrap();
    assert!(
        win.get("tool").is_none() && win.get("nested_in").is_none(),
        "{win}"
    );

    // A dry run removes nothing.
    let r = agentvc_home(&home, &repo, &["workspace", "prune"]);
    assert_eq!(r["applied"], false, "{r}");
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&r["remove"]), ["agent-aaa"], "{r}");
    let mut kept = names(&r["keep"]);
    kept.sort();
    assert_eq!(kept, ["agent-bbb", "agent-ccc"], "{r}");
    assert!(wts.join("agent-aaa").exists());

    let r = agentvc_home(&home, &repo, &["workspace", "prune", "--yes"]);
    assert_eq!(r["applied"], true, "{r}");
    assert_eq!(names(&r["remove"]), ["agent-aaa"], "{r}");
    assert!(!wts.join("agent-aaa").exists());
    assert!(wts.join("agent-bbb/new.txt").exists());
    assert!(plain.exists());
    // Its branch stays.
    assert_eq!(git(&repo, &["branch", "--list", "wt-a"]).trim(), "wt-a");
    let l = agentvc_home(&home, &repo, &["workspace", "ls"]);
    assert_eq!(l["workspaces"].as_array().unwrap().len(), 4, "{l}");
}

/// Cloud-thread flow with no raw git (#184, #187): adopt a thread branch
/// while `origin/main` is stale, submit after its remote branch was deleted,
/// sync prunes, and `create --reset` restarts the branch on the new trunk.
#[test]
fn stack_thread_flow_needs_no_raw_git() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    git(
        tmp.path(),
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let origin = tmp.path().join("origin.git");
    let seed = tmp.path().join("seed");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "seed"]);
    for i in 1..=3 {
        fs::write(seed.join("README"), format!("{i}\n")).unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "--quiet", "-m", &format!("c{i}")]);
        if i == 1 {
            git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
        }
    }
    let w = tmp.path().join("w");
    git(tmp.path(), &["clone", "--quiet", "origin.git", "w"]);
    // main moves on; the thread branch is the new main, origin/main is stale.
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    git(
        &w,
        &[
            "fetch",
            "--quiet",
            origin.to_str().unwrap(),
            "main:claude/x",
        ],
    );
    git(&w, &["switch", "--quiet", "claude/x"]);

    let r = agentvc_home(&home, &w, &["stack", "adopt", "claude/x"]);
    assert_eq!(r["ok"], true, "{r}");
    let r = agentvc_home(&home, &w, &["stack", "log"]);
    assert_eq!(r["branches"][0]["commits"], 0, "{r}");
    let r = agentvc_home(&home, &w, &["stack", "sync"]);
    assert_eq!(r["merged"], serde_json::json!([]), "{r}");

    // Push, the remote branch is deleted (PR merged), push again.
    fs::write(w.join("x.txt"), "x\n").unwrap();
    let r = agentvc_home(&home, &w, &["stack", "modify", "-a", "-c", "-m", "x"]);
    assert_eq!(r["ok"], true, "{r}");
    let r = agentvc_home(&home, &w, &["stack", "submit", "--no-pr"]);
    assert_eq!(r["pushed"], serde_json::json!(["claude/x"]), "{r}");
    git(&origin, &["branch", "--quiet", "-D", "claude/x"]);
    fs::write(w.join("x.txt"), "y\n").unwrap();
    let r = agentvc_home(&home, &w, &["stack", "modify", "-a"]);
    assert_eq!(r["ok"], true, "{r}");
    let r = agentvc_home(&home, &w, &["stack", "submit", "--no-pr"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["pushed"], serde_json::json!(["claude/x"]), "{r}");

    // The PR is squash-merged and its branch deleted: sync prunes, then the
    // thread branch restarts on the latest trunk.
    git(&seed, &["fetch", "--quiet", "origin"]);
    git(&seed, &["merge", "--quiet", "--squash", "origin/claude/x"]);
    git(&seed, &["commit", "--quiet", "-m", "x (#1)"]);
    git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    git(&origin, &["branch", "--quiet", "-D", "claude/x"]);
    let r = agentvc_home(&home, &w, &["stack", "sync", "--keep-merged"]);
    assert_eq!(r["pruned"], serde_json::json!(["claude/x"]), "{r}");
    let r = agentvc_home(&home, &w, &["stack", "create", "claude/x", "--reset"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        git(&w, &["rev-parse", "claude/x"]),
        git(&w, &["rev-parse", "origin/main"])
    );
    let r = agentvc_home(&home, &w, &["stack", "log"]);
    assert_eq!(r["current"], "claude/x", "{r}");
    assert_eq!(r["branches"][0]["commits"], 0, "{r}");
}

/// A repo with `main` pushed to origin and a clone `a` (#202).
fn undo_repo(tmp: &Path) -> std::path::PathBuf {
    git(
        tmp,
        &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
    );
    let a = tmp.join("a");
    git(tmp, &["clone", "--quiet", "origin.git", "a"]);
    // Newer gits prune in the background, also a worktree still being made.
    git(&a, &["config", "maintenance.auto", "false"]);
    fs::write(a.join("README"), "hi\n").unwrap();
    git(&a, &["add", "-A"]);
    git(&a, &["commit", "--quiet", "-m", "init"]);
    git(&a, &["push", "--quiet", "origin", "HEAD:main"]);
    git(&a, &["fetch", "--quiet"]);
    a
}

#[test]
fn stack_undo_never_takes_a_branch_back_from_another_window() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let a = undo_repo(tmp.path());
    let c = tmp.path().join("c");
    git(
        &a,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            c.to_str().unwrap(),
        ],
    );
    let r = agentvc_home(&home, &a, &["stack", "create", "x", "-m", "x"]);
    assert_eq!(r["ok"], true, "{r}");
    let r = agentvc_home(&home, &a, &["stack", "give", "x", "--to", "../c"]);
    assert_eq!(r["ok"], true, "{r}");
    git(&a, &["switch", "--quiet", "--detach"]);
    let r = agentvc_home(&home, &c, &["stack", "checkout", "x"]);
    assert_eq!(r["ok"], true, "{r}");
    let tip = git(&a, &["rev-parse", "x"]);

    // The give is the newest step, and x is checked out over there.
    let r = agentvc_home(&home, &a, &["stack", "undo"]);
    assert_eq!(r["error"]["code"], "undo_owned_elsewhere", "{r}");
    // Reaching past it to the create is refused too.
    let r = agentvc_home(&home, &a, &["stack", "undo", "1"]);
    assert_eq!(r["error"]["code"], "undo_not_newest", "{r}");
    assert_eq!(r["error"]["later"][0]["command"], "give x --to ../c");
    assert_eq!(git(&a, &["rev-parse", "x"]), tip);
    assert_eq!(git(&c, &["branch", "--show-current"]), "x");
    let l = agentvc_home(&home, &c, &["stack", "log"]);
    assert_eq!(l["branches"][0]["name"], "x", "{l}");
    assert_eq!(l["branches"][0]["tip"], tip.as_str(), "{l}");

    // Once c lets go of the checkout, undo takes x back, and redo gives it
    // again.
    git(&c, &["switch", "--quiet", "--detach"]);
    let r = agentvc_home(&home, &a, &["stack", "undo"]);
    assert_eq!(r["ok"], true, "{r}");
    let l = agentvc_home(&home, &c, &["stack", "log"]);
    assert_eq!(l["branches"].as_array().unwrap().len(), 0, "{l}");
    let l = agentvc_home(&home, &a, &["stack", "log"]);
    assert_eq!(l["branches"][0]["name"], "x", "{l}");
    let entry = r["entry"].as_u64().unwrap().to_string();
    let r = agentvc_home(&home, &a, &["stack", "undo", &entry]);
    assert_eq!(r["ok"], true, "{r}");
    let l = agentvc_home(&home, &c, &["stack", "log"]);
    assert_eq!(l["branches"][0]["name"], "x", "{l}");
    assert_eq!(git(&a, &["rev-parse", "x"]), tip);
}

#[test]
fn stack_undo_of_an_older_step_is_refused_while_later_ones_stand() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let a = undo_repo(tmp.path());
    fs::write(a.join("a1.txt"), "1\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "a1", "-a", "-m", "a1"]);
    assert_eq!(r["ok"], true, "{r}");
    fs::write(a.join("a1.txt"), "2\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "modify", "-a"]);
    assert_eq!(r["ok"], true, "{r}");
    git(&a, &["branch", "other", "origin/main"]);
    let r = agentvc_home(&home, &a, &["stack", "adopt", "other"]);
    assert_eq!(r["ok"], true, "{r}");
    let r = agentvc_home(&home, &a, &["stack", "create", "b1", "-m", "b1"]);
    assert_eq!(r["ok"], true, "{r}");
    let before = agentvc_home(&home, &a, &["stack", "log"]);
    let head = git(&a, &["branch", "--show-current"]);

    let r = agentvc_home(&home, &a, &["stack", "undo", "2"]);
    assert_eq!(r["error"]["code"], "undo_not_newest", "{r}");
    let later: Vec<u64> = r["error"]["later"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_u64().unwrap())
        .collect();
    assert_eq!(later, vec![4, 3], "{r}");
    let msg = r["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("create b1") && msg.contains("adopt other"),
        "{msg}"
    );
    // Nothing changed.
    assert_eq!(agentvc_home(&home, &a, &["stack", "log"]), before);
    assert_eq!(git(&a, &["branch", "--show-current"]), head);

    // Walking back one at a time still works.
    for _ in 0..3 {
        let r = agentvc_home(&home, &a, &["stack", "undo"]);
        assert_eq!(r["ok"], true, "{r}");
    }
    assert_eq!(git(&a, &["show", "a1:a1.txt"]), "1");
    // Undoing the adopt only stopped tracking the branch.
    assert_eq!(
        git(&a, &["rev-parse", "other"]),
        git(&a, &["rev-parse", "origin/main"])
    );
}

#[test]
fn stack_undo_of_a_commit_keeps_the_work_in_the_worktree() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let a = undo_repo(tmp.path());
    fs::write(a.join("work.txt"), "work\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "-a", "-m", "work"]);
    assert_eq!(r["ok"], true, "{r}");
    fs::write(a.join("work.txt"), "more work\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "modify", "-a"]);
    assert_eq!(r["ok"], true, "{r}");

    // Undoing the modify leaves its change uncommitted on the first commit.
    let r = agentvc_home(&home, &a, &["stack", "undo"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(git(&a, &["show", "work:work.txt"]), "work");
    assert_eq!(
        fs::read_to_string(a.join("work.txt")).unwrap(),
        "more work\n"
    );
    assert_eq!(git(&a, &["status", "--porcelain"]), "M  work.txt");

    // Undoing the create: the branch goes, the file stays, as a change.
    let r = agentvc_home(&home, &a, &["stack", "undo"]);
    assert_eq!(r["ok"], true, "{r}");
    assert!(git(&a, &["branch", "--list", "work"]).is_empty());
    assert_eq!(
        fs::read_to_string(a.join("work.txt")).unwrap(),
        "more work\n"
    );
    assert_eq!(git(&a, &["status", "--porcelain"]), "A  work.txt");

    // Redo commits it again, and the worktree is clean.
    let id = r["entry"].as_u64().unwrap().to_string();
    let r = agentvc_home(&home, &a, &["stack", "undo", &id]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(git(&a, &["branch", "--show-current"]), "work");
    assert_eq!(git(&a, &["show", "work:work.txt"]), "work");
    assert_eq!(git(&a, &["status", "--porcelain"]), "M  work.txt");
}

#[test]
fn stack_undo_reverses_a_restack_finished_with_continue() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let a = undo_repo(tmp.path());
    fs::write(a.join("f.txt"), "low\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "low", "-a", "-m", "low"]);
    assert_eq!(r["ok"], true, "{r}");
    fs::write(a.join("f.txt"), "high\n").unwrap();
    let r = agentvc_home(&home, &a, &["stack", "create", "high", "-a", "-m", "high"]);
    assert_eq!(r["ok"], true, "{r}");
    let low = git(&a, &["rev-parse", "low"]);
    let high = git(&a, &["rev-parse", "high"]);
    // Change low under high so restacking high conflicts.
    git(&a, &["switch", "--quiet", "low"]);
    fs::write(a.join("f.txt"), "low 2\n").unwrap();
    git(&a, &["commit", "--quiet", "-am", "low 2"]);
    let low2 = git(&a, &["rev-parse", "low"]);
    let r = agentvc_home(&home, &a, &["stack", "restack", "--keep-conflicts"]);
    assert_eq!(r["conflict"]["branch"], "high", "{r}");
    fs::write(a.join("f.txt"), "resolved\n").unwrap();
    git(&a, &["add", "f.txt"]);
    let r = agentvc_home(&home, &a, &["stack", "continue"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_ne!(git(&a, &["rev-parse", "high"]), high);

    let rows = agentvc_home(&home, &a, &["stack", "undo", "--list"]);
    assert_eq!(
        rows["entries"][0]["command"], "restack --keep-conflicts + continue",
        "{rows}"
    );
    let r = agentvc_home(&home, &a, &["stack", "undo"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(git(&a, &["rev-parse", "high"]), high);
    assert_eq!(git(&a, &["rev-parse", "low"]), low2);
    assert_ne!(low, low2);
}

/// PRs the stateful fake GitHub of [`fake_github_prs`] holds, by number - 1.
type Prs = std::sync::Arc<std::sync::Mutex<Vec<Value>>>;

/// A fake GitHub that keeps its PRs: `POST /pulls` opens one numbered from
/// 1, `GET /pulls?state=open&head=o:b` lists the open ones from branch `b`,
/// `GET`/`PATCH /pulls/N` read and update one. Tests merge a PR by editing
/// it in the returned list.
fn fake_github_prs() -> (String, Prs, RequestLog) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let prs: Prs = Default::default();
    let log: RequestLog = Default::default();
    let (state, seen) = (prs.clone(), log.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap().to_string();
            let path = parts.next().unwrap().replace("%2F", "/");
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap();
                    }
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock()
                .unwrap()
                .push((method.clone(), path.clone(), body.clone()));
            let mut prs = state.lock().unwrap();
            let pulls = "/repos/acme/widget/pulls";
            let number = |p: &str| -> Option<usize> {
                p.strip_prefix(pulls)?.strip_prefix('/')?.parse().ok()
            };
            let reply = match method.as_str() {
                "GET" if path == "/repos/acme/widget" => {
                    serde_json::json!({ "default_branch": "main" })
                }
                "GET" if path.starts_with(&format!("{pulls}?")) => {
                    let head = path
                        .split(['?', '&'])
                        .find_map(|kv| kv.strip_prefix("head=acme:"))
                        .unwrap_or_default()
                        .to_string();
                    let open = path.contains("state=open");
                    Value::from(
                        prs.iter()
                            .filter(|p| p["head"]["ref"] == head.as_str())
                            .filter(|p| !open || p["state"] == "open")
                            .cloned()
                            .collect::<Vec<_>>(),
                    )
                }
                "POST" if path == pulls => {
                    let n = prs.len() + 1;
                    let pr = serde_json::json!({
                        "number": n,
                        "html_url": format!("https://github.com/acme/widget/pull/{n}"),
                        "title": body["title"], "body": body["body"], "state": "open",
                        "merged": false, "merged_at": null, "merge_commit_sha": null,
                        "head": { "ref": body["head"], "sha": null },
                    });
                    prs.push(pr.clone());
                    pr
                }
                "GET" | "PATCH" if number(&path).is_some() => {
                    let pr = &mut prs[number(&path).unwrap() - 1];
                    if method == "PATCH" {
                        for (k, v) in body.as_object().unwrap() {
                            pr[k] = v.clone();
                        }
                    }
                    pr.clone()
                }
                _ => Value::Null,
            };
            drop(prs);
            let reply = reply.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    (base, prs, log)
}

/// A cloud thread may push only its own branch. After its first PR is
/// squash-merged, the branch still points at the old PR head; the next
/// `pr` continues it with a merge commit (new main first, old head
/// second), so the push fast-forwards without --force, and opens a new PR
/// (#213). Unmerged work on the branch still refuses with branch_exists.
#[test]
fn pr_continues_thread_branch_after_squash_merge() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    fs::write(w.join("other.rs"), "a\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["push", "-q", "origin", "main"]);
    // The thread's own branch, checked out in the main checkout.
    git(&w, &["checkout", "-q", "-b", "claude/x"]);
    git(&w, &["push", "-q", "origin", "claude/x"]);

    agentvc(&w, &["init"]);
    agentvc(&w, &["config", "pr.branch", "claude/x"]);
    let (api, prs, log) = fake_github_prs();
    let run = |args: &[&str]| -> Value {
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .arg("--json")
            .arg("-C")
            .arg(&w)
            .args(args)
            .env("GITHUB_TOKEN", "test-token")
            .env("AGENTVC_GITHUB_API", &api)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "bad json: {e}\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    };
    // A new task's attempt on the latest origin/main, with one file edited.
    let attempt = |task: &str, file: &str, text: &str| -> String {
        agentvc(&w, &["task", "new", task]);
        let t = format!(
            "t{}",
            agentvc(&w, &["task", "list"])["tasks"]
                .as_array()
                .unwrap()
                .len()
        );
        let v = agentvc(&w, &["fork", "--task", &t, "--from", "a1"]);
        let id = format!("a{}", v["fork"]["attempt"]["id"]);
        let view = v["fork"]["attempt"]["view_path"]
            .as_str()
            .unwrap()
            .to_string();
        let v = agentvc(&w, &["rebase", &id]);
        assert_eq!(v["ok"], true, "{v}");
        fs::write(Path::new(&view).join(file), text).unwrap();
        let v = agentvc(&w, &["promote", &id]);
        assert_eq!(v["ok"], true, "{v}");
        id
    };

    let a = attempt("first change", "lib.rs", "2\n");
    let v = run(&["pr", &a, "--no-sync"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["pr"]["number"], 1);
    assert!(v["pr"]["export"]["continued_from"].is_null(), "{v}");
    let old_head = git(&remote, &["rev-parse", "claude/x"]);
    assert_eq!(old_head, v["pr"]["export"]["commit"].as_str().unwrap());

    // GitHub squash-merges PR #1 onto main (plus an unrelated change), and
    // leaves the branch where it was.
    let gh = tmp.path().join("gh");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            gh.to_str().unwrap(),
        ],
    );
    git(&gh, &["merge", "-q", "--squash", "origin/claude/x"]);
    git(&gh, &["commit", "-q", "-m", "first change (#1)"]);
    let squash = git(&gh, &["rev-parse", "HEAD"]);
    fs::write(gh.join("other.rs"), "b\n").unwrap();
    git(&gh, &["commit", "-q", "-am", "someone else's change"]);
    git(&gh, &["push", "-q", "origin", "main"]);
    let new_main = git(&gh, &["rev-parse", "HEAD"]);
    {
        let mut prs = prs.lock().unwrap();
        prs[0]["state"] = "closed".into();
        prs[0]["merged"] = true.into();
        prs[0]["merged_at"] = "2026-11-27T00:00:00Z".into();
        prs[0]["merge_commit_sha"] = squash.clone().into();
        prs[0]["head"]["sha"] = old_head.clone().into();
    }

    // The next piece of work from the same thread: no --force needed.
    let b = attempt("second change", "new.rs", "new\n");
    let v = run(&["pr", &b, "--no-sync"]);
    assert_eq!(v["ok"], true, "{v}");
    let exp = &v["pr"]["export"];
    assert_eq!(exp["continued_from"]["head"], old_head.as_str(), "{v}");
    assert_eq!(exp["continued_from"]["pr"], 1, "{v}");
    assert_eq!(exp["continued_from"]["via"], "merged_pr", "{v}");
    assert_eq!(v["pr"]["number"], 2, "a new PR, not the merged one: {v}");
    assert_eq!(v["pr"]["updated"], false);
    let commit = exp["commit"].as_str().unwrap().to_string();
    // Pushed as a fast-forward of the old head.
    assert_eq!(git(&remote, &["rev-parse", "claude/x"]), commit);
    git(
        &remote,
        &["merge-base", "--is-ancestor", &old_head, &commit],
    );
    assert_eq!(git(&w, &["rev-parse", &format!("{commit}^1")]), new_main);
    assert_eq!(git(&w, &["rev-parse", &format!("{commit}^2")]), old_head);
    // The tree is the attempt's own; the PR's diff against main is only
    // the new work.
    let tree = git(&w, &["rev-parse", &format!("{commit}^{{tree}}")]);
    assert_eq!(tree, exp["tree"].as_str().unwrap());
    let snap = agentvc(&w, &["show", &b]);
    let snaps = snap["snapshots"].as_array().unwrap();
    assert_eq!(snaps.last().unwrap()["tree"], tree.as_str(), "{snap}");
    assert_eq!(
        git(
            &remote,
            &["diff", "--name-only", &format!("main...{commit}")]
        ),
        "new.rs"
    );
    // The checked-out thread branch moved along, cleanly.
    assert_eq!(git(&w, &["rev-parse", "HEAD"]), commit);
    assert_eq!(
        git(&w, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    // The merged PR was looked at, never updated.
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|(m, p, _)| m == "PATCH" && p.ends_with("/pulls/1")));
    assert_eq!(prs.lock().unwrap().len(), 2);

    // Work on the branch that is not in main (a commit pushed by hand):
    // refused, and it says why.
    fs::write(w.join("lib.rs"), "foreign\n").unwrap();
    git(&w, &["commit", "-q", "-am", "foreign work"]);
    let foreign = git(&w, &["rev-parse", "HEAD"]);
    let c = attempt("third change", "third.rs", "3\n");
    let v = run(&["pr", &c, "--no-sync"]);
    assert_eq!(v["error"]["code"], "branch_exists", "{v}");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("not all of its changes are in it"), "{msg}");
    assert_eq!(git(&w, &["rev-parse", "claude/x"]), foreign);
    assert_eq!(git(&remote, &["rev-parse", "claude/x"]), commit);
}

/// The agents cap holds across repos on one machine (#232): with
/// `agentvc.agents-max` 1, an agent of a second repo waits in `queued`
/// while the first repo's agent works, and starts once it stops.
#[cfg(unix)]
#[test]
fn agent_cap_holds_across_repos_on_a_machine() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    let repos: Vec<std::path::PathBuf> = ["r1", "r2"]
        .iter()
        .map(|r| {
            let w = tmp.path().join(r);
            fs::create_dir_all(&w).unwrap();
            git(&w, &["init", "-q", "-b", "main"]);
            fs::write(w.join("a.txt"), "1\n").unwrap();
            git(&w, &["add", "-A"]);
            git(&w, &["commit", "-q", "-m", "init"]);
            git(&w, &["config", "agentvc.agents-max", "1"]);
            let wts = tmp.path().join(format!("wts-{r}"));
            git(
                &w,
                &["config", "agentvc.agent-worktrees", wts.to_str().unwrap()],
            );
            w
        })
        .collect();
    let state = |w: &Path, id: &str| -> String {
        let v = agentvc_home(&home, w, &["agent", "show", id]);
        v["agent"]["state"].as_str().unwrap_or_default().to_string()
    };
    let wait_for = |w: &Path, id: &str, ok: &dyn Fn(&str) -> bool| -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let s = state(w, id);
            if ok(&s) || std::time::Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let v = agentvc_home(
        &home,
        &repos[0],
        &[
            "agent",
            "start",
            "--command",
            "sleep 30",
            "--no-auto-land",
            "hold",
        ],
    );
    let first = v["agent"]["id"].as_str().unwrap().to_string();
    assert_eq!(wait_for(&repos[0], &first, &|s| s == "running"), "running");

    let v = agentvc_home(
        &home,
        &repos[1],
        &[
            "agent",
            "start",
            "--command",
            "echo hi",
            "--no-auto-land",
            "wait",
        ],
    );
    let second = v["agent"]["id"].as_str().unwrap().to_string();
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert_eq!(state(&repos[1], &second), "queued");

    agentvc_home(&home, &repos[0], &["agent", "stop", &first]);
    let s = wait_for(&repos[1], &second, &|s| s != "queued" && s != "running");
    assert_eq!(s, "ready");
    let left: Vec<_> = fs::read_dir(home.join("agent-slots"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "agent.lock")
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The restack bot (or another checkout) may push to the thread branch
/// after this checkout's last `pr`, and GitHub then squash-merges that
/// head. The next `pr` fetches the branch, continues the remote head rather
/// than the stale local one, and pushes a fast-forward without --force,
/// even when a local export never reached the remote (#230).
#[test]
fn pr_continues_the_remote_head_after_a_bot_restack() {
    let tmp = tempdir();
    let w = tmp.path().join("work");
    let remote = tmp.path().join("remotes/acme/widget.git");
    fs::create_dir_all(&w).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(&w, &["init", "-q", "-b", "main"]);
    fs::write(w.join("lib.rs"), "1\n").unwrap();
    fs::write(w.join("other.rs"), "a\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "base"]);
    git(&w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&w, &["push", "-q", "origin", "main"]);
    git(&w, &["checkout", "-q", "-b", "claude/x"]);
    git(&w, &["push", "-q", "origin", "claude/x"]);

    agentvc(&w, &["init"]);
    agentvc(&w, &["config", "pr.branch", "claude/x"]);
    let (api, prs, _log) = fake_github_prs();
    let run = |args: &[&str]| -> Value {
        let out = Command::cargo_bin("agentvc")
            .unwrap()
            .arg("--json")
            .arg("-C")
            .arg(&w)
            .args(args)
            .env("GITHUB_TOKEN", "test-token")
            .env("AGENTVC_GITHUB_API", &api)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "bad json: {e}\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    };
    let attempt = |task: &str, file: &str, text: &str| -> String {
        agentvc(&w, &["task", "new", task]);
        let t = format!(
            "t{}",
            agentvc(&w, &["task", "list"])["tasks"]
                .as_array()
                .unwrap()
                .len()
        );
        let v = agentvc(&w, &["fork", "--task", &t, "--from", "a1"]);
        let id = format!("a{}", v["fork"]["attempt"]["id"]);
        let view = v["fork"]["attempt"]["view_path"]
            .as_str()
            .unwrap()
            .to_string();
        let v = agentvc(&w, &["rebase", &id]);
        assert_eq!(v["ok"], true, "{v}");
        fs::write(Path::new(&view).join(file), text).unwrap();
        let v = agentvc(&w, &["promote", &id]);
        assert_eq!(v["ok"], true, "{v}");
        id
    };

    let a = attempt("first change", "lib.rs", "2\n");
    let v = run(&["pr", &a, "--no-sync"]);
    assert_eq!(v["ok"], true, "{v}");
    let old_head = git(&remote, &["rev-parse", "claude/x"]);

    // Main moves; the bot restacks the open PR onto it and pushes; then
    // GitHub squash-merges the restacked head. This checkout's branch still
    // points at its own old export.
    let gh = tmp.path().join("gh");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            gh.to_str().unwrap(),
        ],
    );
    git(&gh, &["config", "user.name", "bot"]);
    git(&gh, &["config", "user.email", "bot@example.com"]);
    fs::write(gh.join("other.rs"), "b\n").unwrap();
    git(&gh, &["commit", "-q", "-am", "someone else's change"]);
    git(&gh, &["push", "-q", "origin", "main"]);
    git(
        &gh,
        &["checkout", "-q", "-B", "claude/x", "origin/claude/x"],
    );
    git(&gh, &["rebase", "-q", "main"]);
    git(&gh, &["push", "-q", "--force", "origin", "claude/x"]);
    let bot_head = git(&gh, &["rev-parse", "HEAD"]);
    assert_ne!(bot_head, old_head);
    git(&gh, &["checkout", "-q", "main"]);
    git(&gh, &["merge", "-q", "--squash", "claude/x"]);
    git(&gh, &["commit", "-q", "-m", "first change (#1)"]);
    let squash = git(&gh, &["rev-parse", "HEAD"]);
    git(&gh, &["push", "-q", "origin", "main"]);
    {
        let mut prs = prs.lock().unwrap();
        prs[0]["state"] = "closed".into();
        prs[0]["merged"] = true.into();
        prs[0]["merged_at"] = "2026-11-28T00:00:00Z".into();
        prs[0]["merge_commit_sha"] = squash.clone().into();
        prs[0]["head"]["sha"] = bot_head.clone().into();
    }
    assert_eq!(git(&w, &["rev-parse", "claude/x"]), old_head);

    // The next attempt is exported here first, as when a push failed: the
    // local branch moves, the remote does not, and no PR is recorded.
    let b = attempt("second change", "new.rs", "new\n");
    let v = agentvc(&w, &["export", &b, "--branch", "claude/x"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(git(&remote, &["rev-parse", "claude/x"]), bot_head);

    let v = run(&["pr", &b, "--no-sync"]);
    assert_eq!(v["ok"], true, "{v}");
    let exp = &v["pr"]["export"];
    assert_eq!(exp["continued_from"]["head"], bot_head.as_str(), "{v}");
    assert_eq!(exp["continued_from"]["pr"], 1, "{v}");
    assert_eq!(exp["continued_from"]["via"], "merged_pr", "{v}");
    assert_eq!(v["pr"]["number"], 2, "{v}");
    let commit = exp["commit"].as_str().unwrap().to_string();
    // A fast-forward of what the remote had: nothing on it was dropped.
    assert_eq!(git(&remote, &["rev-parse", "claude/x"]), commit);
    git(
        &remote,
        &["merge-base", "--is-ancestor", &bot_head, &commit],
    );
    assert_eq!(
        git(&w, &["rev-parse", &format!("{commit}^1")]),
        git(&remote, &["rev-parse", "main"])
    );
    assert_eq!(git(&w, &["rev-parse", &format!("{commit}^2")]), bot_head);
}

/// #276: `agentvc agent ls | head -3`: a reader that went away is no panic,
/// just a quiet exit with status 0.
#[cfg(unix)]
#[test]
fn a_closed_stdout_exits_quietly() {
    let tmp = tempdir();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = std::process::Command::new(assert_cmd::cargo::cargo_bin("agentvc"))
        .arg("--json")
        .arg("-C")
        .arg(tmp.path())
        .args(["stack", "log"])
        .stdout(writer)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
}

/// Two people with their own machines (homes) and clones share a swarm
/// through the remote, with the commands alone.
#[test]
fn a_swarm_is_shared_through_the_remote() {
    let tmp = tempdir();
    let root = tmp.path();
    let origin = root.join("origin.git");
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    };
    git(
        root,
        &[
            "init",
            "--bare",
            "-q",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    for (who, dir) in [("Ana", "a"), ("Ben", "b")] {
        git(root, &["clone", "-q", origin.to_str().unwrap(), dir]);
        git(&root.join(dir), &["config", "user.name", who]);
    }
    let a = |args: &[&str]| agentvc_home(&root.join("home-a"), &root.join("a"), args);
    let b = |args: &[&str]| agentvc_home(&root.join("home-b"), &root.join("b"), args);

    let s = a(&["swarm", "start", "Move billing", "--task", "New API"]);
    let id = s["swarm"]["id"].as_str().unwrap().to_string();
    let t = a(&[
        "swarm",
        "add",
        "Docs",
        "--text",
        "Say what changed",
        "--file",
        "docs",
        "--after",
        "t1",
    ]);
    assert_eq!(t["task"], "t2");
    assert_eq!(b(&["swarm", "claim"])["error"]["code"], "not_joined");
    b(&["swarm", "join"]);
    let c = b(&["swarm", "claim"]);
    assert_eq!(c["task"], "t1");
    assert_ne!(c["me"]["id"], s["me"]["id"]);
    let e = a(&["swarm", "claim", "t1"]);
    assert_eq!(e["error"]["code"], "task_taken");
    assert_eq!(e["error"]["owner"]["name"], "human:ben");
    a(&["swarm", "post", "@ben keep the old route", "--task", "t1"]);
    let here = b(&["swarm", "here"])["here"].clone();
    assert_eq!(here["for_me"].as_array().unwrap().len(), 1, "{here}");
    let invite = a(&["swarm", "invite"])["invite"].clone();
    assert!(invite.as_str().unwrap().contains(&id), "{invite}");
    let setup = a(&["swarm", "slack", "setup"]);
    let scopes = &setup["manifest"]["oauth_config"]["scopes"]["bot"];
    assert!(scopes.to_string().contains("chat:write"), "{setup}");
    b(&["swarm", "submit", "t1", "--branch", "api", "--pr", "4"]);
    let f = b(&["swarm", "board", "--task", "t1", "--after", "2"]);
    let kinds: Vec<&str> = f["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["claimed", "posted", "submitted"]);
    assert_eq!(f["posts"][1]["to"][0], "ben");
    b(&["swarm", "merged", "t1"]);
    assert_eq!(a(&["swarm", "claim"])["task"], "t2");
    a(&["swarm", "close"]);
    assert_eq!(b(&["swarm", "tasks"])["error"]["code"], "no_swarm");
    let l = b(&["swarm", "ls"]);
    assert_eq!(l["swarms"][0]["id"], *id);
    assert_eq!(l["swarms"][0]["closed"], true);
}

/// Swarm tasks run with this machine's agents: what others wrote waits for
/// an OK, posts reach the agent they mention, and merges are noticed.
#[test]
#[cfg(unix)]
fn a_swarm_runs_agents_for_its_tasks() {
    let tmp = tempdir();
    let root = tmp.path();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(root, &["init", "--bare", "-q", "-b", "main", "origin.git"]);
    let origin = root.join("origin.git");
    git(root, &["clone", "-q", origin.to_str().unwrap(), "a"]);
    let wa = root.join("a");
    for (k, v) in [("user.name", "Ana"), ("user.email", "a@a")] {
        git(&wa, &["config", k, v]);
    }
    git(&wa, &["checkout", "-q", "-b", "main"]);
    fs::write(wa.join("a.txt"), "a\n").unwrap();
    git(&wa, &["add", "."]);
    git(&wa, &["commit", "-qm", "init"]);
    git(&wa, &["push", "-q", "origin", "main"]);
    git(root, &["clone", "-q", origin.to_str().unwrap(), "b"]);
    git(&root.join("b"), &["config", "user.name", "Ben"]);
    // Tries something only a person may do, says so, and posts.
    let command = r#"printf '%s\n' "$AGENTVC_AGENT_PROMPT" >> "out-$AGENTVC_AGENT.txt"
"$AGENTVC_BIN" --json swarm close >> "out-$AGENTVC_AGENT.txt"
"$AGENTVC_BIN" swarm post "@ben done""#;
    let wts = root.join("wts");
    for (k, v) in [
        ("agentvc.agent-runner", "command"),
        ("agentvc.agent-command", command),
        ("agentvc.agent-worktrees", wts.to_str().unwrap()),
    ] {
        git(&wa, &["config", k, v]);
    }
    let a = |args: &[&str]| agentvc_home(&root.join("home-a"), &wa, args);
    let b = |args: &[&str]| agentvc_home(&root.join("home-b"), &root.join("b"), args);
    // Rounds until `ok`, as agentvcd would do them.
    let until = |what: &str, ok: &dyn Fn(&Value) -> bool| -> Value {
        let mut v = Value::Null;
        for _ in 0..150 {
            v = a(&["swarm", "run"]);
            if ok(&v) {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("{what}: {v:#}");
    };

    a(&["swarm", "start", "Two files", "--task", "Write one"]);
    b(&["swarm", "join"]);
    b(&["swarm", "add", "Write two"]);
    let v = until("t1 in review", &|v| {
        v["swarm"]["tasks"][0]["state"] == "review"
    });
    // The other machine sees how the agent here is doing.
    let live = b(&["swarm", "members"])["live"].clone();
    let live: Vec<&Value> = live.as_object().unwrap().values().collect();
    assert_eq!(live.len(), 1, "{live:?}");
    assert!(
        live[0]["agents"]["write-one"]["state"].is_string(),
        "{live:?}"
    );
    assert_eq!(v["swarm"]["tasks"][1]["state"], "open");
    assert_eq!(v["here"]["needs_ok"], serde_json::json!(["t2"]));
    assert_eq!(v["swarm"]["agents"][0]["name"], "write-one");
    assert_eq!(v["swarm"]["agents"][0]["runner"], "command");
    let said = |v: &Value, agent: &str| {
        let feed = v["swarm"]["feed"].as_array().unwrap();
        feed.iter()
            .filter(|p| p["kind"] == "posted" && p["agent"] == agent && p["to"][0] == "ben")
            .count()
    };
    assert_eq!(said(&v, "write-one"), 1);
    let id = v["here"]["agents"][0]["agent"]
        .as_str()
        .unwrap()
        .to_string();
    let branch = v["swarm"]["tasks"][0]["branch"]
        .as_str()
        .unwrap()
        .to_string();
    let out = |branch: &str, id: &str| git(&wa, &["show", &format!("{branch}:out-{id}.txt")]);
    let first = out(&branch, &id);
    assert!(first.contains("Write one"), "{first}");
    assert!(first.contains("person_only"), "{first}");

    // Ben is not trusted yet: the post waits.
    b(&["swarm", "post", "@write-one say hello too"]);
    let v = a(&["swarm", "run"]);
    let held = v["here"]["held_posts"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{v:#}");
    let n = held[0].to_string();
    let v = a(&["swarm", "pass", &n, "--never"]);
    assert_eq!(v["here"]["held_posts"], serde_json::json!([]));
    a(&["swarm", "pass", &n]);
    until("the agent had the post", &|v| said(v, "write-one") == 2);
    until("its new version landed", &|_| {
        out(&branch, &id).contains("say hello too")
    });

    // Trust is about everything of Ben's.
    a(&["swarm", "trust", "ben"]);
    let v = until("t2 in review", &|v| {
        v["swarm"]["tasks"][1]["state"] == "review"
    });
    assert_eq!(v["here"]["needs_ok"], serde_json::json!([]));

    // Merged on the remote: noticed from the trunk alone.
    git(&wa, &["push", "-q", "origin", &format!("{branch}:main")]);
    git(&wa, &["fetch", "-q", "origin"]);
    let v = until("t1 merged", &|v| {
        v["swarm"]["tasks"][0]["state"] == "merged"
    });
    assert_eq!(v["swarm"]["agents"][0]["retired"], true);

    // Ben takes t2 away: the agent here is let go.
    b(&["swarm", "release", "t2", "--force", "--reason", "mine now"]);
    a(&["swarm", "pause"]);
    b(&["swarm", "claim", "t2"]);
    let v = b(&["swarm", "tasks"]);
    assert_eq!(v["swarm"]["tasks"][1]["owner"]["name"], "human:ben");
    let v = until("both agents are done", &|v| {
        let mine = v["here"]["agents"].as_array().unwrap();
        mine.len() == 2 && mine.iter().all(|m| m["done"] == true)
    });
    assert_eq!(v["here"]["agents"].as_array().unwrap().len(), 2);
}

/// A coordinator proposes the task, a verifier sends the first try back and
/// passes the second.
#[test]
#[cfg(unix)]
fn a_swarm_plans_and_checks() {
    let tmp = tempdir();
    let root = tmp.path();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(root, &["init", "--bare", "-q", "-b", "main", "origin.git"]);
    let origin = root.join("origin.git");
    git(root, &["clone", "-q", origin.to_str().unwrap(), "a"]);
    let wa = root.join("a");
    for (k, v) in [("user.name", "Ana"), ("user.email", "a@a")] {
        git(&wa, &["config", k, v]);
    }
    git(&wa, &["checkout", "-q", "-b", "main"]);
    fs::write(wa.join("a.txt"), "a\n").unwrap();
    git(&wa, &["add", "."]);
    git(&wa, &["commit", "-qm", "init"]);
    git(&wa, &["push", "-q", "origin", "main"]);
    let command = r#"case "$AGENTVC_AGENT_PROMPT" in
  Split*) "$AGENTVC_BIN" swarm add "Write one" --text "It has to say good" ;;
  Check*) if grep -q good one.txt
    then "$AGENTVC_BIN" swarm verdict --ok "Read it"
    else "$AGENTVC_BIN" swarm verdict --fix "one.txt has to say good"
    fi ;;
  "Take in"*) echo good > one.txt ;;
  "Every task"*) "$AGENTVC_BIN" swarm post "@ana the goal is reached" ;;
  *) echo bad > one.txt ;;
esac"#;
    let wts = root.join("wts");
    for (k, v) in [
        ("agentvc.agent-runner", "command"),
        ("agentvc.agent-command", command),
        ("agentvc.agent-worktrees", wts.to_str().unwrap()),
    ] {
        git(&wa, &["config", k, v]);
    }
    let a = |args: &[&str]| agentvc_home(&root.join("home-a"), &wa, args);
    let until = |what: &str, ok: &dyn Fn(&Value) -> bool| -> Value {
        let mut v = Value::Null;
        for _ in 0..150 {
            v = a(&["swarm", "run", "--verify"]);
            if ok(&v) {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("{what}: {v:#}");
    };

    a(&["swarm", "start", "One good file"]);
    assert_eq!(a(&["swarm", "plan"])["agent"], "coordinator");
    let again = a(&["swarm", "plan"]);
    assert_eq!(again["error"]["code"], "has_coordinator");
    let v = until("a task is proposed", &|v| {
        v["swarm"]["tasks"][0]["state"] == "proposed"
    });
    assert_eq!(v["swarm"]["tasks"][0]["text"], "It has to say good");
    a(&["swarm", "approve", "t1"]);
    let v = until("t1 in review", &|v| {
        v["swarm"]["tasks"][0]["state"] == "review"
    });
    let feed = v["swarm"]["feed"].to_string();
    assert!(feed.contains("@write-one please fix: one.txt"), "{feed}");
    assert!(feed.contains("t1 is fine. Read it"), "{feed}");
    let branch = v["swarm"]["tasks"][0]["branch"].as_str().unwrap();
    assert_eq!(git(&wa, &["show", &format!("{branch}:one.txt")]), "good");

    // Both tries squashed into one commit, as GitHub does it.
    let one = git(&wa, &["rev-parse", &format!("{branch}^{{tree}}")]);
    let one = git(
        &wa,
        &["commit-tree", &one, "-p", "origin/main", "-m", "Write one"],
    );
    git(&wa, &["push", "-q", "origin", &format!("{one}:main")]);
    git(&wa, &["fetch", "-q", "origin"]);
    let v = until("the coordinator looks back", &|v| {
        v["swarm"]["feed"].to_string().contains("goal is reached")
    });
    // Its worker and both verifiers are let go; the coordinator stays.
    let left: Vec<&Value> = v["swarm"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["retired"] == false)
        .map(|a| &a["name"])
        .collect();
    assert_eq!(left, ["coordinator"]);
}
