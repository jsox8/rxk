use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rxk::manifest::digest;
use rxk::plan::{Conflict, Observed};
use rxk::protocol::{
    Ctx, Inbound, Op, OpKind, Outbound, PROTOCOL, Pairing, Problem, Request, Role, SessionInfo,
    Status, Window, proof,
};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub id: u64,
    pub path: Vec<String>,
    pub class: String,
    pub source: Option<String>,
}

#[derive(Default)]
pub struct Faults {
    pub crash_after_ops: Option<usize>,
    pub ignore_apply: bool,
    pub stale_replies: bool,
    pub hold_apply: Option<oneshot::Receiver<()>>,
    pub edit_during_apply: Option<(String, String)>,
}

#[derive(Default)]
struct World {
    next_id: u64,
    instances: Vec<Instance>,
    faults: Faults,
    staged: Vec<Op>,
    applied: Vec<(Ctx, usize)>,
    snapshots: usize,
    status: Option<Status>,
    window: Option<Window>,
}

type Pending = (String, oneshot::Sender<Result<Value, Problem>>);

pub struct FakeStudio {
    pub session: SessionInfo,
    pub pairing: Option<Pairing>,
    world: Arc<Mutex<World>>,
    link: Option<(mpsc::UnboundedSender<Outgoing>, JoinHandle<()>)>,
}

enum Outgoing {
    Message(Inbound),
    Request(Request, oneshot::Sender<Result<Value, Problem>>),
}

pub const ROOT: [&str; 2] = ["ReplicatedStorage", "RxkDemo"];

fn under_root(name: &str) -> Vec<String> {
    ROOT.iter()
        .map(ToString::to_string)
        .chain(name.split('/').map(String::from))
        .collect()
}

impl FakeStudio {
    pub fn new(session: &str) -> Self {
        FakeStudio {
            session: SessionInfo {
                id: session.into(),
                place_id: "0".into(),
                name: "Test Place".into(),
                edit: true,
            },
            pairing: None,
            world: Arc::default(),
            link: None,
        }
    }

    pub async fn connect(&mut self, port: u16, code: &str) -> Result<(), Problem> {
        self.disconnect();
        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let url = format!("ws://127.0.0.1:{port}/");
        let (mut socket, _) = client_async(url, stream).await.unwrap();
        let nonce = "n".repeat(32);
        let hello = Inbound::Hello {
            protocol: PROTOCOL,
            role: Role::Studio,
            nonce: nonce.clone(),
            pairing: self.pairing.as_ref().map(|pairing| pairing.id.clone()),
        };
        socket.send(encode(&hello)).await.unwrap();
        let (server_nonce, probes) = match decode(socket.next().await.unwrap().unwrap()) {
            Outbound::Challenge { nonce, probes, .. } => (nonce, probes),
            Outbound::Rejected { problem } => return Err(problem),
            other => panic!("unexpected {other:?}"),
        };
        let secret = self
            .pairing
            .as_ref()
            .map_or(code.to_string(), |pairing| pairing.token.clone());
        let auth = Inbound::Auth {
            proof: proof("studio", &secret, &nonce, &server_nonce),
            session: Some(self.session.clone()),
            digests: probes.iter().map(|text| digest(text.as_bytes())).collect(),
        };
        socket.send(encode(&auth)).await.unwrap();
        match decode(socket.next().await.unwrap().unwrap()) {
            Outbound::Welcome {
                proof: offered,
                pairing,
                ..
            } => {
                assert_eq!(offered, proof("daemon", &secret, &nonce, &server_nonce));
                if pairing.is_some() {
                    self.pairing = pairing;
                }
            }
            Outbound::Rejected { problem } => return Err(problem),
            other => panic!("unexpected {other:?}"),
        }
        let (tx, mut outgoing) = mpsc::unbounded_channel();
        let world = self.world.clone();
        let task = tokio::spawn(async move {
            let mut waiting: Vec<Pending> = Vec::new();
            let mut next_request = 0;
            loop {
                tokio::select! {
                    message = outgoing.recv() => match message {
                        Some(Outgoing::Message(message)) => {
                            if socket.send(encode(&message)).await.is_err() { return }
                        }
                        Some(Outgoing::Request(request, reply)) => {
                            next_request += 1;
                            let id = next_request.to_string();
                            waiting.push((id.clone(), reply));
                            let message = Inbound::Request { id, request };
                            if socket.send(encode(&message)).await.is_err() { return }
                        }
                        None => return,
                    },
                    message = socket.next() => {
                        let Some(Ok(message @ Message::Text(_))) = message else { return };
                        let replies = match decode(message) {
                            Outbound::Response { id, result, error } => {
                                let index = waiting.iter().position(|(known, _)| *known == id);
                                if let Some(index) = index {
                                    let answer = match error {
                                        Some(problem) => Err(problem),
                                        None => Ok(result.unwrap_or_default()),
                                    };
                                    let _ = waiting.remove(index).1.send(answer);
                                }
                                Some(vec![])
                            }
                            other => react(&world, other).await,
                        };
                        let Some(replies) = replies else { return };
                        for reply in replies {
                            if socket.send(encode(&reply)).await.is_err() { return }
                        }
                    }
                }
            }
        });
        self.link = Some((tx, task));
        Ok(())
    }

