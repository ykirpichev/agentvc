//! Failing PR checks fix themselves: the PR poller sees `pytest` fail on a
//! submitted branch, starts an agent with the failing check's log in its
//! prompt, the agent's fix lands on the branch by itself and is pushed to
//! the PR, and the checks pass. The same head is never handed out twice.
//!
//! GitHub is a fake. Its own test binary: it sets `AGENTVC_GITHUB_API`,
//! `GITHUB_TOKEN` and `AGENTVC_BIN` for the whole process.
#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentvc_core::Space;
use agentvcd::{AppState, Config};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "test-token";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

type Prs = Arc<Mutex<Vec<Value>>>;

/// A fake GitHub for `acme/widget` whose PRs live in memory. `pytest`
/// fails on commits with `feature.txt` but no `fixed.txt`, nothing is reviewed; `PUT /pulls/N/merge` squashes the head into `main`
/// of the bare `origin`.
fn fake_github(origin: PathBuf) -> (String, Prs) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let prs: Prs = Default::default();
    let store = prs.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let path = parts.next().unwrap_or_default().replace("%2F", "/");
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            let req: Value = serde_json::from_slice(&body).unwrap_or_default();
            let mut prs = store.lock().unwrap();
            // A PR's head follows its branch on the origin, as on GitHub.
            for pr in prs.iter_mut().filter(|p| p["merged"] != json!(true)) {
                let r = pr["head"]["ref"].as_str().unwrap_or_default().to_string();
                let out = Command::new("git")
                    .arg("--git-dir")
                    .arg(&origin)
                    .args([
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{r}"),
                    ])
                    .output()
                    .unwrap();
                if out.status.success() {
                    pr["head"]["sha"] = json!(String::from_utf8_lossy(&out.stdout).trim());
                }
            }
            let pulls = "/repos/acme/widget/pulls";
            let num = |p: &str| -> Option<usize> {
                p.strip_prefix(pulls)?
                    .strip_prefix('/')?
                    .split(['/', '?'])
                    .next()?
                    .parse()
                    .ok()
            };
            let out = if path.contains("/check-runs") {
                // pytest fails on the feature until it has fixed.txt (main
                // passes).
                let sha = path.split('/').nth(5).unwrap_or_default();
                let has = |f: &str| {
                    Command::new("git")
                        .arg("--git-dir")
                        .arg(&origin)
                        .args(["cat-file", "-e", &format!("{sha}:{f}")])
                        .status()
                        .is_ok_and(|s| s.success())
                };
                let fixed = !has("feature.txt") || has("fixed.txt");
                json!({ "check_runs": [{
                    "id": 42, "name": "pytest", "status": "completed",
                    "conclusion": if fixed { "success" } else { "failure" },
                    "app": { "slug": "github-actions" },
                    "html_url": "https://github.com/acme/widget/actions/runs/1/job/42",
                    "output": { "title": "1 failed", "summary": "", "text": null },
                }] })
            } else if path.ends_with("/actions/jobs/42/logs") {
                let text = "2026-11-30T04:12:01.1234567Z FAILED tests/test_fixed.py::test_fixed - fixed.txt is missing\n";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                continue;
            } else if path.ends_with("/status") {
                json!({ "statuses": [] })
            } else if path.contains("/reviews") || path.contains("/comments") || path == "/graphql"
            {
                json!([])
            } else if path == "/repos/acme/widget" {
                json!({ "default_branch": "main" })
            } else if method == "PUT" && path.ends_with("/merge") {
                let i = num(&path).unwrap() - 1;
                let tmp = origin.parent().unwrap().join(format!("merge-{}", i + 1));
                let _ = fs::remove_dir_all(&tmp);
                git(
                    origin.parent().unwrap(),
                    &[
                        "clone",
                        "-q",
                        origin.to_str().unwrap(),
                        tmp.to_str().unwrap(),
                    ],
                );
                let head = prs[i]["head"]["ref"].as_str().unwrap().to_string();
                let base = prs[i]["base"]["ref"].as_str().unwrap().to_string();
                assert_eq!(base, "main", "GitHub merges only PRs based on main here");
                git(
                    &tmp,
                    &["merge", "-q", "--squash", &format!("origin/{head}")],
                );
                git(&tmp, &["commit", "-q", "-m", &format!("Squash #{}", i + 1)]);
                git(&tmp, &["push", "-q", "origin", "main"]);
                prs[i]["merged"] = json!(true);
                prs[i]["state"] = json!("closed");
                prs[i]["merged_at"] = json!("2026-11-29T00:00:00Z");
                json!({ "merged": true, "sha": git(&tmp, &["rev-parse", "HEAD"]) })
            } else if method == "POST" && path == pulls {
                let n = prs.len() + 1;
                let pr = json!({
                    "number": n, "html_url": format!("https://github.com/acme/widget/pull/{n}"),
                    "state": "open", "merged": false, "draft": false, "body": req["body"],
                    "title": req["title"], "head": { "ref": req["head"], "sha": "" },
                    "base": { "ref": req["base"] }, "labels": [], "mergeable": true,
                    "mergeable_state": "clean",
                });
                prs.push(pr.clone());
                pr
            } else if method == "GET" && path.starts_with(&format!("{pulls}?")) {
                let head = path
                    .split(['?', '&'])
                    .find_map(|kv| kv.strip_prefix("head=acme:"))
                    .unwrap_or_default()
                    .to_string();
                json!(prs
                    .iter()
                    .filter(|p| p["head"]["ref"] == head.as_str() && p["state"] == "open")
                    .cloned()
                    .collect::<Vec<_>>())
            } else if let Some(n) = num(&path) {
                if method == "PATCH" {
                    if let Some(b) = req["base"].as_str() {
                        prs[n - 1]["base"]["ref"] = json!(b);
                    }
                    for k in ["body", "title"] {
                        if let Some(v) = req[k].as_str() {
                            prs[n - 1][k] = json!(v);
                        }
                    }
                }
                prs[n - 1].clone()
            } else if path.contains("/labels") {
                json!([])
            } else {
                json!({ "message": "not found" })
            };
            drop(prs);
            let text = out.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (base, prs)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost:7420")
        .header("x-agentvc-token", TOKEN)
        .header("content-type", "application/json")
        .body(match body {
            Some(b) => Body::from(b.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The one workspace, as the sidebar and branch page see it.
async fn workspace(app: &axum::Router) -> Value {
    let (s, v) = send(app, "GET", "/api/workspaces", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["workspaces"][0].clone()
}

fn branch<'a>(w: &'a Value, name: &str) -> &'a Value {
    w["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == name)
        .unwrap_or_else(|| panic!("no branch {name} in {w}"))
}

async fn op(app: &axum::Router, id: &str, body: Value) -> Value {
    let (s, v) = send(
        app,
        "POST",
        &format!("/api/workspaces/{id}/stack"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body} -> {v}");
    assert_eq!(v["outcome"], "applied", "{v}");
    v["result"].clone()
}

#[tokio::test]
async fn failing_checks_are_fixed_and_pushed_by_an_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = agentvc_core::view::canonical(tmp.path()).unwrap();
    let origin = root.join("acme").join("widget.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    let seed = root.join("seed");
    git(
        &root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            seed.to_str().unwrap(),
        ],
    );
    git(&seed, &["switch", "-q", "-c", "main"]);
    fs::write(seed.join("a.txt"), "a\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-q", "-m", "init"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    let repo = root.join("widget");
    git(
        &root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(
        &repo,
        &[
            "config",
            "agentvc.agent-worktrees",
            root.join("wts").to_str().unwrap(),
        ],
    );
    git(&repo, &["switch", "-q", "--detach", "origin/main"]);
    Space::init(&repo).unwrap();

    let (api, prs) = fake_github(origin.clone());
    // SAFETY: this test binary runs this one test; nothing reads the
    // environment concurrently.
    unsafe {
        std::env::set_var("AGENTVC_GITHUB_API", &api);
        std::env::set_var("GITHUB_TOKEN", "fake");
        std::env::set_var("AGENTVC_PR_DESCRIPTIONS", "plain");
        // The worker runs inline below.
        std::env::set_var("AGENTVC_BIN", "true");
    }
    let mut config = Config::new(&repo).with_token(TOKEN);
    config.poll_interval = Duration::from_secs(3600);
    let app = agentvcd::router(AppState::start(&config).unwrap());

    // A branch on GitHub whose pytest fails; the agent runner is a shell
    // command that writes the fix.
    fs::write(repo.join("feature.txt"), "1\n").unwrap();
    let w = workspace(&app).await;
    let id = w["id"].as_str().unwrap().to_string();
    let (s, v) = send(
        &app,
        "PUT",
        &format!("/api/workspaces/{id}/agent-settings"),
        Some(json!({ "runner": "command", "command": "printf 'ok\\n' > fixed.txt" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    op(
        &app,
        &id,
        json!({ "op": "commit", "message": "Add a feature", "new_branch": "feature" }),
    )
    .await;
    op(&app, &id, json!({ "op": "submit", "branch": "feature" })).await;
    let head = git(&repo, &["rev-parse", "feature"]);

    // The poller sees it fail and hands it to an agent, once.
    agentvc_core::workspace::refresh_prs(&repo).unwrap();
    let w = workspace(&app).await;
    let st = &branch(&w, "feature")["pr"]["status"];
    assert_eq!(st["checks"], "fail", "{st}");
    assert_eq!(st["auto_fix"]["head"], head.as_str(), "{st}");
    let ag = st["auto_fix"]["agent"]
        .as_str()
        .unwrap_or_else(|| panic!("an agent: {st}"))
        .to_string();
    agentvc_core::workspace::refresh_prs(&repo).unwrap();
    let (_, list) = send(&app, "GET", "/api/agents?all=true", None).await;
    let fixers: Vec<&Value> = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["fix"].is_object())
        .collect();
    assert_eq!(fixers.len(), 1, "{list}");
    let a = fixers[0];
    assert_eq!(a["mode"], "revise");
    assert_eq!(a["fix"]["pr"], 1);
    assert!(
        a["prompt"]
            .as_str()
            .unwrap()
            .contains("FAILED tests/test_fixed.py::test_fixed - fixed.txt is missing"),
        "{a}"
    );

    // It works (inline here), lands on feature and pushes to the PR.
    let dir = agentvc_core::agent::agent_dir(&repo, &ag).unwrap();
    let done = agentvc_core::agent::work(&dir, Path::new("true")).unwrap();
    assert_eq!(
        serde_json::to_value(done.state).unwrap(),
        "landed",
        "{done:?}"
    );
    let fix = done.fix.unwrap();
    assert!(fix.push_error.is_none(), "{fix:?}");
    let tip = git(&repo, &["rev-parse", "feature"]);
    assert_ne!(tip, head);
    assert_eq!(fix.pushed.as_deref(), Some(tip.as_str()));
    assert_eq!(
        git(&origin, &["rev-parse", "refs/heads/feature"]),
        tip,
        "pushed to the PR's branch"
    );
    assert_eq!(git(&repo, &["show", &format!("{tip}:fixed.txt")]), "ok");
    assert_eq!(prs.lock().unwrap().len(), 1, "the same PR, updated");

    // The checks pass on the new head; nothing more starts.
    agentvc_core::workspace::refresh_prs(&repo).unwrap();
    let w = workspace(&app).await;
    let st = &branch(&w, "feature")["pr"]["status"];
    assert_eq!(st["checks"], "pass", "{st}");
    assert!(st["auto_fix"].is_null(), "{st}");
}
