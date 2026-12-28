//! Swarms over the API: the board several people's agents share, and this
//! machine's part in it. See `agentvc_core::swarm` and `swarm_run`.
//!
//! - `GET /api/swarms`: `{swarms, me, error?}`, newest first, as this clone
//!   last read them; `error` says why the remote could not be asked.
//! - `GET /api/swarms/{id}`: `{swarm, here, agents, me, invite, web, error?}`; `agents` are
//!   this machine's, by their name on the board.
//! - `POST /api/swarms {goal, tasks?: [title], public?}`: `{swarm}`.
//! - `POST /api/swarms/{id}/{action}`: `run {max?, verify?}`, `plan`, `join`, `pause`, `leave`,
//!   `seen {posts}`,
//!   `allow {tasks}`, `trust {member, on?}`, `pass {posts, on?}`, `approve {tasks}`,
//!   `post {text, task?}`, `add {title, text?, files?, after?}`,
//!   `release {task, reason?, force?}`, `drop {task, reason?}`, `close`.
//!   `force` takes a task from somebody else, whose machine went quiet.
//!
//! Reads never wait for the network: they answer from the copy in this clone
//! and have it brought up to date behind the scenes, at most every ten
//! seconds; `swarms_changed` goes out when that found something.
//!
//! Calls relayed from the hosted service may only read, unless the daemon
//! runs with `--allow-remote-agents`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agentvc_core::agent::{self, AgentState};
use agentvc_core::swarm::{Board, Member, NewTask, Swarm, TaskState};
use agentvc_core::swarm_chat::Chat;
use agentvc_core::swarm_run::{self, Status};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::agents::{agentvc_exe, local_or_allowed};
use crate::api::{ApiError, ApiResult};
use crate::events::Event;
use crate::review::json_body;
use crate::AppState;

/// How often this machine's side of its swarms gets a round, and how often
/// the remote is asked while somebody looks. GitHub asks for no more than a
/// few operations a minute per repository.
const EVERY: Duration = Duration::from_secs(10);

/// When the remote was last asked for its swarms, and how that went.
#[derive(Default)]
pub(crate) struct Look {
    at: Option<Instant>,
    error: Option<String>,
    /// What was read when pages were last told of news.
    told: String,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/swarms", get(list).post(start))
        .route("/swarms/{id}", get(show))
        .route("/swarms/{id}/{action}", post(act))
}

async fn blocking<T, F>(f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> agentvc_core::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(ApiError::from)
}

fn look(st: &AppState) -> std::sync::MutexGuard<'_, Look> {
    let m: &Mutex<Look> = st.swarm_look();
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Ask the remote for news in the background, unless that was just done.
/// Returns what went wrong the last time.
fn refresh(st: &AppState) -> Option<String> {
    let mut l = look(st);
    if l.at.is_none_or(|t| t.elapsed() >= EVERY) {
        l.at = Some(Instant::now());
        let st = st.clone();
        tokio::spawn(async move {
            let dir = st.workdir().to_path_buf();
            let r = blocking(move || Board::open(&dir)?.refresh()).await;
            let error = r.as_ref().err().map(ApiError::message);
            let was = std::mem::replace(&mut look(&st).error, error.clone());
            if was != error {
                st.send(Event::SwarmsChanged);
            }
            tell(&st).await;
        });
    }
    l.error.clone()
}

/// Tell open pages when this clone's copy changed since they last heard,
/// whoever fetched it: a look, a round, or a command in a terminal.
async fn tell(st: &AppState) {
    let dir = st.workdir().to_path_buf();
    let Ok(v) = blocking(move || Board::open(&dir)?.version()).await else {
        return;
    };
    if std::mem::replace(&mut look(st).told, v.clone()) != v {
        st.send(Event::SwarmsChanged);
    }
}

#[derive(Serialize)]
struct Summary {
    id: String,
    goal: String,
    closed: bool,
    started_by: String,
    updated_at: i64,
    tasks: usize,
    merged: usize,
    working: usize,
    people: usize,
    /// Joined from this machine.
    joined: bool,
    /// Things here that wait for the person: tasks and posts to allow, and
    /// agents that need them.
    needs_you: usize,
}

