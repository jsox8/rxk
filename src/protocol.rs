use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::{InstancePath, digest, display_path};
use crate::plan::{Change, Conflict, Kind, Observed};

pub const PROTOCOL: u32 = 1;
pub const DEFAULT_PORT: u16 = 47880;
pub const CONTROL_PAIRING: &str = "control";
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    AlreadyRunning,
    Ambiguous,
    Auth,
    BuildFailed,
    BuildUntrusted,
    Busy,
    CheckoutMissing,
    Config,
    Conflict,
    Disconnected,
    Git,
    Interrupted,
    NoPrevious,
    NotRunning,
    OutputMissing,
    Paused,
    Playtest,
    PreviewOutdated,
    Protocol,
    SourceChanged,
    Storage,
    StudioFailed,
    Timeout,
    Unbound,
    Unsupported,
    Untrusted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub code: Code,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Box<Preview>>,
}

impl Problem {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Problem {
            code,
            message: message.into(),
            paths: Vec::new(),
            action: None,
            preview: None,
        }
    }

    pub fn with_paths(mut self, paths: impl IntoIterator<Item = String>) -> Self {
        self.paths = paths.into_iter().collect();
        self
    }

    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    pub fn from_conflicts(conflicts: &[Conflict]) -> Self {
        let first = conflicts.first().map_or(String::new(), |conflict| {
            format!("{}: {}", display_path(&conflict.path), conflict.reason)
        });
        let more = match conflicts.len() {
            0 | 1 => String::new(),
            count => format!(" (and {} more)", count - 1),
        };
        Problem::new(Code::Conflict, format!("{first}{more}"))
            .with_paths(conflicts.iter().map(|c| display_path(&c.path)))
            .with_action("Reverse or delete the listed Studio change, then press Retry.")
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for Problem {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ctx {
    pub session: String,
    pub place: String,
    pub epoch: String,
    pub generation: u64,
    pub op: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    #[serde(rename = "p")]
    pub path: InstancePath,
    pub kind: OpKind,
    #[serde(rename = "c")]
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Create,
    Update,
    Remove,
}

impl From<Kind> for OpKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Create => OpKind::Create,
            Kind::Update => OpKind::Update,
            Kind::Remove => OpKind::Remove,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub place_id: String,
    pub name: String,
    pub edit: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pairing {
    pub id: String,
    pub token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Outbound {
    Challenge {
        protocol: u32,
        nonce: String,
        probes: Vec<String>,
    },
    Rejected {
        problem: Problem,
    },
    Welcome {
        proof: String,
        epoch: String,
        generation: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing: Option<Pairing>,
    },
    Snapshot {
        ctx: Ctx,
        roots: Vec<InstancePath>,
    },
    Stage {
        ctx: Ctx,
        ops: Vec<Op>,
    },
    Apply {
        ctx: Ctx,
        ops: Vec<Op>,
        total: usize,
        label: String,
        roots: Vec<InstancePath>,
        full: bool,
    },
    State {
        window: Window,
        status: Box<Status>,
        worktrees: Vec<CheckoutInfo>,
    },
    Response {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Problem>,
    },
    Ping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Studio,
    Cli,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Inbound {
    Hello {
        protocol: u32,
        role: Role,
        nonce: String,
        #[serde(default)]
        pairing: Option<String>,
    },
    Auth {
        proof: String,
        #[serde(default)]
        session: Option<SessionInfo>,
        #[serde(default)]
        digests: Vec<String>,
    },
    Nodes {
        ctx: Ctx,
        nodes: Vec<Observed>,
        #[serde(default)]
        conflicts: Vec<Conflict>,
        last: bool,
    },
    Staged {
        ctx: Ctx,
    },
    Failed {
        ctx: Ctx,
        reason: String,
        #[serde(default)]
        conflicts: Vec<Conflict>,
        restored: bool,
    },
    Mode {
        edit: bool,
        place: String,
    },
    Changed,
    Request {
        id: String,
        request: Request,
    },
    Pong,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    Status,
    WorktreeList,
    Preview {
        checkout: Option<String>,
    },
    Switch {
        checkout: Option<String>,
        #[serde(default)]
        token: Option<String>,
        #[serde(default)]
        take_over: bool,
    },
    Sync {
        #[serde(default)]
        wait: bool,
    },
    Retry,
    Pause,
    Resume,
    Claim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Window {
    Active,
    Available,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    #[default]
    Unknown,
    Untrusted,
    Building,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildReport {
    pub state: BuildState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutRef {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutInfo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub dirty: Option<bool>,
    pub build: BuildReport,
    pub active: bool,
    pub previous: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Disconnected,
    Unbound,
    Paused,
    Playtest,
    Idle,
    Recovering,
    Syncing,
    Switching,
    Blocked,
    Verified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Preparing,
    Building,
    Checking,
    Applying,
    Verifying,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub target: String,
    pub epoch: String,
    pub state: SyncState,
    pub step: Option<Step>,
    pub place: Option<String>,
    pub place_id: Option<String>,
    pub session: Option<String>,
    pub active: Option<CheckoutRef>,
    pub previous: Option<CheckoutRef>,
    pub switching_to: Option<CheckoutRef>,
    pub generation: u64,
    pub revision: u64,
    pub paused: bool,
    pub build: BuildReport,
    pub writes: usize,
    pub problem: Option<Problem>,
    pub last_failure: Option<Problem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewChange {
    pub kind: OpKind,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub token: String,
    pub from: Option<CheckoutRef>,
    pub to: CheckoutRef,
    pub revision: u64,
    pub create: usize,
    pub update: usize,
    pub remove: usize,
    pub unchanged: usize,
    pub changes: Vec<PreviewChange>,
    pub hidden_changes: usize,
    #[serde(default)]
    pub matching: usize,
    #[serde(default)]
    pub matching_paths: Vec<String>,
    pub conflicts: Vec<String>,
    pub build: BuildReport,
}

impl PreviewChange {
    pub fn new(change: &Change) -> Self {
        PreviewChange {
            kind: change.kind().into(),
            path: display_path(&change.path),
        }
    }
}

pub fn proof(role: &str, secret: &str, client_nonce: &str, server_nonce: &str) -> String {
    digest(format!("rxk/{PROTOCOL}\n{role}\n{secret}\n{client_nonce}\n{server_nonce}").as_bytes())
}

pub fn same_secret(left: &str, right: &str) -> bool {
    blake3::hash(left.as_bytes()) == blake3::hash(right.as_bytes())
}

pub fn hash_probes() -> Vec<String> {
    vec![
        String::new(),
        "return 100\n".into(),
        "local s = \"h\u{e9}llo \u{2713} \u{1f680} \u{65e5}\u{672c}\"\n".into(),
        "-- multi-chunk input\n".repeat(200),
    ]
}
