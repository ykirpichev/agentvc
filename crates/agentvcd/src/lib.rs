//! `agentvcd`: the local agentvc daemon.
//!
//! Serves a JSON API over one [`Space`] (reads, plus the review actions
//! promote, abandon, mark, rebase and take), a WebSocket stream of live
//! events and the review UI. It only ever binds to the loopback interface,
//! rejects requests whose `Host` is not local or whose `Origin` is not the
//! daemon itself, so other websites and other localhost pages cannot read the
//! space (DNS rebinding, cross-site WebSockets), and takes changes only with
//! its token (see [`auth`]).
//!
//! Every error response is `{"error": {"code": "...", "message": "..."}}`,
//! using the same stable codes as the CLI.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentvc_core::Space;
use axum::middleware;
use axum::Router;
use tokio::sync::{broadcast, Notify};

mod agents;
mod api;
mod assets;
pub mod auth;
pub mod cloud;
mod code;
mod comments;
mod conflicts;
pub mod daemon;
mod events;
mod graph;
mod history;
mod live;
mod rebase;
mod review;
mod swarms;
mod take;
mod workspaces;

pub use api::ApiError;
pub use events::Event;

/// Default port for `agentvcd`.
pub const DEFAULT_PORT: u16 = 7420;

/// Daemon settings.
#[derive(Clone, Debug)]
pub struct Config {
    /// Any directory inside the space to serve.
    pub dir: PathBuf,
    /// How often the event poller checks the database for changes.
    pub poll_interval: Duration,
    /// Who review actions from the UI are recorded as, e.g. `human:ana`.
    pub actor: String,
    /// How often to refresh open PRs from GitHub; `None` never does.
    pub pr_poll: Option<Duration>,
    /// In a git repository with no space yet, create one (`agentvcd` in any
    /// repo with stacks). Off for library users and tests by default.
    pub init_if_missing: bool,
    /// The token changes must carry (`x-agentvc-token`). `None` makes a
    /// random one for this daemon alone; `agentvcd` uses the shared
    /// [`auth::token_file`].
    pub token: Option<String>,
    /// Where `token` came from, named in errors that ask for it.
    pub token_file: Option<PathBuf>,
}

impl Config {
    pub fn new(dir: impl Into<PathBuf>) -> Config {
        Config {
            dir: dir.into(),
            poll_interval: Duration::from_millis(500),
            actor: "human".into(),
            pr_poll: None,
            init_if_missing: false,
            token: None,
            token_file: None,
        }
    }

    /// The same, with a fixed token (for tests and embedders).
    pub fn with_token(mut self, token: impl Into<String>) -> Config {
        self.token = Some(token.into());
        self
    }
}

/// Shared state behind every handler.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    space: Mutex<Space>,
    workdir: PathBuf,
    actor: String,
    events: broadcast::Sender<Event>,
    /// Wakes the event poller early, after the daemon itself wrote.
    poke: Notify,
    /// Same for the workspace poller.
    workspace_poke: Notify,
    /// Same for the agent poller.
    agent_poke: Notify,
    /// Same for the rounds of the swarms joined here.
    swarm_poke: Notify,
    swarm_look: Mutex<swarms::Look>,
    token: String,
    token_file: Option<PathBuf>,
}

/// How many times slower the pollers run while nobody listens for events.
const UNWATCHED: u32 = 10;

impl AppState {
    /// Open the space containing `config.dir` and start the event poller.
    /// Must be called inside a Tokio runtime.
    pub fn start(config: &Config) -> agentvc_core::Result<AppState> {
        let space = match Space::discover(&config.dir) {
            // A plain git repository (stacks only, nothing initialized yet):
            // start a space at its top so the UI has somewhere to live. It
            // takes well under a second and ignores git-ignored files.
            Err(agentvc_core::Error::NoSpace(_)) if config.init_if_missing => {
                match git_toplevel(&config.dir) {
                    Some(top) => Space::init(&top)?,
                    None => return Err(agentvc_core::Error::NoSpace(config.dir.clone())),
                }
            }
            r => r?,
        };
        let workdir = space.workdir().to_path_buf();
        let (tx, _) = broadcast::channel(1024);
        let watcher = events::Watcher::new(&space)?;
        let state = AppState {
            inner: Arc::new(Inner {
                space: Mutex::new(space),
                workdir,
                actor: config.actor.clone(),
                events: tx,
                poke: Notify::new(),
                workspace_poke: Notify::new(),
                agent_poke: Notify::new(),
                swarm_poke: Notify::new(),
                swarm_look: Mutex::default(),
                token: config.token.clone().unwrap_or_else(auth::new_token),
                token_file: config.token_file.clone(),
            }),
        };
        events::spawn_poller(state.clone(), watcher, config.poll_interval);
        workspaces::spawn_poller(
            state.clone(),
            state.workdir().to_path_buf(),
            config.poll_interval * 2,
        );
        agents::spawn_poller(
            state.clone(),
            state.workdir().to_path_buf(),
            config.poll_interval * 2,
        );
        comments::spawn_poller(
            state.clone(),
            state.workdir().to_path_buf(),
            config.poll_interval * 2,
        );
        swarms::spawn_rounds(state.clone());
        swarms::spawn_chat(state.clone());
        if let Some(every) = config.pr_poll {
            spawn_pr_poller(state.clone(), every);
            spawn_merger(state.clone());
        }
        Ok(state)
    }

    pub fn workdir(&self) -> &Path {
        &self.inner.workdir
    }

    /// The token requests that change anything must carry.
    pub fn token(&self) -> &str {
        &self.inner.token
    }

    /// The file the token is kept in, if any.
    pub fn token_file(&self) -> Option<&Path> {
        self.inner.token_file.as_deref()
    }