#[derive(Serialize)]
struct ListResponse {
    swarms: Vec<Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    me: Option<Member>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn list(State(st): State<AppState>) -> ApiResult<ListResponse> {
    let dir = st.workdir().to_path_buf();
    let all = blocking(move || {
        let b = match Board::open(&dir) {
            Ok(b) => b,
            // Nowhere to share one: no swarms, and no error on every page.
            Err(e) if e.code() == "no_remote" => return Ok((Vec::new(), None)),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for s in b.list(true)? {
            let here = swarm_run::status(&b, &dir, &s)?;
            let agents = mine(&dir, &here);
            let of = |st: TaskState| s.tasks.iter().filter(|t| t.state == st).count();
            out.push(Summary {
                tasks: s.tasks.len() - of(TaskState::Dropped),
                merged: of(TaskState::Merged),
                working: of(TaskState::Working),
                people: s.members.iter().filter(|p| p.active).count(),
                joined: s.is_member(&b.me.id),
                needs_you: if s.closed {
                    0
                } else if !here.here.taking {
                    here.for_me.len()
                } else {
                    here.for_me.len()
                        + here.needs_ok.len()
                        + here.held_posts.len()
                        + agents.values().filter(|a| a.needs_you).count()
                },
                id: s.id,
                goal: s.goal,
                closed: s.closed,
                started_by: s.started_by,
                updated_at: s.updated_at,
            });
        }
        Ok((out, Some(b.me)))
    })
    .await?;
    let error = all.1.as_ref().and_then(|_| refresh(&st));
    Ok(Json(ListResponse {
        swarms: all.0,
        me: all.1,
        error,
    }))
}

/// One of this machine's agents, as its person sees it.
#[derive(Serialize)]
struct Local {
    id: String,
    state: AgentState,
    needs_you: bool,
    last_step: Option<String>,
    seconds: i64,
    cost_usd: f64,
}

fn mine(dir: &std::path::Path, here: &Status) -> BTreeMap<String, Local> {
    here.here
        .agents
        .iter()
        .flat_map(|m| {
            let check = m.check.as_ref().filter(|c| !c.gone);
            [(&m.name, &m.agent, m.done)]
                .into_iter()
                .chain(check.map(|c| (&c.name, &c.agent, false)))
        })
        .filter_map(|(name, id, done)| {
            let a = agent::record(dir, id).ok()?;
            Some((
                name.clone(),
                Local {
                    needs_you: !done && a.compute_urgency().is_some(),
                    id: a.id,
                    state: a.state,
                    last_step: a.last_step,
                    seconds: a.seconds,
                    cost_usd: a.cost_usd,
                },
            ))
        })
        .collect()
}

#[derive(Serialize)]
struct ShowResponse {
    swarm: Swarm,
    here: Status,
    agents: BTreeMap<String, Local>,
    me: Member,
    /// What to send somebody so that they can join.
    invite: String,
    /// The repo's page on github.com.
    web: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn shown(dir: &std::path::Path, b: Board, s: Swarm) -> agentvc_core::Result<ShowResponse> {
    let here = swarm_run::status(&b, dir, &s)?;
    Ok(ShowResponse {
        agents: mine(dir, &here),
        here,
        invite: b.invite(&s),
        web: b.web(),
        swarm: s,
        me: b.me,
        error: None,
    })
}

async fn show(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<ShowResponse> {
    let dir = st.workdir().to_path_buf();
    let mut r = blocking(move || {
        let b = Board::open(&dir)?;
        // Not read yet (a link from a teammate): ask the remote once.
        let s = b.last_seen(&id).or_else(|_| b.load(&id))?;
        shown(&dir, b, s)
    })
    .await?;
    r.error = refresh(&st);
    Ok(Json(r))
}

#[derive(Deserialize)]
struct StartBody {
    goal: String,
    #[serde(default)]
    tasks: Vec<String>,
    #[serde(default)]
    public: bool,
}

async fn start(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<StartBody>, JsonRejection>,
) -> ApiResult<ShowResponse> {
    local_or_allowed(&headers)?;
    let b = json_body(body)?;
    let dir = st.workdir().to_path_buf();
    let r = blocking(move || {
        let board = Board::open(&dir)?;
        let tasks = b
            .tasks
            .into_iter()
            .map(|title| NewTask {
                title,
                ..Default::default()
            })
            .collect();
        let s = board.start(&b.goal, tasks, b.public)?;
        shown(&dir, board, s)
    })
    .await?;
    st.send(Event::SwarmsChanged);
    Ok(Json(r))
}

/// The fields of every action; each uses its own.
#[derive(Deserialize, Default)]
#[serde(default)]
struct ActBody {
    max: Option<usize>,
    verify: Option<bool>,
    tasks: Vec<String>,
    posts: Vec<usize>,
    task: Option<String>,
    member: Option<String>,
    on: Option<bool>,
    title: String,
    text: String,
    files: Vec<String>,
    after: Vec<String>,
    reason: String,
    force: bool,
}

fn missing(what: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "bad_body",
        format!("this needs a {what}"),
    )
}

async fn act(
    State(st): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<ActBody>, JsonRejection>,
) -> ApiResult<ShowResponse> {
    local_or_allowed(&headers)?;
    let a = json_body(body)?;
    let dir = st.workdir().to_path_buf();
    let task = a.task.clone();
    let named = move || task.ok_or_else(|| missing("task"));
    type Act = Box<dyn FnOnce(&Board, &std::path::Path, &str) -> agentvc_core::Result<()> + Send>;
    let f: Act = match action.as_str() {
        "run" => Box::new(move |b, dir, id| swarm_run::run(b, dir, id, a.max, a.verify).map(drop)),
        "plan" => Box::new(|b, dir, id| swarm_run::plan(b, dir, id, &agentvc_exe()).map(drop)),
        "join" => Box::new(|b, _, id| b.join(id).map(drop)),
        "seen" => {
            let last = a.posts.iter().max().copied();
            let last = last.ok_or_else(|| missing("list of posts"))?;
            Box::new(move |_, dir, id| swarm_run::seen(dir, id, last))
        }
        "pause" => Box::new(|_, dir, id| swarm_run::pause(dir, id)),
        "leave" => Box::new(|b, dir, id| {
            swarm_run::pause(dir, id)?;
            b.leave(id).map(drop)
        }),
        "allow" => {
            // "All" is easy to send by mistake, and covers text nobody read.
            if a.tasks.is_empty() {
                return Err(missing("list of tasks"));
            }
            Box::new(move |b, dir, id| {
                swarm_run::allow(b, dir, &b.last_seen(id)?, &a.tasks).map(drop)
            })
        }
        "trust" => {
            let who = a.member.ok_or_else(|| missing("member"))?;
            let on = a.on.unwrap_or(true);
            Box::new(move |b, dir, id| swarm_run::trust(dir, &b.last_seen(id)?, &who, on).map(drop))
        }
        "pass" => {
            let on = a.on.unwrap_or(true);
            Box::new(move |b, dir, id| swarm_run::pass_on(dir, &b.last_seen(id)?, &a.posts, on))
        }
        "approve" => {
            if a.tasks.is_empty() {
                return Err(missing("list of tasks"));
            }
            Box::new(move |b, _, id| b.approve(id, &a.tasks).map(drop))
        }
        "post" => Box::new(move |b, _, id| b.post(id, a.task.as_deref(), &a.text).map(drop)),
        "add" => Box::new(move |b, _, id| {
            let new = NewTask {
                title: a.title,
                text: a.text,
                files: a.files,
                after: a.after,
            };
            b.add(id, new, false).map(drop)
        }),
        "release" => {
            let t = named()?;
            Box::new(move |b, _, id| b.release(id, &t, &a.reason, a.force).map(drop))
        }
        "drop" => {
            let t = named()?;
            Box::new(move |b, _, id| b.drop_task(id, &t, &a.reason, false).map(drop))
        }
        "close" => Box::new(|b, _, id| b.close(id).map(drop)),
        other => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "no_route",
                format!("a swarm has no action {other}"),
            ))
        }
    };
    let r = blocking(move || {
        let b = Board::open(&dir)?;
        f(&b, &dir, &id)?;
        let s = b.last_seen(&id)?;
        shown(&dir, b, s)
    })
    .await?;
    // Taking tasks and handing over posts need not wait for the next round.
    st.poke_swarms();
    st.send(Event::SwarmsChanged);
    Ok(Json(r))
}

