use std::process::Command;

use rxk::protocol::{Code, Inbound, Outbound, Role};
use tokio::net::TcpStream;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::support::Rig;
use crate::support::studio::FakeStudio;

#[tokio::test]
async fn pairing_needs_the_code_and_the_code_rotates() {
    let rig = Rig::new().await;
    let code = rig.daemon().pairing_code();
    let mut stranger = FakeStudio::new("stranger");
    for _ in 0..5 {
        let refused = stranger.connect(rig.port(), "WRONGCDE").await.unwrap_err();
        assert_eq!(refused.code, Code::Auth);
    }
    assert_ne!(rig.daemon().pairing_code(), code);
    assert!(stranger.connect(rig.port(), &code).await.is_err());

    let fresh = rig.daemon().pairing_code();
    stranger.connect(rig.port(), &fresh).await.unwrap();
    assert_ne!(rig.daemon().pairing_code(), fresh);
}

#[tokio::test]
async fn a_forgotten_or_forged_pairing_is_refused() {
    let mut rig = Rig::new().await;
    let mut pairing = rig.studio.pairing.clone().unwrap();
    pairing.token = "0".repeat(64);
    rig.studio.pairing = Some(pairing);
    let port = rig.port();
    let refused = rig.studio.connect(port, "").await.unwrap_err();
    assert_eq!(refused.code, Code::Auth);
}

#[tokio::test]
async fn browsers_and_other_origins_never_reach_the_protocol() {
    let rig = Rig::new().await;
    let port = rig.port();
    for origin in ["https://evil.example", "http://localhost:3000", "null"] {
        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut request = format!("ws://127.0.0.1:{port}/")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        assert!(client_async(request, stream).await.is_err(), "{origin}");
    }
}

#[tokio::test]
async fn incompatible_protocol_versions_are_refused() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let rig = Rig::new().await;
    let port = rig.port();
    let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let url = format!("ws://127.0.0.1:{port}/");
    let (mut socket, _) = client_async(url, stream).await.unwrap();
    let hello = Inbound::Hello {
        protocol: 999,
        role: Role::Studio,
        nonce: "n".repeat(32),
        pairing: None,
    };
    let text = serde_json::to_string(&hello).unwrap();
    socket.send(Message::text(text)).await.unwrap();
    let reply = socket.next().await.unwrap().unwrap();
    let reply: Outbound = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    assert!(matches!(reply, Outbound::Rejected { problem } if problem.code == Code::Protocol));
}

#[tokio::test]
async fn an_unapproved_or_changed_config_does_not_start() {
    let mut rig = Rig::new().await;
    rig.stop().await;
    let config = rig.fixture.main.join("rxk.json");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("RxkDemo", "Elsewhere")).unwrap();
    let options = rxk::daemon::Options {
        port: 0,
        timing: rig.timing,
        announce: |_| {},
    };
    let started = rxk::daemon::Daemon::start(&rig.fixture.main, rig.home.clone(), options).await;
    assert_eq!(started.err().unwrap().code, Code::Untrusted);
}

#[tokio::test]
async fn the_binary_drives_the_same_daemon() {
    let rig = Rig::new().await;
    let combat = rig.combat_id().await;
    let port = rig.port().to_string();
    let home = rig.home.clone();
    let rxk = |arguments: Vec<String>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rxk"));
        command
            .args(arguments)
            .env("RXK_PORT", &port)
            .env("RXK_HOME", home.path())
            .current_dir(&rig.fixture.main);
        async move {
            tokio::task::spawn_blocking(move || command.output().unwrap())
                .await
                .unwrap()
        }
    };
    let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();

    let listed = rxk(words("worktree list")).await;
    assert!(String::from_utf8_lossy(&listed.stdout).contains(&combat));
    let dry = rxk(words(&format!("switch {combat} --dry-run"))).await;
    assert!(String::from_utf8_lossy(&dry.stdout).contains("3 create"));
    assert!(rig.studio.instances().is_empty());
    let switched = rxk(words(&format!("switch {combat}"))).await;
    assert!(switched.status.success());
    let status = rxk(words("status --json")).await;
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["state"], "verified");
    assert_eq!(status["active"]["id"], combat.as_str());
    assert!(rxk(words("sync --wait")).await.status.success());

    let failed = rxk(words("switch wt-unknown --json")).await;
    assert_eq!(failed.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(error["error"]["code"], "checkout_missing");
    assert_eq!(rxk(words("switch")).await.status.code(), Some(2));
    let second = rxk(words("dev")).await;
    assert!(String::from_utf8_lossy(&second.stdout).contains("already running"));
}

#[tokio::test]
async fn a_missing_daemon_is_reported_clearly() {
    let mut rig = Rig::new().await;
    let port = rig.port();
    rig.stop().await;
    let error = rxk::cli::Client::connect(port, &rig.home)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, Code::NotRunning);
}
