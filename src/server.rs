use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::home::{Home, TargetState, random_hex};
use crate::manifest::digest;
use crate::protocol::{
    CONTROL_PAIRING, Code, Inbound, MAX_MESSAGE_BYTES, Outbound, PROTOCOL, Pairing, Problem,
    Request as Asked, Role, SessionInfo, TargetInfo, hash_probes, proof, same_secret,
};
use crate::target::{Msg, Peer};

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(5);
const WRITE_LIMIT: Duration = Duration::from_secs(20);
const PING_EVERY: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 16;
const OUTBOUND_QUEUE: usize = 64;
const PAIRING_ATTEMPTS: u32 = 5;
const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub struct Route {
    pub info: TargetInfo,
    pub state_file: PathBuf,
    pub inbox: mpsc::Sender<Msg>,
}

pub struct Gate {
    pub home: Home,
    pub epoch: String,
    pub port: u16,
    pub routes: Vec<Route>,
    pub announce: fn(&str),
    code: Mutex<(String, u32)>,
    next_conn: AtomicU64,
}

fn pairing_code() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the operating system provides randomness");
    bytes
        .iter()
        .map(|byte| char::from(PAIRING_ALPHABET[usize::from(byte % 32)]))
        .collect()
}

impl Gate {
    pub fn new(
        home: Home,
        epoch: String,
        port: u16,
        routes: Vec<Route>,
        announce: fn(&str),
    ) -> Self {
        Gate {
            home,
            epoch,
            port,
            routes,
            announce,
            code: Mutex::new((pairing_code(), 0)),
            next_conn: AtomicU64::new(1),
        }
    }

    fn targets(&self) -> Vec<TargetInfo> {
        self.routes.iter().map(|route| route.info.clone()).collect()
    }

    fn named(&self, target: Option<&str>) -> Result<usize, Problem> {
        let known = || {
            let names: Vec<&str> = self.routes.iter().map(|r| r.info.name.as_str()).collect();
            names.join(", ")
        };
        match target {
            None if self.routes.len() == 1 => Ok(0),
            None => Err(Problem::new(
                Code::Config,
                format!(
                    "this repository has several targets; name one of: {}",
                    known()
                ),
            )),
            Some(name) => self
                .routes
                .iter()
                .position(|route| route.info.name == name)
                .ok_or_else(|| {
                    Problem::new(
                        Code::Config,
                        format!("there is no target `{name}`; rxk is syncing: {}", known()),
                    )
                }),
        }
    }

    fn route(&self, session: &SessionInfo) -> Option<usize> {
        if self.routes.len() == 1 {
            return Some(0);
        }
        let places = |route: &Route| route.info.place_id.as_ref() == Some(&session.place_id);
        if let Some(index) = self.routes.iter().position(places) {
            return Some(index);
        }
        let open = |route: &&Route| route.info.place_id.is_none();
        let remembered = self.routes.iter().position(|route| {
            open(&route)
                && TargetState::saved_binding(&route.state_file).is_some_and(|binding| {
                    binding.session == session.id && binding.place_id == session.place_id
                })
        });
        remembered.or_else(|| {
            let only = self.routes.iter().filter(open).count() == 1;
            only.then(|| self.routes.iter().position(|route| open(&route)))?
        })
    }

    pub fn code(&self) -> String {
        let code = self.code.lock().unwrap_or_else(PoisonError::into_inner);
        code.0.clone()
    }

    fn rotate_code(&self) {
        *self.code.lock().unwrap_or_else(PoisonError::into_inner) = (pairing_code(), 0);
    }

    fn count_failed_pairing(&self) {
        let mut code = self.code.lock().unwrap_or_else(PoisonError::into_inner);
        code.1 += 1;
        if code.1 >= PAIRING_ATTEMPTS {
            *code = (pairing_code(), 0);
            (self.announce)(&format!(
                "Too many wrong codes. New pairing code: {}",
                code.0
            ));
        }
    }
}

pub async fn serve(listener: TcpListener, gate: Arc<Gate>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let gate = gate.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = connection(stream, &gate).await;
        });
    }
}