/// Serve the messenger channels of this clone's swarms. Apart from the
/// rounds, because a messenger wants its messages one a second.
pub(crate) fn spawn_chat(state: AppState) {
    tokio::spawn(async move {
        let mut wait = EVERY;
        let mut chat = Chat::default();
        loop {
            tokio::time::sleep(wait).await;
            let dir = state.workdir().to_path_buf();
            let mut c = std::mem::take(&mut chat);
            let done = blocking(move || {
                let r = c.round(&dir);
                Ok((c, r))
            })
            .await;
            let ok = done.is_ok_and(|(c, r)| {
                chat = c;
                r.is_ok()
            });
            wait = if ok {
                tell(&state).await;
                EVERY
            } else {
                (wait * 2).min(Duration::from_secs(300))
            };
        }
    });
}

/// Take tasks of the swarms joined here with `swarm run`, and look after
/// their agents. Off the network while there is no such swarm.
pub(crate) fn spawn_rounds(state: AppState) {
    tokio::spawn(async move {
        let mut wait = EVERY;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = state.swarms_poked() => {}
            }
            let dir = state.workdir().to_path_buf();
            let round = blocking(move || swarm_run::tick(&dir, &agentvc_exe())).await;
            wait = match round {
                Ok(did) => {
                    if !did.is_empty() {
                        state.poke_agents();
                        state.send(Event::SwarmsChanged);
                    }
                    tell(&state).await;
                    EVERY
                }
                // Offline, or the remote refuses: ask less often.
                Err(_) => (wait * 2).min(Duration::from_secs(300)),
            };
        }
    });
}
