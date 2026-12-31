use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::builds::{Builds, Proof, Proofs};
use crate::compile;
use crate::config::{Config, Deployment, Mapping, Step as BuildStep};
use crate::files::Files;
use crate::git::{Checkout, Repository};
use crate::home::{Binding, Home, TargetState, Transition, earlier, retire};
use crate::manifest::{Digest, Manifest, Versions, digest, display_path, topmost};
use crate::plan::{
    Change, Conflict, Interrupted, Kind, Observed, Plan, Snapshot, apply_changes, classify, plan,
    still_held,
};
use crate::protocol::{
    Assurance, BuildReport, BuildState, CheckoutInfo, CheckoutRef, Code, Ctx, Ensured, Explanation,
    Inbound, Op, Outbound, Preview, PreviewChange, Problem, Request, Scope, SessionInfo, Status,
    Step, SyncState, Window,
};
use crate::scan::{Frozen, Tree, Unpopulated, is_packaged, is_within, missing_root};
use crate::trace::{self, Found};
use crate::watch::{Watch, Watchers};

const STAGE_BYTES: usize = 512 * 1024;
const MAX_QUEUED_JOBS: usize = 32;
const MAX_PREVIEW_CHANGES: usize = 500;
const MAX_PREPARE_ATTEMPTS: usize = 3;
const MAX_PENDING_PATHS: usize = 20;

pub enum Peer {
    Studio(SessionInfo),
    Cli,
}

pub enum Msg {
    Connected {
        conn: u64,
        peer: Peer,
        tx: mpsc::Sender<Outbound>,
        claims_window: bool,
    },
    Inbound {
        conn: u64,
        message: Inbound,
    },
    Disconnected {
        conn: u64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub debounce: Duration,
    pub debounce_max: Duration,
    pub removal_settle: Duration,
    pub root_poll: Duration,
    pub snapshot: Duration,
    pub apply: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            debounce: Duration::from_millis(15),
            debounce_max: Duration::from_millis(100),
            removal_settle: Duration::from_millis(300),
            root_poll: Duration::from_millis(500),
            snapshot: Duration::from_secs(20),
            apply: Duration::from_secs(60),
        }
    }
}

struct Connection {
    tx: mpsc::Sender<Outbound>,
    studio: Option<SessionInfo>,
    last_state: Option<Digest>,
}

#[derive(Clone)]
struct Caller {
    conn: u64,
    id: String,
}

enum Job {
    Live,
    Reconcile {
        rollback: bool,
        caller: Option<Caller>,
    },
    Preview {
        checkout: Option<String>,
        caller: Caller,
    },
    Switch {
        checkout: Option<String>,
        token: Option<String>,
        take_over: bool,
        caller: Caller,
    },
    Locate {
        directory: String,
        caller: Caller,
    },
    Explain {
        checkout: String,
        path: String,
        caller: Caller,
    },
    Ensure {
        checkout: String,
        paths: Vec<String>,
        caller: Caller,
    },
}

struct Listing {
    caller: Option<Caller>,
    result: Result<Vec<(Checkout, Option<bool>)>, Problem>,
}

enum Answer {
    Nodes(Snapshot),
    Staged,
    Failed {
        reason: String,
        conflicts: Vec<Conflict>,
        restored: bool,
    },
}

struct Waiting {
    ctx: Ctx,
    nodes: Vec<Observed>,
    conflicts: Vec<Conflict>,
    tx: oneshot::Sender<Answer>,
}

struct Workspace {
    checkout: Checkout,
    watch: Watch,
    tree: Option<Tree>,
}

#[derive(Clone, Default)]
pub struct Shared {
    pub files: Files,
    pub watchers: Watchers,
    pub builds: Builds,
}

pub struct Setup {
    pub config: Config,
    pub deployment: Deployment,
    pub repository: Repository,
    pub home: Home,
    pub shared: Shared,
    pub epoch: String,
    pub timing: Timing,
    pub state: TargetState,
    pub state_file: PathBuf,
    pub inbox: mpsc::Receiver<Msg>,
}

struct Goal {
    to: Option<String>,
    switch: bool,
    label: String,
}

pub struct Target {
    config: Config,
    deployment: Deployment,
    repository: Repository,
    home: Home,
    shared: Shared,
    state: TargetState,
    state_file: PathBuf,
    earlier: Option<Versions>,
    epoch: String,
    timing: Timing,
    inbox: mpsc::Receiver<Msg>,
    wake: Arc<Notify>,
    listings: (mpsc::Sender<Listing>, mpsc::Receiver<Listing>),
    connections: BTreeMap<u64, Connection>,
    bound: Option<u64>,
    waiting: Option<Waiting>,
    jobs: VecDeque<Job>,
    switching: bool,
    workspace: Option<Workspace>,
    verified: Option<Manifest>,
    builds: BTreeMap<String, BuildReport>,
    notices: Vec<String>,
    checkouts: Vec<(Checkout, Option<bool>)>,
    problem: Option<Problem>,
    last_failure: Option<Problem>,
    step: Option<Step>,
    switching_to: Option<CheckoutRef>,
    writes: usize,
    next_op: u64,
    first_dirty: Option<Instant>,
    live_at: Option<Instant>,
}

fn disconnected() -> Problem {
    Problem::new(Code::Disconnected, "Studio is not connected")
        .with_action("Open the paired Studio window; rxk reconnects by itself.")
}

fn busy() -> Problem {
    Problem::new(Code::Busy, "another switch is already in progress")
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .expect("filesystem work does not panic")
}

impl Target {
    pub fn new(setup: Setup) -> Self {
        Target {
            config: setup.config,
            deployment: setup.deployment,
            repository: setup.repository,
            home: setup.home,
            shared: setup.shared,
            state: setup.state,
            state_file: setup.state_file,
            earlier: None,
            epoch: setup.epoch,
            timing: setup.timing,
            inbox: setup.inbox,
            wake: Arc::new(Notify::new()),
            listings: mpsc::channel(MAX_QUEUED_JOBS),
            connections: BTreeMap::new(),
            bound: None,
            waiting: None,
            jobs: VecDeque::new(),
            switching: false,
            workspace: None,
            verified: None,
            builds: BTreeMap::new(),
            notices: Vec::new(),
            checkouts: Vec::new(),
            problem: None,
            last_failure: None,
            step: None,
            switching_to: None,
            writes: 0,
            next_op: 0,
            first_dirty: None,
            live_at: None,
        }
    }

    pub async fn run(mut self) {
        self.list(None);
        let mut poll_at = None;
        loop {
            while let Some(job) = self.jobs.pop_front() {
                self.perform(job).await;
                self.step = None;
                self.publish();
            }
            if self.awaits_output() {
                poll_at.get_or_insert_with(|| Instant::now() + self.timing.root_poll);
            } else {
                poll_at = None;
            }
            let wake = self.wake.clone();
            tokio::select! {
                message = self.inbox.recv() => match message {
                    Some(message) => self.handle(message),
                    None => return,
                },
                Some(listing) = self.listings.1.recv() => self.accept_listing(listing),
                () = wake.notified() => {
                    let now = Instant::now();
                    let first = *self.first_dirty.get_or_insert(now);
                    self.live_at =
                        Some((now + self.timing.debounce).min(first + self.timing.debounce_max));
                }
                () = until(self.live_at) => {
                    self.live_at = None;
                    self.first_dirty = None;
                    self.jobs.push_back(Job::Live);
                }
                () = until(poll_at) => {
                    if self.output_returned().await {
                        self.enqueue_reconcile();
                    }
                    poll_at = None;
                }
            }
        }
    }