    /// The actor review actions are recorded as.
    pub fn actor(&self) -> &str {
        &self.inner.actor
    }

    /// Subscribe to live events.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Whether anyone listens for events: an open page, or an editor.
    fn watched(&self) -> bool {
        self.inner.events.receiver_count() > 0
    }

    /// Wait until a poller that looks every `every` should look again. With
    /// nobody listening that is [`UNWATCHED`] times as long, so a daemon
    /// left running in the background costs next to nothing. `tick` must
    /// run at `every`; `skipped` counts the ticks passed over.
    pub(crate) async fn poll_due(&self, tick: &mut tokio::time::Interval, skipped: &mut u32) {
        loop {
            tick.tick().await;
            if self.watched() || *skipped + 1 >= UNWATCHED {
                *skipped = 0;
                return;
            }
            *skipped += 1;
        }
    }

    /// Ask the event poller to look for changes now rather than at its next
    /// tick, so a write from the UI shows up immediately.
    pub(crate) fn poke(&self) {
        self.inner.poke.notify_one();
    }

    /// Look at the workspaces now (after an edit from the API).
    pub(crate) fn poke_workspaces(&self) {
        self.inner.workspace_poke.notify_one();
    }

    pub(crate) async fn workspaces_poked(&self) {
        self.inner.workspace_poke.notified().await;
    }

    /// Look at the agents now (after a change from the API).
    pub(crate) fn poke_agents(&self) {
        self.inner.agent_poke.notify_one();
    }

    pub(crate) async fn agents_poked(&self) {
        self.inner.agent_poke.notified().await;
    }

    /// Start the next round of the swarms joined here now.
    pub(crate) fn poke_swarms(&self) {
        self.inner.swarm_poke.notify_one();
    }

    pub(crate) async fn swarms_poked(&self) {
        self.inner.swarm_poke.notified().await;
    }

    pub(crate) fn swarm_look(&self) -> &Mutex<swarms::Look> {
        &self.inner.swarm_look
    }

    /// Broadcast an event to every connected client.
    pub(crate) fn send(&self, e: Event) {
        // No subscribers is fine.
        let _ = self.inner.events.send(e);
    }

    /// Wait until [`AppState::poke`] is called.
    pub(crate) async fn poked(&self) {
        self.inner.poke.notified().await;
    }

    /// Run `f` against the space on the blocking pool.
    pub(crate) async fn with_space<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Space) -> agentvc_core::Result<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let space = inner.space.lock().unwrap_or_else(|p| p.into_inner());
            f(&space)
        })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(ApiError::from)
    }
}

/// How often merges asked for with `stack merge --when-ready` are tried.
const MERGE_EVERY: Duration = Duration::from_secs(30);

/// Merge what was asked to merge when ready. Costs a look at each
/// workspace's stack file while nothing is asked for.
fn spawn_merger(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(MERGE_EVERY).await;
            let workdir = state.workdir().to_path_buf();
            let res =
                tokio::task::spawn_blocking(move || agentvc_core::automerge::run_due(&workdir))
                    .await;
            if matches!(res, Ok(Ok(n)) if n > 0) {
                state.poke_workspaces();
            }
        }
    });
}

/// Refresh open PRs every `every` (#76), on a space of its own so network
/// calls never hold the one the API uses. Waits out rate limits; quiet when
/// there is no token or no open PR.
fn spawn_pr_poller(state: AppState, every: Duration) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let workdir = state.workdir().to_path_buf();
            let res = tokio::task::spawn_blocking(move || {
                // Review comments no agent or editor session took go to a
                // new agent, as failing checks do (#280). Needs no token.
                let exe = agentvc_core::agent::agentvc_program();
                let reviewed = agentvc_core::comments::start_agents_for_waiting(&workdir, &exe)
                    .map(|v| v.len())
                    .unwrap_or(0);
                if agentvc_core::github::token().is_err() {
                    return Ok::<_, agentvc_core::Error>((reviewed, None));
                }
                // Stack PRs of every workspace (checks, review), then the
                // space's attempt PRs.
                let stacks = match agentvc_core::workspace::refresh_prs(&workdir) {
                    Ok(n) => n,
                    Err(e @ agentvc_core::Error::RateLimited { .. }) => return Ok((0, Some(e))),
                    Err(_) => 0,
                };
                let stacks = stacks + reviewed;
                let Ok(space) = Space::discover(&workdir) else {
                    return Ok((stacks, None));
                };
                if space.open_prs()?.is_empty() {
                    return Ok((stacks, None));
                }
                let (done, err) = agentvc_core::feedback::refresh_open(&space);
                Ok((stacks + done.len(), err))
            })
            .await;
            if let Ok(Ok((n, err))) = res {
                if n > 0 {
                    state.poke();
                }
                if let Some(agentvc_core::Error::RateLimited { reset_at }) = err {
                    let wait = reset_at
                        .map(|t| (t - agentvc_core::space::now()).max(0) as u64)
                        .unwrap_or(900);
                    tokio::time::sleep(Duration::from_secs(wait.min(3600))).await;
                }
            }
        }
    });
}

/// The top of the git worktree containing `dir`.
fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// The full application: API, events and UI.
pub fn router(state: AppState) -> Router {
    Router::new()
        .nest("/api", api::routes())
        .fallback(assets::serve)
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard))
        .with_state(state)
}

pub use agentvc_core::config::human_actor;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_actor_names() {
        assert_eq!(human_actor(Some("Ana Lee")), "human:ana-lee");
        assert_eq!(human_actor(Some("  ")), "human");
        assert_eq!(human_actor(None), "human");
    }
}
