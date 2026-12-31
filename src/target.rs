use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::compile;
use crate::config::{Build, Config};
use crate::git::{Checkout, Repository};
use crate::home::{Binding, Home, TargetState, Transition};
use crate::manifest::{Digest, Manifest, digest, display_path};
use crate::plan::{
    Change, Conflict, Interrupted, Kind, Observed, Plan, Snapshot, apply_changes, classify, plan,
};
use crate::protocol::{
    BuildReport, BuildState, CheckoutInfo, CheckoutRef, Code, Ctx, Inbound, Op, Outbound, Preview,
    PreviewChange, Problem, Request, SessionInfo, Status, Step, SyncState, Window,
};
use crate::scan::{Frozen, Tree, check_root, missing_root};
use crate::watch::Watch;

const STAGE_BYTES: usize = 512 * 1024;
const MAX_QUEUED_JOBS: usize = 32;
const MAX_PREVIEW_CHANGES: usize = 500;
const MAX_PREPARE_ATTEMPTS: usize = 3;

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

struct ProvenBuild {
    inputs: Digest,
    output: Digest,
}

#[derive(Default)]
struct BuildRecord {
    report: BuildReport,
    proven: Option<ProvenBuild>,
}

struct Goal {
    to: Option<String>,
    switch: bool,
    label: String,
}

