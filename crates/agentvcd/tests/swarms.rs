//! `/api/swarms`: start a swarm, add to it, and let this machine work on it.
// The agent here is an `sh` command.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use agentvc_core::stack::Window;
use agentvc_core::Space;
use agentvcd::{AppState, Config};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

/// The daemon token these tests run with.
const TOKEN: &str = "test-token";

fn git(dir: &Path, args: &[&str]) {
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
}

/// A repo with origin/main and a stack branch `b1`.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let origin = root.join("origin.git");
    let main = root.join("main");
    fs::create_dir_all(&main).unwrap();
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "t"]);
    git(&main, &["config", "user.email", "t@t"]);
    let wts = root.join("wts");
    git(
        &main,
        &["config", "agentvc.agent-worktrees", wts.to_str().unwrap()],
    );
    fs::write(main.join("a.txt"), "a\n").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "init"]);
    git(
        &main,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&main, &["push", "-q", "origin", "main"]);
    git(&main, &["fetch", "-q", "origin"]);
    let mut w = Window::open(&main).unwrap();
    fs::write(main.join("b1.txt"), "b1\n").unwrap();
    w.create(Some("b1"), Some("b1"), true).unwrap();
    Space::init(&main).unwrap();
    (tmp, main)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    relayed: bool,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost:7420")
        .header("x-agentvc-token", TOKEN)
        .header("content-type", "application/json");
    if relayed {
        req = req.header("x-agentvc-relay", "1");
    }
    let req = req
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

#[tokio::test]
async fn start_a_swarm_and_work_on_it() {
    let (tmp, main) = fixture();
    // The worker would be `agentvc agent-worker`; no agent gets anywhere.
    std::env::set_var("AGENTVC_BIN", "true");
    std::env::set_var("AGENTVC_HOME", tmp.path().join("home"));
    git(&main, &["config", "agentvc.agent-runner", "command"]);
    git(&main, &["config", "agentvc.agent-command", "true"]);
    let state = AppState::start(&Config::new(&main).with_token(TOKEN)).unwrap();
    let app = agentvcd::router(state);

    let (s, v) = send(&app, "GET", "/api/swarms", None, true).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["swarms"], json!([]));

    let body = json!({ "goal": "Two files", "tasks": ["Write one"] });
    let (s, v) = send(&app, "POST", "/api/swarms", Some(body.clone()), true).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v) = send(&app, "POST", "/api/swarms", Some(body), false).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["swarm"]["id"].as_str().unwrap().to_string();
    let at = |action: &str| format!("/api/swarms/{id}/{action}");

    let new = json!({ "title": "Write two", "files": ["two.txt"], "after": ["t1"] });
    let (s, v) = send(&app, "POST", &at("add"), Some(new), false).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["swarm"]["tasks"][1]["waits_for"], json!(["t1"]));
    let (s, v) = send(&app, "POST", &at("allow"), Some(json!({})), false).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = send(&app, "POST", &at("dance"), Some(json!({})), false).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    let (s, v) = send(&app, "POST", &at("run"), Some(json!({ "max": 1 })), true).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v) = send(&app, "POST", &at("run"), Some(json!({ "max": 1 })), false).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["here"]["taking"], true);

    // The daemon claims the first task and starts an agent on it.
    let mut v = Value::Null;
    for _ in 0..100 {
        v = send(&app, "GET", &format!("/api/swarms/{id}"), None, false)
            .await
            .1;
        if v["agents"]["write-one"]["id"].is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(v["agents"]["write-one"]["id"].is_string(), "{v}");
    assert_eq!(v["swarm"]["tasks"][0]["state"], "working");
    assert_eq!(v["swarm"]["tasks"][1]["state"], "open");

    let say = json!({ "text": "@write-one hello" });
    let (_, v) = send(&app, "POST", &at("post"), Some(say), false).await;
    let feed = v["swarm"]["feed"].as_array().unwrap();
    assert_eq!(feed.last().unwrap()["to"][0], "write-one");
    let (_, v) = send(&app, "GET", "/api/swarms", None, false).await;
    assert_eq!(v["swarms"][0]["tasks"], 2);
    assert_eq!(v["swarms"][0]["joined"], true);
}