    fn awaits_output(&self) -> bool {
        !self.deployment.builds_everything
            && self.ready().is_ok()
            && matches!(&self.problem, Some(problem) if problem.code == Code::OutputMissing)
    }

    async fn output_returned(&mut self) -> bool {
        let active = self.state.active.as_ref();
        let Some((checkout, _)) = self.checkouts.iter().find(|(c, _)| Some(&c.id) == active) else {
            return false;
        };
        let base = checkout.path.clone();
        let mapping = self.deployment.mapping.clone();
        let files = self.shared.files.clone();
        let scan = move || Tree::scan(&base, &mapping, &files, &mut BTreeSet::new());
        let scanned = self.pump(blocking(scan)).await;
        let scanned = scanned.and_then(|tree| self.freeze(&tree));
        !matches!(scanned, Err(problem) if problem.code == Code::OutputMissing)
    }

    async fn pump<T>(&mut self, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        loop {
            tokio::select! {
                output = &mut work => return output,
                Some(message) = self.inbox.recv() => self.handle(message),
                Some(listing) = self.listings.1.recv() => self.accept_listing(listing),
            }
        }
    }

    fn handle(&mut self, message: Msg) {
        match message {
            Msg::Connected {
                conn,
                peer,
                tx,
                claims_window,
            } => {
                let studio = match peer {
                    Peer::Studio(info) => Some(info),
                    Peer::Cli => None,
                };
                self.connect(conn, studio, tx, claims_window);
            }
            Msg::Disconnected { conn } => {
                self.connections.remove(&conn);
                if self.bound == Some(conn) {
                    self.unbind();
                }
            }
            Msg::Inbound { conn, message } => self.receive(conn, message),
        }
        self.publish();
    }

    fn connect(
        &mut self,
        conn: u64,
        studio: Option<SessionInfo>,
        tx: mpsc::Sender<Outbound>,
        claims_window: bool,
    ) {
        if let Some(info) = &studio {
            let stale = self.connections.iter().find_map(|(old, connection)| {
                let same = connection.studio.as_ref().is_some_and(|s| s.id == info.id);
                same.then_some(*old)
            });
            if let Some(stale) = stale {
                self.connections.remove(&stale);
                if self.bound == Some(stale) {
                    self.unbind();
                }
            }
        }
        let known = studio.as_ref().is_some_and(|info| {
            let binding = self.state.binding.as_ref();
            binding.is_some_and(|b| b.session == info.id && b.place_id == info.place_id)
        });
        let is_studio = studio.is_some();
        let connection = Connection {
            tx,
            studio,
            last_state: None,
        };
        self.connections.insert(conn, connection);
        if known {
            self.bound = Some(conn);
            self.enqueue_reconcile();
        } else if claims_window && self.bound.is_none() {
            let _ = self.claim(conn);
        }
        if is_studio {
            self.list(None);
        }
    }

    fn unbind(&mut self) {
        self.bound = None;
        self.waiting = None;
        self.verified = None;
    }

    fn claim(&mut self, conn: u64) -> Result<(), Problem> {
        if self.switching {
            return Err(busy());
        }
        let info = self
            .connections
            .get(&conn)
            .and_then(|connection| connection.studio.clone())
            .ok_or_else(|| Problem::new(Code::Unbound, "only a Studio window can be selected"))?;
        if let Some(expected) = &self.deployment.place_id
            && *expected != info.place_id
        {
            return Err(Problem::new(
                Code::Unbound,
                format!(
                    "target `{}` is approved for place {expected}, but this window has place {}",
                    self.deployment.name, info.place_id
                ),
            ));
        }
        if self.bound == Some(conn) {
            return Ok(());
        }
        self.unbind();
        self.state.reopened = true;
        self.state.binding = Some(Binding {
            session: info.id,
            place_id: info.place_id,
        });
        self.save()?;
        self.bound = Some(conn);
        self.problem = None;
        self.enqueue_reconcile();
        Ok(())
    }

    fn receive(&mut self, conn: u64, message: Inbound) {
        match message {
            Inbound::Nodes {
                ctx,
                nodes,
                conflicts,
                last,
            } => {
                let Some(mut waiting) = self.take_waiting(conn, &ctx) else {
                    return;
                };
                waiting.nodes.extend(nodes);
                waiting.conflicts.extend(conflicts);
                if last {
                    let snapshot = Snapshot::new(waiting.nodes, waiting.conflicts);
                    let _ = waiting.tx.send(Answer::Nodes(snapshot));
                } else {
                    self.waiting = Some(waiting);
                }
            }
            Inbound::Staged { ctx } => {
                if let Some(waiting) = self.take_waiting(conn, &ctx) {
                    let _ = waiting.tx.send(Answer::Staged);
                }
            }
            Inbound::Failed {
                ctx,
                reason,
                conflicts,
                restored,
            } => {
                if let Some(waiting) = self.take_waiting(conn, &ctx) {
                    let _ = waiting.tx.send(Answer::Failed {
                        reason,
                        conflicts,
                        restored,
                    });
                }
            }
            Inbound::Mode { edit, place } => self.change_mode(conn, edit, place),
            Inbound::Changed => {
                if self.bound == Some(conn) && self.ready().is_ok() {
                    self.enqueue_reconcile();
                }
            }
            Inbound::Request { id, request, .. } => self.request(Caller { conn, id }, request),
            Inbound::Hello { .. } | Inbound::Auth { .. } | Inbound::Pong => {}
        }
    }

    fn take_waiting(&mut self, conn: u64, ctx: &Ctx) -> Option<Waiting> {
        if self.bound != Some(conn) {
            return None;
        }
        self.waiting.take_if(|waiting| waiting.ctx == *ctx)
    }

    fn change_mode(&mut self, conn: u64, edit: bool, place: String) {
        let Some(info) = self
            .connections
            .get_mut(&conn)
            .and_then(|connection| connection.studio.as_mut())
        else {
            return;
        };
        let place_changed = info.place_id != place;
        let resumed = edit && !info.edit;
        info.edit = edit;
        info.place_id = place;
        if self.bound != Some(conn) {
            return;
        }
        if place_changed {
            self.unbind();
            self.problem = Some(
                Problem::new(Code::Unbound, "the place in this window changed")
                    .with_action("Press Use this window to continue with the new place."),
            );
        } else if resumed {
            self.enqueue_reconcile();
        }
    }

    fn enqueue_reconcile(&mut self) {
        let queued = |job: &Job| {
            matches!(
                job,
                Job::Reconcile {
                    rollback: false,
                    ..
                }
            )
        };
        if !self.jobs.iter().any(queued) {
            self.jobs.push_back(Job::Reconcile {
                rollback: false,
                caller: None,
            });
        }
    }