    pub fn disconnect(&mut self) {
        if let Some((_, task)) = self.link.take() {
            task.abort();
        }
    }

    pub fn is_connected(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
    }

    pub fn send(&self, message: Inbound) {
        let (tx, _) = self.link.as_ref().expect("connected");
        tx.send(Outgoing::Message(message)).unwrap();
    }

    pub fn begin(&self, request: Request) -> oneshot::Receiver<Result<Value, Problem>> {
        let (reply, answer) = oneshot::channel();
        let (tx, _) = self.link.as_ref().expect("connected");
        let _ = tx.send(Outgoing::Request(request, reply));
        answer
    }

    pub async fn request(&self, request: Request) -> Result<Value, Problem> {
        tokio::time::timeout(Duration::from_secs(20), self.begin(request))
            .await
            .expect("rxk answers")
            .expect("connection stays open")
    }

    pub async fn switch(&self, id: &str) -> Result<Value, Problem> {
        self.request(Request::Switch {
            checkout: Some(id.into()),
            token: None,
            take_over: false,
        })
        .await
    }

    fn world<T>(&self, use_world: impl FnOnce(&mut World) -> T) -> T {
        use_world(&mut self.world.lock().unwrap())
    }

    pub fn fault(&self, change: impl FnOnce(&mut Faults)) {
        self.world(|world| change(&mut world.faults));
    }

    pub fn put(&self, name: &str, class: &str, source: Option<&str>) -> u64 {
        self.world(|world| world.put(under_root(name), class, source.map(String::from)))
    }

    pub fn edit(&self, name: &str, source: &str) {
        let path = under_root(name);
        self.world(|world| {
            let instance = world.instances.iter_mut().find(|i| i.path == path);
            instance.expect("instance exists").source = Some(source.into());
        });
    }

    pub fn remove(&self, name: &str) {
        let path = under_root(name);
        self.world(|world| world.instances.retain(|i| i.path != path));
    }

    pub fn find(&self, name: &str) -> Option<Instance> {
        let path = under_root(name);
        self.world(|world| world.instances.iter().find(|i| i.path == path).cloned())
    }

    pub fn source(&self, name: &str) -> Option<String> {
        self.find(name).and_then(|instance| instance.source)
    }

    pub fn instances(&self) -> Vec<Instance> {
        self.world(|world| world.instances.clone())
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .instances()
            .iter()
            .map(|i| i.path[2..].join("/"))
            .collect();
        names.sort();
        names
    }

    pub fn applied(&self) -> Vec<(Ctx, usize)> {
        self.world(|world| world.applied.clone())
    }

    pub fn snapshots(&self) -> usize {
        self.world(|world| world.snapshots)
    }

    pub fn status(&self) -> Option<Status> {
        self.world(|world| world.status.clone())
    }

    pub fn window(&self) -> Option<Window> {
        self.world(|world| world.window)
    }
}