pub struct Target {
    config: Config,
    repository: Repository,
    home: Home,
    state: TargetState,
    state_file: PathBuf,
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
    builds: BTreeMap<String, BuildRecord>,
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
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        repository: Repository,
        home: Home,
        state: TargetState,
        state_file: PathBuf,
        epoch: String,
        timing: Timing,
        inbox: mpsc::Receiver<Msg>,
    ) -> Self {
        Target {
            config,
            repository,
            home,
            state,
            state_file,
            epoch,
            timing,
            inbox,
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
        loop {
            while let Some(job) = self.jobs.pop_front() {
                self.perform(job).await;
                self.step = None;
                self.publish();
            }
            let poll = self
                .awaits_output()
                .then(|| Instant::now() + self.timing.root_poll);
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
                () = until(poll) => {
                    if self.output_returned() {
                        self.enqueue_reconcile();
                    }
                }
            }
        }
    }

    fn awaits_output(&self) -> bool {
        self.config.build.is_none()
            && self.ready().is_ok()
            && matches!(&self.problem, Some(problem) if problem.code == Code::OutputMissing)
    }

    fn output_returned(&self) -> bool {
        let active = self.state.active.as_ref();
        let Some((checkout, _)) = self.checkouts.iter().find(|(c, _)| Some(&c.id) == active) else {
            return false;
        };
        let scanned = Tree::scan(&checkout.path, &self.config.roots, None)
            .and_then(|mut tree| self.freeze(&mut tree));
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
        if let Some(expected) = &self.config.place_id
            && *expected != info.place_id
        {
            return Err(Problem::new(
                Code::Unbound,
                format!(
                    "this target is approved for place {expected}, but this window has place {}",
                    info.place_id
                ),
            ));
        }
        if self.bound == Some(conn) {
            return Ok(());
        }
        self.unbind();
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
            Inbound::Request { id, request } => self.request(Caller { conn, id }, request),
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
        self.builds
            .get(id)
            .map(|record| record.report.clone())
            .unwrap_or_default()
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
        Status {
            target: self.config.target.clone(),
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
            paused: self.state.paused,
            build: active.map(|id| self.build_report(id)).unwrap_or_default(),
            writes: self.writes,
            problem: self.problem.clone(),
            last_failure: self.last_failure.clone(),
        }
    }

    fn worktrees(&self) -> Vec<CheckoutInfo> {
        self.checkouts
            .iter()
            .map(|(checkout, dirty)| CheckoutInfo {
                id: checkout.id.clone(),
                label: checkout.label(),
                path: checkout.path.display().to_string(),
                dirty: *dirty,
                build: self.build_report(&checkout.id),
                active: self.state.active.as_ref() == Some(&checkout.id),
                previous: self.state.previous.as_ref() == Some(&checkout.id),
            })
            .collect()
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
        }
    }

    fn settle(&mut self, result: Result<(), Problem>) {
        match result {
            Ok(()) => self.problem = None,
            Err(problem) => {
                self.verified = None;
                if problem.code == Code::OutputMissing {
                    self.workspace = None;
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
        let watched: Vec<String> = match &self.config.build {
            Some(build) => build.inputs.clone(),
            None => {
                for root in &self.config.roots {
                    check_root(&checkout.path, root)?;
                }
                self.config.roots.iter().map(|r| r.path.clone()).collect()
            }
        };
        let watch = Watch::start(&checkout.path, &watched, self.wake.clone())?;
        Ok(Workspace {
            checkout,
            watch,
            tree: None,
        })
    }

    async fn scan(&mut self, workspace: &mut Workspace) -> Result<Frozen, Problem> {
        let base = workspace.checkout.path.clone();
        let roots = self.config.roots.clone();
        let previous = workspace.tree.take();
        let (previous, scanned) = self
            .pump(blocking(move || {
                let scanned = Tree::scan(&base, &roots, previous.as_ref());
                (previous, scanned)
            }))
            .await;
        match scanned {
            Ok(tree) => self.freeze(workspace.tree.insert(tree)),
            Err(problem) => {
                workspace.tree = previous;
                Err(problem)
            }
        }
    }

    fn freeze(&self, tree: &mut Tree) -> Result<Frozen, Problem> {
        let frozen = tree.freeze()?;
        for root in &self.config.roots {
            let populated = frozen
                .manifest
                .0
                .iter()
                .any(|(path, node)| node.digest.is_some() && path.starts_with(&root.instance));
            if !populated {
                return Err(Problem {
                    message: format!("managed directory `{}` contains no scripts", root.path),
                    ..missing_root(&root.path)
                });
            }
        }
        Ok(frozen)
    }

    async fn prepare(&mut self, workspace: &mut Workspace) -> Result<Frozen, Problem> {
        workspace.checkout.verify()?;
        workspace.watch.take();
        match self.config.build.clone() {
            None => self.scan(workspace).await,
            Some(build) => self.compile(workspace, &build).await,
        }
    }

    fn report_build(&mut self, id: &str, state: BuildState, message: Option<String>) {
        self.builds.entry(id.to_string()).or_default().report = BuildReport { state, message };
        self.publish();
    }

    async fn compile(
        &mut self,
        workspace: &mut Workspace,
        build: &Build,
    ) -> Result<Frozen, Problem> {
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
        for _ in 0..MAX_PREPARE_ATTEMPTS {
            let before = self.fingerprint(workspace, build).await?;
            if let Some(record) = self.builds.get(&id)
                && record.proven.as_ref().is_some_and(|p| p.inputs == before)
                && let Ok(frozen) = self.scan(workspace).await
                && self.output_is_proven(&id, &frozen)
            {
                return Ok(frozen);
            }
            self.advance(Step::Building);
            self.report_build(&id, BuildState::Building, None);
            self.builds.entry(id.clone()).or_default().proven = None;
            let (path, command) = (workspace.checkout.path.clone(), build.clone());
            let result = self
                .pump(async move { compile::run(&path, &command).await })
                .await;
            let after = self.fingerprint(workspace, build).await;
            if after.as_ref() != Ok(&before) {
                continue;
            }
            if let Err(problem) = result {
                self.report_build(&id, BuildState::Failed, Some(problem.message.clone()));
                return Err(problem);
            }
            let frozen = match self.scan(workspace).await {
                Ok(frozen) => frozen,
                Err(problem) => {
                    self.report_build(&id, BuildState::Failed, Some(problem.message.clone()));
                    return Err(problem);
                }
            };
            self.builds.entry(id.clone()).or_default().proven = Some(ProvenBuild {
                inputs: before,
                output: frozen.manifest.digest(),
            });
            self.report_build(&id, BuildState::Succeeded, None);
            return Ok(frozen);
        }
        let problem = Problem::new(
            Code::BuildFailed,
            "build inputs kept changing while the build ran",
        );
        self.report_build(&id, BuildState::Failed, Some(problem.message.clone()));
        Err(problem)
    }

    async fn fingerprint(
        &mut self,
        workspace: &Workspace,
        build: &Build,
    ) -> Result<Digest, Problem> {
        let (path, inputs) = (workspace.checkout.path.clone(), build.inputs.clone());
        self.pump(blocking(move || compile::fingerprint(&path, &inputs)))
            .await
    }

    fn output_is_proven(&self, id: &str, frozen: &Frozen) -> bool {
        let proven = self.builds.get(id).and_then(|r| r.proven.as_ref());
        proven.is_some_and(|proven| proven.output == frozen.manifest.digest())
    }

    fn next_ctx(&mut self) -> Result<Ctx, Problem> {
        self.connected()?;
        let binding = self.state.binding.clone().ok_or_else(disconnected)?;
        self.next_op += 1;
        Ok(Ctx {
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

    async fn snapshot(&mut self) -> Result<Snapshot, Problem> {
        let ctx = self.next_ctx()?;
        let message = Outbound::Snapshot {
            ctx: ctx.clone(),
            roots: self.state.roots.clone(),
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
        let snapshot = self.snapshot().await?;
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
            let snapshot = self.snapshot().await?;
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
            let snapshot = self.snapshot().await?;
            let plan = self.plan(&snapshot, &frozen.manifest);
            if plan.count(Kind::Remove) == 0 || self.config.build.is_some() {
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
        let pending = self.state.pending.as_ref();
        let changes = pending.map_or(&[][..], |pending| &pending.changes);
        plan(
            &self.state.owned,
            &self.state.removed,
            changes,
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
            if self.config.build.is_some() || dirty.rescan {
                return Ok(None);
            }
            if let Err(problem) = tree.refresh(&dirty.paths) {
                workspace.tree = None;
                workspace.checkout.verify()?;
                return Err(problem);
            }
            let frozen = self.freeze(tree)?;
            let plan = plan(
                &self.state.owned,
                &self.state.removed,
                &[],
                &Snapshot::assume(verified),
                &frozen.manifest,
            );
            if plan.count(Kind::Remove) == 0 {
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
            if self.state.owned != plan.owned_now || self.state.pending.is_some() {
                self.state.owned = plan.owned_now;
                self.state.pending = None;
                self.save()?;
            }
            self.verified = Some(frozen.manifest.clone());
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
        self.state.owned = plan.owned_now;
        self.state.pending = Some(transition.clone());
        self.save()?;
        let apply = Outbound::Apply {
            ctx: ctx.clone(),
            ops,
            total: transition.changes.len(),
            label: goal.label,
            roots: self.state.roots.clone(),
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
        self.verified = Some(frozen.manifest.clone());
        Ok(())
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
        next.save(&self.state_file)?;
        self.state = next;
        Ok(())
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
        let snapshot = self.snapshot().await?;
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
            let snapshot = self.snapshot().await?;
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