    fn request(&mut self, caller: Caller, request: Request) {
        if self.jobs.len() >= MAX_QUEUED_JOBS {
            return self.respond(&caller, Err(busy()));
        }
        match request {
            Request::Targets => {}
            Request::Status => {
                let status = json!(self.status());
                self.respond(&caller, Ok(status));
            }
            Request::WorktreeList => self.list(Some(caller)),
            Request::Preview { checkout } => {
                self.jobs.push_back(Job::Preview { checkout, caller });
            }
            Request::Switch {
                checkout,
                token,
                take_over,
            } => {
                if self.switching {
                    return self.respond(&caller, Err(busy()));
                }
                self.switching = true;
                self.jobs.push_back(Job::Switch {
                    checkout,
                    token,
                    take_over,
                    caller,
                });
            }
            Request::Sync { wait } => {
                let waiter = wait.then(|| caller.clone());
                self.jobs.push_back(Job::Reconcile {
                    rollback: false,
                    caller: waiter,
                });
                if !wait {
                    let status = json!(self.status());
                    self.respond(&caller, Ok(status));
                }
            }
            Request::Retry => self.jobs.push_back(Job::Reconcile {
                rollback: true,
                caller: Some(caller),
            }),
            Request::Pause => {
                let result = self.set_paused(true);
                self.respond(&caller, result);
            }
            Request::Resume => {
                let result = self.set_paused(false);
                self.enqueue_reconcile();
                self.respond(&caller, result);
            }
            Request::Claim => {
                let result = self.claim(caller.conn).map(|()| json!(self.status()));
                self.respond(&caller, result);
            }
            Request::Locate { directory } => {
                self.jobs.push_back(Job::Locate { directory, caller });
            }
            Request::Explain { checkout, path } => self.jobs.push_back(Job::Explain {
                checkout,
                path,
                caller,
            }),
            Request::Ensure { checkout, paths } => self.jobs.push_back(Job::Ensure {
                checkout,
                paths,
                caller,
            }),
        }
    }

    fn set_paused(&mut self, paused: bool) -> Result<Value, Problem> {
        self.state.paused = paused;
        self.save()?;
        Ok(json!(self.status()))
    }

    fn respond(&mut self, caller: &Caller, result: Result<Value, Problem>) {
        let (result, error) = match result {
            Ok(value) => (Some(value), None),
            Err(problem) => (None, Some(problem)),
        };
        self.send(
            caller.conn,
            Outbound::Response {
                id: caller.id.clone(),
                result,
                error,
            },
        );
    }

    fn send(&mut self, conn: u64, message: Outbound) -> bool {
        let Some(connection) = self.connections.get(&conn) else {
            return false;
        };
        if connection.tx.try_send(message).is_ok() {
            return true;
        }
        self.connections.remove(&conn);
        if self.bound == Some(conn) {
            self.unbind();
        }
        false
    }

    fn save(&self) -> Result<(), Problem> {
        self.state.save(&self.state_file)
    }

    fn reference(&self, id: &str) -> CheckoutRef {
        let label = self
            .checkouts
            .iter()
            .find(|(checkout, _)| checkout.id == id)
            .map_or_else(|| "unavailable".into(), |(checkout, _)| checkout.label());
        CheckoutRef {
            id: id.into(),
            label,
        }
    }

    fn build_report(&self, id: &str) -> BuildReport {
        self.builds.get(id).cloned().unwrap_or_default()
    }

    fn status(&self) -> Status {
        let info = self
            .bound
            .and_then(|conn| self.connections.get(&conn))
            .and_then(|connection| connection.studio.as_ref());
        let any_studio = self.connections.values().any(|c| c.studio.is_some());
        let state = match info {
            None if any_studio => SyncState::Unbound,
            None => SyncState::Disconnected,
            Some(_) if self.state.paused => SyncState::Paused,
            Some(info) if !info.edit => SyncState::Playtest,
            Some(_) if self.switching_to.is_some() => SyncState::Switching,
            Some(_) if self.step.is_some() => SyncState::Syncing,
            Some(_) if self.problem.is_some() => SyncState::Blocked,
            Some(_) if self.verified.is_none() => SyncState::Recovering,
            Some(_) if self.state.active.is_none() => SyncState::Idle,
            Some(_) => SyncState::Verified,
        };
        let active = self.state.active.as_deref();
        let pending_paths = match (&self.state.pending, &self.problem) {
            (Some(pending), _) => {
                let paths = pending.changes.iter().take(MAX_PENDING_PATHS);
                paths.map(|change| display_path(&change.path)).collect()
            }
            (None, Some(problem)) => {
                let paths = problem.paths.iter().take(MAX_PENDING_PATHS);
                paths.cloned().collect()
            }
            (None, None) => Vec::new(),
        };
        Status {
            target: self.deployment.name.clone(),
            epoch: self.epoch.clone(),
            state,
            step: self.step,
            place: info.map(|info| info.name.clone()),
            place_id: info.map(|info| info.place_id.clone()),
            session: info.map(|info| info.id.clone()),
            active: active.map(|id| self.reference(id)),
            previous: self.state.previous.as_deref().map(|id| self.reference(id)),
            switching_to: self.switching_to.clone(),
            generation: self.state.generation,
            revision: self.state.revision,
            desired_revision: self
                .state
                .pending
                .as_ref()
                .map_or(self.state.revision, |pending| pending.revision),
            verified_revision: matches!(state, SyncState::Verified | SyncState::Idle)
                .then_some(self.state.revision),
            pending_paths,
            paused: self.state.paused,
            build: active.map(|id| self.build_report(id)).unwrap_or_default(),
            writes: self.writes,
            problem: self.problem.clone(),
            last_failure: self.last_failure.clone(),
            notices: self.notices.clone(),
        }
    }

    fn worktrees(&self) -> Vec<CheckoutInfo> {
        self.checkouts
            .iter()
            .map(|(checkout, dirty)| self.describe_checkout(checkout, *dirty))
            .collect()
    }

    fn describe_checkout(&self, checkout: &Checkout, dirty: Option<bool>) -> CheckoutInfo {
        CheckoutInfo {
            id: checkout.id.clone(),
            label: checkout.label(),
            path: checkout.path.display().to_string(),
            dirty,
            build: self.build_report(&checkout.id),
            active: self.state.active.as_ref() == Some(&checkout.id),
            previous: self.state.previous.as_ref() == Some(&checkout.id),
        }
    }

    fn publish(&mut self) {
        if self.connections.values().all(|c| c.studio.is_none()) {
            return;
        }
        let status = self.status();
        let worktrees = self.worktrees();
        let key = digest(&serde_json::to_vec(&(&status, &worktrees)).expect("state serialises"));
        let studios: Vec<u64> = self
            .connections
            .iter()
            .filter(|(_, connection)| connection.studio.is_some())
            .map(|(conn, _)| *conn)
            .collect();
        for conn in studios {
            let window = if self.bound == Some(conn) {
                Window::Active
            } else {
                Window::Available
            };
            let marker = format!("{window:?}{key}");
            let connection = self.connections.get_mut(&conn).expect("listed above");
            if connection.last_state.as_ref() == Some(&marker) {
                continue;
            }
            connection.last_state = Some(marker);
            self.send(
                conn,
                Outbound::State {
                    window,
                    status: Box::new(status.clone()),
                    worktrees: worktrees.clone(),
                },
            );
        }
    }

