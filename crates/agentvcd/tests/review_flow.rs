//! The human review flow end to end over the daemon API, the calls the
//! branch page makes: edit files in a workspace, Commit (as new branches and
//! onto a branch), Submit for review (one PR per branch, each based on its
//! parent), Merge only the bottom PR (the rest moves onto main on GitHub,
//! not only locally, and their PRs retarget), then Merge the rest.
//!
//! GitHub is a fake that keeps PRs and squash-merges into the bare origin.
//! Its own test binary: it sets `AGENTVC_GITHUB_API` and `GITHUB_TOKEN` for
//! the whole process.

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

/// A fake GitHub for `acme/widget` whose PRs live in memory. Checks pass,
/// nothing is reviewed; `PUT /pulls/N/merge` squashes the head into `main`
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
                json!({ "check_runs": [{ "name": "ci", "status": "completed", "conclusion": "success" }] })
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
async fn commit_submit_merge_one_then_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    // Resolve symlinks (macOS /var) but keep a path git accepts on Windows
    // (no \\?\ prefix).
    let root = tmp.path().canonicalize().unwrap();
    let root = PathBuf::from(
        root.to_string_lossy()
            .strip_prefix(r"\\?\")
            .map(str::to_string)
            .unwrap_or_else(|| root.to_string_lossy().into_owned()),
    );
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
    // The remote names `acme/widget` (forward slashes on Windows too, so
    // the owner/name parse of the URL works there).
    let url = origin.to_string_lossy().replace('\\', "/");
    git(&repo, &["remote", "set-url", "origin", &url]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["switch", "-q", "--detach", "origin/main"]);
    Space::init(&repo).unwrap();

    let (api, prs) = fake_github(origin.clone());
    // SAFETY: this test binary runs this one test; nothing reads the
    // environment concurrently.
    unsafe {
        std::env::set_var("AGENTVC_GITHUB_API", &api);
        std::env::set_var("GITHUB_TOKEN", "fake");
        // No real agent writes the descriptions here.
        std::env::set_var("AGENTVC_PR_DESCRIPTIONS", "plain");
    }
    let mut config = Config::new(&repo).with_token(TOKEN);
    config.poll_interval = Duration::from_secs(3600);
    let app = agentvcd::router(AppState::start(&config).unwrap());

    // 1. Edits in the folder show as uncommitted.
    fs::write(repo.join("a.txt"), "a, edited\n").unwrap();
    fs::write(repo.join("first.txt"), "1\n").unwrap();
    let w = workspace(&app).await;
    let id = w["id"].as_str().unwrap().to_string();
    assert_eq!(w["uncommitted_count"], 2, "{w}");

    // 2. Commit them as a new branch on main, then two more on top.
    op(
        &app,
        &id,
        json!({ "op": "commit", "message": "First change", "new_branch": "first" }),
    )
    .await;
    fs::write(repo.join("second.txt"), "2\n").unwrap();
    op(
        &app,
        &id,
        json!({ "op": "commit", "message": "Second change", "new_branch": "second" }),
    )
    .await;
    fs::write(repo.join("third.txt"), "3\n").unwrap();
    op(
        &app,
        &id,
        json!({ "op": "commit", "message": "Third change", "new_branch": "third" }),
    )
    .await;
    let w = workspace(&app).await;
    assert_eq!(w["uncommitted_count"], 0);
    assert_eq!(branch(&w, "first")["parent"], w["trunk"]);
    assert_eq!(branch(&w, "third")["parent"], "second");
    assert!(branch(&w, "first")["pr"].is_null());

    // 3. Submit for review from the middle branch: it and the one below.
    let r = op(&app, &id, json!({ "op": "submit", "branch": "second" })).await;
    assert_eq!(r["prs"].as_array().unwrap().len(), 2, "{r}");
    assert!(branch(&workspace(&app).await, "third")["pr"].is_null());
    // ... then the whole stack.
    op(&app, &id, json!({ "op": "submit" })).await;
    let w = workspace(&app).await;
    for (n, pr) in [("first", 1), ("second", 2), ("third", 3)] {
        let b = branch(&w, n);
        assert_eq!(b["pr"]["number"], pr);
        assert_eq!(b["pushed"], b["tip"], "{n} pushed");
    }
    {
        let p = prs.lock().unwrap();
        let bases: Vec<&str> = p
            .iter()
            .map(|p| p["base"]["ref"].as_str().unwrap())
            .collect();
        assert_eq!(bases, ["main", "first", "second"]);
    }

    // 4. Merge only the bottom PR: second and third move onto the new
    //    main, on GitHub too, and second's PR now targets main.
    let r = op(&app, &id, json!({ "op": "merge", "branch": "first" })).await;
    assert_eq!(r["merged"][0]["branch"], "first", "{r}");
    assert!(r["stopped"].is_null(), "{r}");
    let w = workspace(&app).await;
    assert!(w["branches"]
        .as_array()
        .unwrap()
        .iter()
        .all(|b| b["name"] != "first"));
    assert_eq!(branch(&w, "second")["parent"], w["trunk"]);
    assert_eq!(branch(&w, "third")["parent"], "second");
    let main = git(&origin, &["rev-parse", "main"]);
    assert_eq!(
        git(&origin, &["rev-parse", "second~1"]),
        main,
        "second sits on the new main on GitHub"
    );
    for n in ["second", "third"] {
        let b = branch(&w, n);
        assert_eq!(
            git(&origin, &["rev-parse", n]),
            b["tip"].as_str().unwrap(),
            "{n} re-pushed"
        );
        assert_eq!(b["pushed"], b["tip"]);
        assert_eq!(b["needs_restack"], false);
    }
    // Each PR now shows only its own change.
    assert_eq!(
        git(&origin, &["diff", "--name-only", "main", "second"]),
        "second.txt"
    );
    {
        let p = prs.lock().unwrap();
        assert_eq!(p[1]["base"]["ref"], "main");
        assert_eq!(p[2]["base"]["ref"], "second");
    }
    assert!(
        git(&origin, &["branch", "--list", "first"]).is_empty(),
        "merged branch removed"
    );

    // 5. Address review on second: commit onto it. third restacks locally,
    //    both show as not pushed until Submit.
    git(&repo, &["switch", "-q", "second"]);
    fs::write(repo.join("second.txt"), "2, after review\n").unwrap();
    let r = op(
        &app,
        &id,
        json!({ "op": "commit", "message": "Address review" }),
    )
    .await;
    assert_eq!(r["branch"], "second", "{r}");
    let w = workspace(&app).await;
    assert_eq!(branch(&w, "second")["commits"], 2);
    assert_eq!(branch(&w, "third")["needs_restack"], false);
    assert_ne!(branch(&w, "second")["pushed"], branch(&w, "second")["tip"]);
    // Push update on second (as the branch page sends it) takes third
    //    along: restacked onto it and pushed, its PR kept current.
    let r = op(
        &app,
        &id,
        json!({ "op": "submit", "branch": "second", "resolve": true }),
    )
    .await;
    assert_eq!(r["above"], json!(["third"]), "{r}");
    assert_eq!(r["pushed"], json!(["second", "third"]), "{r}");
    let w = workspace(&app).await;
    assert_eq!(branch(&w, "third")["pushed"], branch(&w, "third")["tip"]);
    assert_eq!(
        git(&origin, &["rev-parse", "third~1"]),
        git(&origin, &["rev-parse", "second"]),
        "third sits on the new second on GitHub"
    );

    // 6. Merge from the top: second, then third, bottom first.
    let r = op(&app, &id, json!({ "op": "merge", "branch": "third" })).await;
    assert_eq!(r["merged"].as_array().unwrap().len(), 2, "{r}");
    let w = workspace(&app).await;
    assert!(w["branches"].as_array().unwrap().is_empty(), "{w}");
    let files = git(&origin, &["ls-tree", "--name-only", "main"]);
    for f in ["first.txt", "second.txt", "third.txt"] {
        assert!(files.contains(f), "{files}");
    }
    assert_eq!(
        git(&origin, &["show", "main:second.txt"]),
        "2, after review"
    );
}