impl Drop for FakeStudio {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn encode(message: &Inbound) -> Message {
    Message::text(serde_json::to_string(message).unwrap())
}

fn decode(message: Message) -> Outbound {
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

impl World {
    fn put(&mut self, path: Vec<String>, class: &str, source: Option<String>) -> u64 {
        self.next_id += 1;
        self.instances.push(Instance {
            id: self.next_id,
            path,
            class: class.into(),
            source,
        });
        self.next_id
    }

    fn observe(&self) -> Vec<Observed> {
        self.instances
            .iter()
            .map(|instance| Observed {
                path: instance.path.clone(),
                class: instance.class.clone(),
                digest: instance.source.as_ref().map(|s| digest(s.as_bytes())),
                decorated: false,
            })
            .collect()
    }

    fn preflight(&self, ops: &[Op]) -> Vec<Conflict> {
        let conflict = |op: &Op, reason: &str| Conflict {
            path: op.path.clone(),
            reason: reason.into(),
        };
        ops.iter()
            .filter_map(|op| {
                let found: Vec<_> = self
                    .instances
                    .iter()
                    .filter(|i| i.path == op.path)
                    .collect();
                match (op.kind, &found[..]) {
                    (OpKind::Create, []) => None,
                    (OpKind::Create, _) => Some(conflict(op, "already exists")),
                    (_, [only]) => {
                        let current = only.source.as_ref().map(|s| digest(s.as_bytes()));
                        (current != op.before).then(|| conflict(op, "edited in Studio"))
                    }
                    _ => Some(conflict(op, "missing or duplicated")),
                }
            })
            .collect()
    }

    fn perform(&mut self, op: &Op) {
        match op.kind {
            OpKind::Create => {
                self.put(op.path.clone(), &op.class, op.source.clone());
            }
            OpKind::Update => {
                let instance = self.instances.iter_mut().find(|i| i.path == op.path);
                instance
                    .expect("preflight passed")
                    .source
                    .clone_from(&op.source);
            }
            OpKind::Remove => self.instances.retain(|i| i.path != op.path),
        }
    }
}

async fn react(world: &Mutex<World>, message: Outbound) -> Option<Vec<Inbound>> {
    match message {
        Outbound::Snapshot { ctx, .. } => {
            let mut world = world.lock().unwrap();
            world.snapshots += 1;
            Some(vec![Inbound::Nodes {
                ctx,
                nodes: world.observe(),
                conflicts: vec![],
                last: true,
            }])
        }
        Outbound::Stage { ctx, ops } => {
            world.lock().unwrap().staged.extend(ops);
            Some(vec![Inbound::Staged { ctx }])
        }
        Outbound::Apply {
            ctx, ops, total, ..
        } => {
            let mut all = std::mem::take(&mut world.lock().unwrap().staged);
            all.extend(ops);
            assert_eq!(all.len(), total);
            let hold = world.lock().unwrap().faults.hold_apply.take();
            if let Some(hold) = hold {
                let _ = hold.await;
            }
            apply(&mut world.lock().unwrap(), ctx, &all)
        }
        Outbound::State { status, window, .. } => {
            let mut world = world.lock().unwrap();
            world.status = Some(*status);
            world.window = Some(window);
            Some(vec![])
        }
        Outbound::Ping => Some(vec![Inbound::Pong]),
        Outbound::Rejected { .. } => None,
        other => panic!("unexpected {other:?}"),
    }
}

fn apply(world: &mut World, ctx: Ctx, ops: &[Op]) -> Option<Vec<Inbound>> {
    if world.faults.ignore_apply {
        return Some(vec![]);
    }
    let conflicts = world.preflight(ops);
    if !conflicts.is_empty() {
        return Some(vec![Inbound::Failed {
            ctx,
            reason: "preflight failed".into(),
            conflicts,
            restored: true,
        }]);
    }
    let crash = world.faults.crash_after_ops.take();
    for (index, op) in ops.iter().enumerate() {
        if crash == Some(index) {
            return None;
        }
        world.perform(op);
    }
    if let Some((name, source)) = world.faults.edit_during_apply.take() {
        let path = under_root(&name);
        let instance = world.instances.iter_mut().find(|i| i.path == path);
        instance.expect("instance exists").source = Some(source);
    }
    world.applied.push((ctx.clone(), ops.len()));
    if crash.is_some() {
        return None;
    }
    let reply = |ctx: Ctx, nodes| Inbound::Nodes {
        ctx,
        nodes,
        conflicts: vec![],
        last: true,
    };
    let mut replies = Vec::new();
    if world.faults.stale_replies {
        for stale in [
            Ctx {
                generation: ctx.generation - 1,
                ..ctx.clone()
            },
            Ctx {
                op: "0".into(),
                ..ctx.clone()
            },
            Ctx {
                epoch: "old".into(),
                ..ctx.clone()
            },
            Ctx {
                session: "other".into(),
                ..ctx.clone()
            },
        ] {
            replies.push(reply(stale, vec![]));
        }
    }
    replies.push(reply(ctx, world.observe()));
    Some(replies)
}