    fn advance(&mut self, step: Step) {
        self.step = Some(step);
        self.publish();
    }

    fn connected(&self) -> Result<&SessionInfo, Problem> {
        self.bound
            .and_then(|conn| self.connections.get(&conn))
            .and_then(|connection| connection.studio.as_ref())
            .ok_or_else(disconnected)
    }

    fn ready(&self) -> Result<(), Problem> {
        let info = self.connected()?;
        if self.state.paused {
            return Err(Problem::new(Code::Paused, "sync is paused").with_action("Press Resume."));
        }
        if !info.edit {
            return Err(Problem::new(Code::Playtest, "a playtest is running")
                .with_action("Stop the playtest; rxk then catches up."));
        }
        Ok(())
    }

    async fn perform(&mut self, job: Job) {
        match job {
            Job::Live => {
                if self.ready().is_ok() && self.state.active.is_some() {
                    let result = self.live().await;
                    self.settle(result);
                }
            }
            Job::Reconcile { rollback, caller } => {
                let result = match self.ready() {
                    Ok(()) => {
                        let result = self.reconcile(rollback).await;
                        self.settle(result.clone());
                        result
                    }
                    Err(problem) => Err(problem),
                };
                if let Some(caller) = caller {
                    self.step = None;
                    let result = result.map(|()| json!(self.status()));
                    self.respond(&caller, result);
                }
            }
            Job::Preview { checkout, caller } => {
                let result = self.preview(checkout).await.map(|preview| json!(preview));
                self.respond(&caller, result);
            }
            Job::Switch {
                checkout,
                token,
                take_over,
                caller,
            } => {
                let result = self.switch(checkout, token, take_over).await;
                self.switching = false;
                self.switching_to = None;
                self.step = None;
                self.last_failure = result.as_ref().err().cloned();
                self.respond(&caller, result.map(|()| json!(self.status())));
            }
            Job::Locate { directory, caller } => {
                let result = self.locate(PathBuf::from(directory)).await;
                self.respond(&caller, result.map(|checkout| json!(checkout)));
            }
            Job::Explain {
                checkout,
                path,
                caller,
            } => {
                let result = self.explain(&checkout, &path).await;
                self.respond(&caller, result.map(|explanation| json!(explanation)));
            }
            Job::Ensure {
                checkout,
                paths,
                caller,
            } => {
                let result = self.ensure(&checkout, &paths).await;
                self.respond(&caller, result.map(|ensured| json!(ensured)));
            }
        }
    }

    fn settle(&mut self, result: Result<(), Problem>) {
        match result {
            Ok(()) => self.problem = None,
            Err(problem) => {
                self.verified = None;
                if problem.code == Code::OutputMissing
                    && !self.deployment.builds_everything
                    && let Some(workspace) = self.workspace.take()
                {
                    self.shared.watchers.forget(&workspace.checkout.path);
                }
                let transient = matches!(
                    problem.code,
                    Code::Disconnected | Code::Paused | Code::Playtest
                );
                self.problem = (!transient).then_some(problem);
            }
        }
    }

    fn list(&self, caller: Option<Caller>) {
        let repository = self.repository.clone();
        let results = self.listings.0.clone();
        tokio::spawn(async move {
            let result = async {
                let mut tasks = tokio::task::JoinSet::new();
                for (index, checkout) in repository.checkouts().await?.into_iter().enumerate() {
                    tasks.spawn(async move {
                        let dirty = checkout.is_dirty().await;
                        (index, checkout, dirty)
                    });
                }
                let mut listed = tasks.join_all().await;
                listed.sort_by_key(|(index, ..)| *index);
                Ok(listed.into_iter().map(|(_, c, d)| (c, d)).collect())
            };
            let result = result.await;
            let _ = results.send(Listing { caller, result }).await;
        });
    }

    fn accept_listing(&mut self, listing: Listing) {
        let result = listing.result.map(|checkouts| {
            self.checkouts = checkouts;
            json!(self.worktrees())
        });
        if let Some(caller) = listing.caller {
            self.respond(&caller, result);
        }
        self.publish();
    }

    async fn find_checkout(&mut self, id: &str) -> Result<Checkout, Problem> {
        let repository = self.repository.clone();
        let id = id.to_string();
        let checkout = self
            .pump(async move { repository.checkout(&id).await })
            .await?;
        if let Some(known) = self
            .checkouts
            .iter_mut()
            .find(|(known, _)| known.id == checkout.id)
        {
            known.0 = checkout.clone();
        } else {
            self.checkouts.push((checkout.clone(), None));
        }
        Ok(checkout)
    }

    fn open(&self, checkout: Checkout) -> Result<Workspace, Problem> {
        let mut watched = self.inputs();
        match &self.deployment.mapping {
            Mapping::Project(file) => watched.push(file.clone()),
            Mapping::Roots(roots) if watched.is_empty() => {
                watched.extend(roots.iter().map(|root| root.path.clone()));
            }
            Mapping::Roots(_) => {}
        }
        let wake = self.wake.clone();
        let watch = self.shared.watchers.open(&checkout.path, &watched, wake)?;
        Ok(Workspace {
            checkout,
            watch,
            tree: None,
        })
    }

    fn inputs(&self) -> Vec<String> {
        let steps = self.deployment.steps.iter();
        steps.flat_map(|step| step.inputs.clone()).collect()
    }

    fn worth_watching(&self, seen: BTreeSet<String>) -> Vec<String> {
        let steps = &self.deployment.steps;
        let compiles_itself = steps.iter().any(|step| step.output.is_none());
        let is_built = |path: &str| {
            let outputs = steps.iter().filter_map(|step| step.output.as_deref());
            let is_output = outputs.into_iter().any(|output| is_within(path, output));
            is_output || (compiles_itself && !path.ends_with(".json") && !is_packaged(path))
        };
        seen.into_iter().filter(|path| !is_built(path)).collect()
    }

    async fn scan(&mut self, workspace: &mut Workspace) -> Result<Frozen, Problem> {
        workspace.tree = None;
        for _ in 0..MAX_PREPARE_ATTEMPTS {
            let base = workspace.checkout.path.clone();
            let mapping = self.deployment.mapping.clone();
            let files = self.shared.files.clone();
            let (scanned, seen) = self
                .pump(blocking(move || {
                    let mut seen = BTreeSet::new();
                    let scanned = Tree::scan(&base, &mapping, &files, &mut seen);
                    (scanned, seen)
                }))
                .await;
            let seen = self.worth_watching(seen);
            if workspace.watch.covers(&seen) {
                let tree = workspace.tree.insert(scanned?);
                return self.freeze(tree);
            }
            workspace.watch.extend(&seen)?;
        }
        Err(Problem::new(
            Code::SourceChanged,
            "the synced directories kept changing while they were read",
        ))
    }