fn is_local_host(value: &str, port: u16) -> bool {
    [format!("127.0.0.1:{port}"), format!("localhost:{port}")].contains(&value.to_ascii_lowercase())
}

fn is_allowed(request: &Request, port: u16) -> bool {
    let header = |name: &str| request.headers().get(name).map(|value| value.to_str());
    let host_ok = matches!(header("host"), Some(Ok(host)) if is_local_host(host, port));
    let origin_ok = match header("origin") {
        None => true,
        Some(Ok(origin)) => origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("ws://"))
            .is_some_and(|host| is_local_host(host, port)),
        Some(Err(_)) => false,
    };
    host_ok && origin_ok
}

fn limits() -> WebSocketConfig {
    let mut limits = WebSocketConfig::default();
    limits.max_message_size = Some(MAX_MESSAGE_BYTES);
    limits.max_frame_size = Some(MAX_MESSAGE_BYTES);
    limits.read_buffer_size = 16 * 1024;
    limits.write_buffer_size = 16 * 1024;
    limits
}

async fn receive(
    source: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
) -> Option<Result<Inbound, Problem>> {
    loop {
        match source.next().await? {
            Ok(Message::Text(text)) => {
                return Some(serde_json::from_str(&text).map_err(|error| {
                    Problem::new(Code::Protocol, format!("unreadable message: {error}"))
                }));
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            _ => return None,
        }
    }
}

async fn send(
    sink: &mut (impl Sink<Message, Error = WsError> + Unpin),
    message: &Outbound,
) -> Option<()> {
    let text = serde_json::to_string(message).expect("messages serialise");
    timeout(WRITE_LIMIT, sink.send(Message::text(text)))
        .await
        .ok()?
        .ok()
}

struct Admitted {
    peer: Peer,
    welcome: Outbound,
    claims_window: bool,
}

async fn connection(stream: TcpStream, gate: &Gate) -> Option<()> {
    stream.set_nodelay(true).ok()?;
    let port = gate.port;
    #[allow(clippy::result_large_err)]
    let check = move |request: &Request, response: Response| {
        if is_allowed(request, port) {
            Ok(response)
        } else {
            let mut refusal = ErrorResponse::new(None);
            *refusal.status_mut() = StatusCode::FORBIDDEN;
            Err(refusal)
        }
    };
    let accept = tokio_tungstenite::accept_hdr_async_with_config(stream, check, Some(limits()));
    let (mut sink, mut source) = timeout(HANDSHAKE_LIMIT, accept).await.ok()?.ok()?.split();

    let admitted = match timeout(HANDSHAKE_LIMIT, admit(&mut sink, &mut source, gate)).await {
        Ok(Some(Ok(admitted))) => admitted,
        Ok(Some(Err(problem))) => {
            send(&mut sink, &Outbound::Rejected { problem }).await;
            let _ = sink.close().await;
            return None;
        }
        _ => return None,
    };
    send(&mut sink, &admitted.welcome).await?;

    let mut link = Link {
        gate,
        conn: gate.next_conn.fetch_add(1, Ordering::Relaxed),
        attached: None,
        studio: None,
    };
    let mut replies = VecDeque::new();
    if let Peer::Studio(session) = admitted.peer {
        replies.extend(link.place(session, admitted.claims_window).await?);
    }
    let mut ping = tokio::time::interval(PING_EVERY);
    'open: loop {
        while let Some(reply) = replies.pop_front() {
            if send(&mut sink, &reply).await.is_none() {
                break 'open;
            }
        }
        tokio::select! {
            message = link.next() => match message {
                Some(message) => if send(&mut sink, &message).await.is_none() { break },
                None => break,
            },
            message = receive(&mut source) => match message {
                Some(Ok(message)) => match link.accept(message).await {
                    Some(answers) => replies.extend(answers),
                    None => break,
                },
                Some(Err(problem)) => {
                    send(&mut sink, &Outbound::Rejected { problem }).await;
                    break;
                }
                None => break,
            },
            _ = ping.tick() => if send(&mut sink, &Outbound::Ping).await.is_none() { break },
        }
    }
    link.detach().await;
    let _ = timeout(WRITE_LIMIT, sink.close()).await;
    Some(())
}