    fn freeze(&self, tree: &Tree) -> Result<Frozen, Problem> {
        let frozen = tree.freeze()?;
        let needs_every_root = matches!(self.deployment.mapping, Mapping::Roots(_));
        let is_empty = frozen.manifest.0.values().all(|node| node.digest.is_none());
        let owns_scripts = |empty: &Unpopulated| {
            self.state.owned.0.iter().any(|(path, node)| {
                node.digest.is_some()
                    && path.starts_with(&empty.instance)
                    && !empty.others.iter().any(|other| path.starts_with(other))
            })
        };
        let suspicious = frozen.unpopulated.iter().find(|empty| {
            let may_wipe = !self.deployment.builds_everything && owns_scripts(empty);
            needs_every_root || is_empty || may_wipe
        });
        match suspicious {
            Some(empty) => Err(Problem {
                message: format!("managed directory `{}` contains no scripts", empty.path),
                ..missing_root(&empty.path)
            }),
            None => Ok(frozen),
        }
    }

    async fn prepare(&mut self, workspace: &mut Workspace) -> Result<Frozen, Problem> {
        workspace.checkout.verify()?;
        workspace.watch.take();
        if self.deployment.steps.is_empty() {
            self.scan(workspace).await
        } else {
            self.compile(workspace).await
        }
    }

    fn report_build(&mut self, id: &str, state: BuildState, message: Option<String>) {
        let report = BuildReport { state, message };
        self.builds.insert(id.to_string(), report);
        self.publish();
    }

    async fn compile(&mut self, workspace: &mut Workspace) -> Result<Frozen, Problem> {
        let id = workspace.checkout.id.clone();
        let trust = self.home.trust()?;
        if !trust.approves_build(&self.repository.key(), &self.config, &id) {
            self.report_build(&id, BuildState::Untrusted, None);
            return Err(Problem::new(
                Code::BuildUntrusted,
                format!("checkout {id} is not trusted to run the build command"),
            )
            .with_action(format!("Review the checkout, then run `rxk trust {id}`.")));
        }
        let proofs = self.shared.builds.of(&id);
        let mut proofs = self.pump(proofs.lock_owned()).await;
        let mut built = None;
        for step in self.deployment.steps.clone() {
            built = self.run_step(workspace, &step, &mut proofs).await?;
        }
        self.report_build(&id, BuildState::Succeeded, None);
        match built {
            Some(frozen) => Ok(frozen),
            None => self.scan(workspace).await,
        }
    }

    async fn run_step(
        &mut self,
        workspace: &mut Workspace,
        step: &BuildStep,
        proofs: &mut Proofs,
    ) -> Result<Option<Frozen>, Problem> {
        let id = workspace.checkout.id.clone();
        for _ in 0..MAX_PREPARE_ATTEMPTS {
            let before = self.fingerprint(workspace, &step.inputs).await?;
            if let Some(proof) = proofs.get(&step.name)
                && proof.inputs == before
                && let Ok((output, frozen)) = self.output_of(workspace, step).await
                && output == proof.output
            {
                return Ok(frozen);
            }
            self.advance(Step::Building);
            self.report_build(&id, BuildState::Building, None);
            proofs.remove(&step.name);
            let (path, command) = (workspace.checkout.path.clone(), step.clone());
            let result = self
                .pump(async move { compile::run(&path, &command).await })
                .await;
            let after = self.fingerprint(workspace, &step.inputs).await;
            if after.as_ref() != Ok(&before) {
                continue;
            }
            let built = match result {
                Ok(()) => self.output_of(workspace, step).await,
                Err(problem) => Err(problem),
            };
            let (output, frozen) = built.inspect_err(|problem| {
                self.report_build(&id, BuildState::Failed, Some(problem.message.clone()));
            })?;
            let proof = Proof {
                inputs: before,
                output,
            };
            proofs.insert(step.name.clone(), proof);
            return Ok(frozen);
        }
        let problem = Problem::new(
            Code::BuildFailed,
            "build inputs kept changing while the build ran",
        );
        self.report_build(&id, BuildState::Failed, Some(problem.message.clone()));
        Err(problem)
    }

    async fn output_of(
        &mut self,
        workspace: &mut Workspace,
        step: &BuildStep,
    ) -> Result<(Digest, Option<Frozen>), Problem> {
        match &step.output {
            Some(output) => {
                let output = std::slice::from_ref(output);
                Ok((self.fingerprint(workspace, output).await?, None))
            }
            None => {
                let frozen = self.scan(workspace).await?;
                Ok((frozen.manifest.digest(), Some(frozen)))
            }
        }
    }

    async fn fingerprint(
        &mut self,
        workspace: &Workspace,
        paths: &[String],
    ) -> Result<Digest, Problem> {
        let (path, paths) = (workspace.checkout.path.clone(), paths.to_vec());
        self.pump(blocking(move || compile::fingerprint(&path, &paths)))
            .await
    }

    fn next_ctx(&mut self) -> Result<Ctx, Problem> {
        self.connected()?;
        let binding = self.state.binding.clone().ok_or_else(disconnected)?;
        self.next_op += 1;
        Ok(Ctx {
            target: self.deployment.name.clone(),
            session: binding.session,
            place: binding.place_id,
            epoch: self.epoch.clone(),
            generation: self.state.generation,
            op: self.next_op.to_string(),
        })
    }

    async fn ask(
        &mut self,
        ctx: &Ctx,
        message: Outbound,
        limit: Duration,
    ) -> Result<Answer, Problem> {
        let conn = self.bound.ok_or_else(disconnected)?;
        let (tx, rx) = oneshot::channel();
        self.waiting = Some(Waiting {
            ctx: ctx.clone(),
            nodes: Vec::new(),
            conflicts: Vec::new(),
            tx,
        });
        if !self.send(conn, message) {
            return Err(disconnected());
        }
        let answer = self.pump(timeout(limit, rx)).await;
        self.waiting = None;
        match answer {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(_)) => Err(disconnected()),
            Err(_) => {
                self.connections.remove(&conn);
                if self.bound == Some(conn) {
                    self.unbind();
                }
                Err(Problem::new(
                    Code::Timeout,
                    "Studio did not answer in time; its state is unconfirmed",
                )
                .with_action("rxk reconnects and compares the live tree before continuing."))
            }
        }
    }

    fn scope(&self, desired: &Manifest) -> Scope {
        let state = &self.state;
        let pending = state.pending.iter().flat_map(|pending| &pending.changes);
        let managed = state
            .owned
            .0
            .keys()
            .chain(state.removed.0.keys())
            .chain(self.earlier.iter().flat_map(Versions::keys))
            .chain(pending.map(|change| &change.path))
            .chain(desired.0.keys());
        let anchors: BTreeSet<_> = topmost(desired.0.keys())
            .into_iter()
            .filter_map(|path| Some(path.split_last()?.1.to_vec()))
            .collect();
        Scope {
            anchors: anchors.into_iter().collect(),
            paths: topmost(managed),
        }
    }

    async fn snapshot(&mut self, desired: &Manifest) -> Result<Snapshot, Problem> {
        if self.state.reopened && self.earlier.is_none() {
            let file = self.state_file.clone();
            self.earlier = Some(self.pump(blocking(move || earlier(&file))).await?);
        }
        let ctx = self.next_ctx()?;
        let message = Outbound::Snapshot {
            ctx: ctx.clone(),
            scope: self.scope(desired),
        };
        match self.ask(&ctx, message, self.timing.snapshot).await? {
            Answer::Nodes(snapshot) => Ok(snapshot),
            Answer::Failed { reason, .. } => Err(Problem::new(Code::StudioFailed, reason)),
            Answer::Staged => Err(unexpected_answer()),
        }
    }

    async fn recover(&mut self, rollback: bool) -> Result<(), Problem> {
        let Some(pending) = self.state.pending.clone() else {
            return Ok(());
        };
        let snapshot = self.snapshot(&Manifest::default()).await?;
        let (summary, paths) = match classify(&pending.changes, &snapshot) {
            Interrupted::Applied => return self.finalise(&pending),
            Interrupted::Original => {
                self.state.pending = None;
                return self.save();
            }
            Interrupted::Mixed(paths) => ("was only partly applied", paths),
            Interrupted::Uncertain(paths) => ("left content rxk does not recognise", paths),
        };
        if rollback || !pending.switch {
            return Ok(());
        }
        Err(Problem::new(
            Code::Interrupted,
            format!("the last switch was interrupted and {summary}"),
        )
        .with_paths(paths.iter().map(|path| display_path(path)))
        .with_action("Press Retry to return to the active checkout."))
    }

    async fn reconcile(&mut self, rollback: bool) -> Result<(), Problem> {
        self.verified = None;
        self.advance(Step::Checking);
        self.recover(rollback).await?;
        let active = self.state.active.clone();
        let Some(id) = active else {
            if self.state.pending.is_none() {
                self.verified = Some(Manifest::default());
                return Ok(());
            }
            let snapshot = self.snapshot(&Manifest::default()).await?;
            let plan = self.plan(&snapshot, &Manifest::default());
            return self.converge(plan, &Frozen::empty(), None).await;
        };
        let mut workspace = match self.workspace.take() {
            Some(open) if open.checkout.id == id && open.checkout.verify().is_ok() => open,
            _ => {
                let checkout = self.find_checkout(&id).await?;
                self.open(checkout)?
            }
        };
        let settled = self.settled_plan(&mut workspace).await;
        self.workspace = Some(workspace);
        let (plan, frozen) = settled?;
        self.converge(plan, &frozen, Some(id)).await
    }

    async fn settled_plan(&mut self, workspace: &mut Workspace) -> Result<(Plan, Frozen), Problem> {
        loop {
            self.advance(Step::Preparing);
            let frozen = self.prepare(workspace).await?;
            self.advance(Step::Checking);
            let snapshot = self.snapshot(&frozen.manifest).await?;
            let plan = self.plan(&snapshot, &frozen.manifest);
            if plan.only_adds() || self.deployment.builds_everything {
                return Ok((plan, frozen));
            }
            self.pump(sleep(self.timing.removal_settle)).await;
            workspace.checkout.verify()?;
            if workspace.watch.is_quiet() {
                return Ok((plan, frozen));
            }
        }
    }

    async fn converge(
        &mut self,
        plan: Plan,
        frozen: &Frozen,
        to: Option<String>,
    ) -> Result<(), Problem> {
        if !plan.conflicts.is_empty() {
            return Err(Problem::from_conflicts(&plan.conflicts));
        }
        let goal = Goal {
            to,
            switch: false,
            label: "rxk: sync".into(),
        };
        self.execute(plan, frozen, goal).await
    }

    fn plan(&self, snapshot: &Snapshot, desired: &Manifest) -> Plan {
        let pending = self.state.pending.iter().flat_map(|p| p.changes.clone());
        let earlier = self.earlier.iter().flat_map(|e| still_held(e, snapshot));
        plan(
            &self.state.owned,
            &self.state.removed,
            &pending.chain(earlier).collect::<Vec<_>>(),
            snapshot,
            desired,
        )
    }

    async fn live(&mut self) -> Result<(), Problem> {
        let (Some(verified), Some(mut workspace)) = (self.verified.clone(), self.workspace.take())
        else {
            return self.reconcile(false).await;
        };
        if workspace.watch.is_quiet() {
            self.workspace = Some(workspace);
            return Ok(());
        }
        let result = self.live_changes(&mut workspace, &verified).await;
        self.workspace = Some(workspace);
        match result? {
            Some((plan, frozen)) => {
                let active = self.state.active.clone();
                self.converge(plan, &frozen, active).await
            }
            None => self.reconcile(false).await,
        }
    }

    async fn live_changes(
        &mut self,
        workspace: &mut Workspace,
        verified: &Manifest,
    ) -> Result<Option<(Plan, Frozen)>, Problem> {
        loop {
            workspace.checkout.verify()?;
            let dirty = workspace.watch.take();
            let Some(tree) = workspace.tree.as_mut() else {
                return Ok(None);
            };
            if !self.deployment.steps.is_empty() || dirty.rescan {
                return Ok(None);
            }
            let mut seen = BTreeSet::new();
            match tree.refresh(&dirty.paths, &mut seen) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(problem) => {
                    workspace.tree = None;
                    workspace.checkout.verify()?;
                    return Err(problem);
                }
            }
            if !workspace.watch.covers(&self.worth_watching(seen)) {
                return Ok(None);
            }
            let frozen = self.freeze(tree)?;
            let plan = plan(
                &self.state.owned,
                &self.state.removed,
                &[],
                &Snapshot::assume(verified),
                &frozen.manifest,
            );
            if plan.only_adds() {
                return Ok(Some((plan, frozen)));
            }
            self.pump(sleep(self.timing.removal_settle)).await;
            if workspace.watch.is_quiet() {
                workspace.checkout.verify()?;
                return Ok(Some((plan, frozen)));
            }
        }
    }

    async fn execute(&mut self, plan: Plan, frozen: &Frozen, goal: Goal) -> Result<(), Problem> {
        if !goal.switch && plan.changes.is_empty() {
            self.writes = 0;
            let settled = self.state.pending.is_none() && !self.state.reopened;
            if self.state.owned != plan.owned_now || !settled {
                self.adopt(plan.owned_now)?;
                self.state.pending = None;
                self.save()?;
            }
            self.accept(frozen);
            return Ok(());
        }
        self.advance(Step::Applying);
        self.ready()?;
        let ctx = self.next_ctx()?;
        let mut ops = Vec::new();
        let mut bytes = 0;
        for change in ordered(&plan.changes) {
            let op = operation(change, frozen)?;
            let size = op.source.as_ref().map_or(0, String::len) + 256;
            if bytes + size > STAGE_BYTES && !ops.is_empty() {
                let chunk = Outbound::Stage {
                    ctx: ctx.clone(),
                    ops: std::mem::take(&mut ops),
                };
                bytes = 0;
                match self.ask(&ctx, chunk, self.timing.snapshot).await? {
                    Answer::Staged => {}
                    Answer::Failed { reason, .. } => {
                        return Err(Problem::new(Code::StudioFailed, reason));
                    }
                    Answer::Nodes(_) => return Err(unexpected_answer()),
                }
            }
            bytes += size;
            ops.push(op);
        }
        self.ready()?;
        let transition = Transition {
            op: ctx.op.clone(),
            switch: goal.switch,
            from: self.state.active.clone(),
            to: goal.to,
            revision: self.state.revision + 1,
            changes: plan.changes,
        };
        self.adopt(plan.owned_now)?;
        self.state.pending = Some(transition.clone());
        self.save()?;
        let apply = Outbound::Apply {
            ctx: ctx.clone(),
            ops,
            total: transition.changes.len(),
            label: goal.label,
            scope: self.scope(&frozen.manifest),
            full: goal.switch,
        };
        let observed = match self.ask(&ctx, apply, self.timing.apply).await? {
            Answer::Nodes(observed) => observed,
            Answer::Failed {
                reason,
                conflicts,
                restored,
            } => {
                if restored {
                    self.state.pending = None;
                    self.save()?;
                }
                return Err(studio_failure(reason, &conflicts, restored));
            }
            Answer::Staged => return Err(unexpected_answer()),
        };
        self.advance(Step::Verifying);
        verify(
            &transition.changes,
            &observed,
            goal.switch.then_some(frozen),
        )?;
        self.finalise(&transition)?;
        self.writes = transition.changes.len();
        self.accept(frozen);
        Ok(())
    }

    fn adopt(&mut self, owned: Manifest) -> Result<(), Problem> {
        retire(&self.state_file, &self.state.owned, &owned)?;
        self.state.owned = owned;
        self.state.reopened = false;
        self.earlier = None;
        Ok(())
    }

    fn accept(&mut self, frozen: &Frozen) {
        self.verified = Some(frozen.manifest.clone());
        self.notices.clone_from(&frozen.notes);
    }

    fn finalise(&mut self, transition: &Transition) -> Result<(), Problem> {
        let mut next = self.state.clone();
        apply_changes(&mut next.owned, &transition.changes);
        for change in &transition.changes {
            match (&change.before, &change.after) {
                (Some(node), None) => next.removed.0.insert(change.path.clone(), node.clone()),
                _ => next.removed.0.remove(&change.path),
            };
        }
        next.revision = transition.revision;
        next.pending = None;
        if transition.switch && next.active != transition.to {
            next.previous = next.active.take();
            next.active = transition.to.clone();
        }
        retire(&self.state_file, &self.state.owned, &next.owned)?;
        next.save(&self.state_file)?;
        self.state = next;
        Ok(())
    }

    async fn locate(&mut self, directory: PathBuf) -> Result<CheckoutInfo, Problem> {
        let repository = self.repository.clone();
        let found = async move {
            let checkout = repository.checkout_containing(&directory).await?;
            let dirty = checkout.is_dirty().await;
            Ok((checkout, dirty))
        };
        let (checkout, dirty) = self.pump(found).await?;
        Ok(self.describe_checkout(&checkout, dirty))
    }

    async fn read_tree(&mut self, checkout: &Checkout) -> Result<Tree, Problem> {
        if let Some(workspace) = &self.workspace
            && workspace.checkout.id == checkout.id
            && self.verified.is_some()
            && let Some(tree) = &workspace.tree
        {
            return Ok(tree.clone());
        }
        let base = checkout.path.clone();
        let mapping = self.deployment.mapping.clone();
        let files = self.shared.files.clone();
        let mut seen = BTreeSet::new();
        let scan = move || Tree::scan(&base, &mapping, &files, &mut seen);
        self.pump(blocking(scan)).await
    }

    async fn explain(&mut self, id: &str, path: &str) -> Result<Explanation, Problem> {
        let checkout = self.find_checkout(id).await?;
        let tree = self.read_tree(&checkout).await;
        let found = trace::find(&checkout.path, &self.deployment, tree.as_ref(), path);
        let outputs = tree.and_then(|tree| tree.freeze());
        let outputs = outputs.map_or_else(|_| Manifest::default(), |frozen| frozen.manifest);
        let status = self.status();
        Ok(Explanation {
            package: trace::package(&checkout.path, &self.deployment, path),
            target: status.target,
            place_id: status.place_id.or_else(|| self.deployment.place_id.clone()),
            active: self.state.active.as_deref() == Some(id),
            worktree_id: checkout.id,
            session: status.session,
            state: status.state,
            trace: trace::describe(path, &found, &outputs),
        })
    }

    fn require_active(&self, id: &str) -> Result<(), Problem> {
        if self.state.active.as_deref() == Some(id) {
            return Ok(());
        }
        let shown = match &self.state.active {
            Some(active) => format!("Studio shows {}", self.reference(active).label),
            None => "no worktree is active yet".into(),
        };
        Err(Problem::new(
            Code::InactiveWorktree,
            format!("{shown}, so nothing from worktree {id} was synced"),
        )
        .with_action("Ask the developer to switch in the rxk panel."))
    }

    async fn ensure(&mut self, id: &str, paths: &[String]) -> Result<Ensured, Problem> {
        self.require_active(id)?;
        if self.bound.is_none() && self.connections.values().any(|c| c.studio.is_some()) {
            return Err(Problem::new(Code::Unbound, "no Studio window is selected")
                .with_action("Ask the developer to press \"Use this window\" in the rxk panel."));
        }
        self.ready()?;
        let result = self.reconcile(false).await;
        self.settle(result.clone());
        result?;
        self.require_active(id)?;

        let checkout = self.find_checkout(id).await?;
        let verified = self.verified.clone().unwrap_or_default();
        let tree = self.read_tree(&checkout).await;
        let mut results = Vec::new();
        for path in paths {
            let found = trace::find(&checkout.path, &self.deployment, tree.as_ref(), path);
            match &found {
                Found::Unsynced(reason) => {
                    return Err(Problem::new(Code::NotSynced, format!("{path}: {reason}"))
                        .with_paths([path.clone()])
                        .with_action(
                            "The other files were synced. Use sync_explain on this one.",
                        ));
                }
                Found::Output {
                    instances,
                    is_root: false,
                    exists: true,
                } if !instances.iter().all(|path| verified.0.contains_key(path)) => {
                    return Err(Problem::new(
                        Code::SourceChanged,
                        format!("{path} changed while it was being verified"),
                    )
                    .with_paths([path.clone()]));
                }
                _ => {}
            }
            results.push(trace::describe(path, &found, &verified));
        }
        let status = self.status();
        let build = self.build_report(id).state;
        Ok(Ensured {
            target: status.target,
            place_id: status.place_id,
            workspace: checkout.path.display().to_string(),
            worktree_id: checkout.id,
            generation: status.generation,
            session: status.session,
            epoch: status.epoch,
            revision: status.revision,
            build,
            state: match build {
                BuildState::Succeeded if self.deployment.builds_everything => Assurance::Verified,
                _ => Assurance::OutputVerified,
            },
            paths: results.iter().flat_map(|r| r.instances.clone()).collect(),
            writes: self.writes,
            results,
        })
    }

    fn take_over(&mut self, matching: Manifest) -> Result<(), Problem> {
        let mut next = self.state.clone();
        next.owned.0.extend(matching.0);
        next.save(&self.state_file)?;
        self.state = next;
        Ok(())
    }

    fn destination(&self, checkout: Option<String>) -> Result<String, Problem> {
        checkout
            .or_else(|| self.state.previous.clone())
            .ok_or_else(|| Problem::new(Code::NoPrevious, "there is no previous checkout yet"))
    }

    async fn preview(&mut self, checkout: Option<String>) -> Result<Preview, Problem> {
        let id = self.destination(checkout)?;
        self.connected()?;
        let checkout = self.find_checkout(&id).await?;
        let mut workspace = self.open(checkout)?;
        let frozen = self.prepare(&mut workspace).await?;
        let snapshot = self.snapshot(&frozen.manifest).await?;
        let plan = self.plan(&snapshot, &frozen.manifest);
        Ok(self.describe(&id, &plan, &frozen))
    }

    fn describe(&self, id: &str, plan: &Plan, frozen: &Frozen) -> Preview {
        let session = self.state.binding.as_ref().map(|binding| &binding.session);
        let basis = (
            session,
            self.state.revision,
            &self.state.active,
            id,
            frozen.manifest.digest(),
            &plan.changes,
            &plan.conflicts,
        );
        Preview {
            token: digest(&serde_json::to_vec(&basis).expect("preview serialises"))[..16].into(),
            from: self.state.active.as_deref().map(|id| self.reference(id)),
            to: self.reference(id),
            revision: self.state.revision,
            create: plan.count(Kind::Create),
            update: plan.count(Kind::Update),
            replace: plan.count(Kind::Replace),
            remove: plan.count(Kind::Remove),
            unchanged: plan.unchanged,
            changes: plan
                .changes
                .iter()
                .take(MAX_PREVIEW_CHANGES)
                .map(PreviewChange::new)
                .collect(),
            hidden_changes: plan.changes.len().saturating_sub(MAX_PREVIEW_CHANGES),
            matching: plan.matching.0.len(),
            matching_paths: plan
                .matching
                .0
                .keys()
                .take(MAX_PREVIEW_CHANGES)
                .map(|path| display_path(path))
                .collect(),
            conflicts: plan
                .conflicts
                .iter()
                .map(|c| format!("{}: {}", display_path(&c.path), c.reason))
                .collect(),
            build: self.build_report(id),
            notices: frozen.notes.clone(),
        }
    }

    async fn switch(
        &mut self,
        checkout: Option<String>,
        token: Option<String>,
        take_over: bool,
    ) -> Result<(), Problem> {
        self.ready()?;
        let id = self.destination(checkout)?;
        self.switching_to = Some(self.reference(&id));
        self.advance(Step::Preparing);
        self.recover(false).await?;
        if self.state.pending.is_some() {
            let result = self.reconcile(false).await;
            self.settle(result.clone());
            result?;
        }
        let checkout = self.find_checkout(&id).await?;
        self.switching_to = Some(self.reference(&id));
        let mut workspace = self.open(checkout)?;
        for _ in 0..MAX_PREPARE_ATTEMPTS {
            self.advance(Step::Preparing);
            let frozen = self.prepare(&mut workspace).await?;
            self.advance(Step::Checking);
            self.ready()?;
            self.state.generation += 1;
            self.save()?;
            let snapshot = self.snapshot(&frozen.manifest).await?;
            let mut plan = self.plan(&snapshot, &frozen.manifest);
            let preview = self.describe(&id, &plan, &frozen);
            if !plan.conflicts.is_empty() {
                let mut problem = Problem::from_conflicts(&plan.conflicts);
                problem.preview = Some(Box::new(preview));
                return Err(problem);
            }
            let outdated = match &token {
                Some(token) if *token != preview.token => {
                    Some("something changed after this preview; review the new one")
                }
                None if take_over => Some("review what would be taken over first"),
                _ => None,
            };
            if let Some(message) = outdated {
                let mut problem = Problem::new(Code::PreviewOutdated, message);
                problem.preview = Some(Box::new(preview));
                return Err(problem);
            }
            workspace.checkout.verify()?;
            if !workspace.watch.is_quiet() {
                continue;
            }
            let goal = Goal {
                to: Some(id.clone()),
                switch: true,
                label: format!("rxk: switch to {}", workspace.checkout.label()),
            };
            let matching = std::mem::take(&mut plan.matching);
            let mut result = self.execute(plan, &frozen, goal).await;
            if result.is_ok() && take_over {
                result = self.take_over(matching);
            }
            if result.is_ok() {
                self.workspace = Some(workspace);
                self.problem = None;
                self.wake.notify_one();
            } else if self.state.pending.is_some() {
                self.settle(result.clone());
                self.enqueue_reconcile();
            }
            return result;
        }
        Err(Problem::new(
            Code::SourceChanged,
            "the checkout kept changing while it was being prepared",
        )
        .with_action("Wait for the running build or editor to finish, then switch again."))
    }
}