struct Link<'a> {
    gate: &'a Gate,
    conn: u64,
    attached: Option<(usize, mpsc::Receiver<Outbound>)>,
    studio: Option<SessionInfo>,
}

impl Link<'_> {
    async fn next(&mut self) -> Option<Outbound> {
        match &mut self.attached {
            Some((_, outbound)) => outbound.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn attach(&mut self, index: usize, claims_window: bool) -> Option<()> {
        if self.attached.as_ref().is_some_and(|(at, _)| *at == index) {
            return Some(());
        }
        self.detach().await;
        let (tx, outbound) = mpsc::channel(OUTBOUND_QUEUE);
        let connected = Msg::Connected {
            conn: self.conn,
            peer: self.studio.clone().map_or(Peer::Cli, Peer::Studio),
            tx,
            claims_window,
        };
        self.gate.routes[index].inbox.send(connected).await.ok()?;
        self.attached = Some((index, outbound));
        Some(())
    }

    async fn detach(&mut self) {
        if let Some((index, _)) = self.attached.take() {
            let gone = Msg::Disconnected { conn: self.conn };
            let _ = self.gate.routes[index].inbox.send(gone).await;
        }
    }

    async fn forward(&mut self, message: Inbound) -> Option<()> {
        let Some((index, _)) = &self.attached else {
            return Some(());
        };
        let conn = self.conn;
        let inbox = &self.gate.routes[*index].inbox;
        inbox.send(Msg::Inbound { conn, message }).await.ok()
    }

    async fn place(
        &mut self,
        session: SessionInfo,
        claims_window: bool,
    ) -> Option<Option<Outbound>> {
        let route = self.gate.route(&session);
        self.studio = Some(session);
        if let Some(index) = route {
            self.attach(index, claims_window).await?;
            return Some(None);
        }
        self.detach().await;
        let targets = self.gate.targets();
        Some(Some(Outbound::Choose { targets }))
    }

    async fn accept(&mut self, message: Inbound) -> Option<Option<Outbound>> {
        match message {
            Inbound::Request {
                id,
                target,
                request,
            } => {
                let answer = |result: Result<_, Problem>| {
                    let (result, error) = match result {
                        Ok(value) => (Some(value), None),
                        Err(problem) => (None, Some(problem)),
                    };
                    Some(Some(Outbound::Response {
                        id: id.clone(),
                        result,
                        error,
                    }))
                };
                if matches!(request, Asked::Targets) {
                    return answer(Ok(serde_json::json!(self.gate.targets())));
                }
                let current = self.attached.as_ref().map(|(index, _)| *index);
                let index = match (&self.studio, current, &target) {
                    (Some(_), Some(index), None) => Ok(index),
                    (Some(_), None, None) => Err(Problem::new(
                        Code::Unbound,
                        "choose a target for this window first",
                    )),
                    (Some(_), _, Some(_)) if !matches!(request, Asked::Claim) => Err(Problem::new(
                        Code::Unbound,
                        "a Studio window has only its own target",
                    )),
                    _ => self.gate.named(target.as_deref()),
                };
                match index {
                    Ok(index) => self.attach(index, false).await?,
                    Err(problem) => return answer(Err(problem)),
                }
                let request = Inbound::Request {
                    id,
                    target,
                    request,
                };
                self.forward(request).await?;
            }
            Inbound::Mode { edit, place } => {
                if let Some(studio) = &mut self.studio {
                    let moved = studio.place_id != place;
                    studio.edit = edit;
                    studio.place_id.clone_from(&place);
                    if moved && self.gate.routes.len() > 1 {
                        self.detach().await;
                        let session = self.studio.take()?;
                        return self.place(session, false).await;
                    }
                }
                self.forward(Inbound::Mode { edit, place }).await?;
            }
            message => self.forward(message).await?,
        }
        Some(None)
    }
}

async fn admit(
    sink: &mut (impl Sink<Message, Error = WsError> + Unpin),
    source: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
    gate: &Gate,
) -> Option<Result<Admitted, Problem>> {
    let refuse = |code, message: &str| Some(Err(Problem::new(code, message)));
    let Inbound::Hello {
        protocol,
        role,
        nonce: client_nonce,
        pairing,
    } = receive(source).await?.ok()?
    else {
        return refuse(Code::Protocol, "expected hello");
    };
    if protocol != PROTOCOL {
        return refuse(
            Code::Protocol,
            &format!("rxk speaks protocol {PROTOCOL}, the client speaks {protocol}; update both"),
        );
    }
    if client_nonce.len() < 32 {
        return refuse(Code::Protocol, "the nonce is too short");
    }
    let trust = match gate.home.trust() {
        Ok(trust) => trust,
        Err(problem) => return Some(Err(problem)),
    };
    let secret = match (role, pairing.as_deref()) {
        (Role::Cli, Some(CONTROL_PAIRING)) => trust.control_token.clone(),
        (Role::Studio, Some(id)) => match trust.pairings.get(id) {
            Some(token) => token.clone(),
            None => return refuse(Code::Auth, "this plugin is not paired; enter a new code"),
        },
        (Role::Studio, None) => gate.code(),
        _ => return refuse(Code::Auth, "unknown client"),
    };

    let nonce = random_hex(32);
    let probes = hash_probes();
    let expected: Vec<String> = probes.iter().map(|text| digest(text.as_bytes())).collect();
    let challenge = Outbound::Challenge {
        protocol: PROTOCOL,
        nonce: nonce.clone(),
        probes,
    };
    send(sink, &challenge).await?;
    let Inbound::Auth {
        proof: offered,
        session,
        digests,
    } = receive(source).await?.ok()?
    else {
        return refuse(Code::Protocol, "expected auth");
    };
    let role_name = match role {
        Role::Studio => "studio",
        Role::Cli => "cli",
    };
    let new_pairing = role == Role::Studio && pairing.is_none();
    if !same_secret(&offered, &proof(role_name, &secret, &client_nonce, &nonce)) {
        if new_pairing {
            gate.count_failed_pairing();
        }
        return refuse(Code::Auth, "the pairing code or token is wrong");
    }

    let peer = match (role, session) {
        (Role::Cli, _) => Peer::Cli,
        (Role::Studio, Some(session)) if digests == expected => Peer::Studio(session),
        (Role::Studio, Some(_)) => {
            return refuse(
                Code::Protocol,
                "Studio and rxk compute different BLAKE3 digests",
            );
        }
        (Role::Studio, None) => return refuse(Code::Protocol, "the session is missing"),
    };
    let pairing = if new_pairing {
        let pairing = Pairing {
            id: random_hex(8),
            token: random_hex(32),
        };
        let mut trust = trust;
        trust
            .pairings
            .insert(pairing.id.clone(), pairing.token.clone());
        if let Err(problem) = gate.home.save_trust(&trust) {
            return Some(Err(problem));
        }
        gate.rotate_code();
        (gate.announce)("Studio plugin paired.");
        Some(pairing)
    } else {
        None
    };
    Some(Ok(Admitted {
        peer,
        claims_window: pairing.is_some(),
        welcome: Outbound::Welcome {
            proof: proof("daemon", &secret, &client_nonce, &nonce),
            epoch: gate.epoch.clone(),
            pairing,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(host: &str, origin: Option<&str>) -> Request {
        let mut builder = Request::builder().uri("/").header("host", host);
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn only_loopback_hosts_and_origins_are_admitted() {
        assert!(is_allowed(&request("127.0.0.1:1", None), 1));
        assert!(is_allowed(
            &request("localhost:1", Some("http://localhost:1")),
            1
        ));
        assert!(!is_allowed(
            &request("localhost:1", Some("https://evil.example")),
            1
        ));
        assert!(!is_allowed(
            &request("localhost:1", Some("http://localhost:3000")),
            1
        ));
        assert!(!is_allowed(&request("localhost:1", Some("null")), 1));
        assert!(!is_allowed(&request("evil.example:1", None), 1));
    }
}