fn unexpected_answer() -> Problem {
    Problem::new(Code::Protocol, "Studio sent an unexpected answer")
}

fn studio_failure(reason: String, conflicts: &[Conflict], restored: bool) -> Problem {
    if !conflicts.is_empty() {
        return Problem::from_conflicts(conflicts);
    }
    let outcome = if restored {
        "Studio was restored"
    } else {
        "Studio could not be fully restored"
    };
    Problem::new(Code::StudioFailed, format!("{reason}. {outcome}."))
        .with_action("Press Retry once the cause is resolved.")
}

fn ordered(changes: &[Change]) -> impl Iterator<Item = &Change> {
    let written = changes.iter().filter(|c| c.after.is_some());
    let removed = changes.iter().rev().filter(|c| c.after.is_none());
    written.chain(removed)
}

fn operation(change: &Change, frozen: &Frozen) -> Result<Op, Problem> {
    let node = change.after.as_ref().or(change.before.as_ref());
    let after = change.after.as_ref().and_then(|node| node.digest.clone());
    let source = match &after {
        Some(expected) => Some(frozen.source(&change.path, expected)?),
        None => None,
    };
    Ok(Op {
        path: change.path.clone(),
        kind: change.kind().into(),
        class: node.map_or("", |node| node.class.name()).to_string(),
        was: match (change.kind(), &change.before) {
            (Kind::Replace, Some(before)) => Some(before.class.name().into()),
            _ => None,
        },
        before: change.before.as_ref().and_then(|node| node.digest.clone()),
        after,
        source,
    })
}

fn verify(
    changes: &[Change],
    observed: &Snapshot,
    whole_tree: Option<&Frozen>,
) -> Result<(), Problem> {
    let mut wrong: Vec<String> = changes
        .iter()
        .filter(|change| !observed.holds(&change.path, change.after.as_ref()))
        .map(|change| display_path(&change.path))
        .collect();
    if let Some(frozen) = whole_tree {
        let mismatched = frozen
            .manifest
            .0
            .iter()
            .filter(|(path, node)| !observed.holds(path, Some(node)))
            .map(|(path, _)| display_path(path));
        wrong.extend(mismatched);
        wrong.extend(observed.conflicts.iter().map(|c| display_path(&c.path)));
    }
    if wrong.is_empty() {
        return Ok(());
    }
    wrong.sort();
    wrong.dedup();
    Err(Problem::new(
        Code::StudioFailed,
        format!("Studio reported success but `{}` does not match", wrong[0]),
    )
    .with_paths(wrong)
    .with_action("Press Retry to compare the live tree again."))
}
