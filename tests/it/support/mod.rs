#![allow(dead_code)]

pub mod agent;
pub mod fixture;
pub mod studio;

use std::path::Path;
use std::time::Duration;

use rxk::Problem;
use rxk::cli::Client;
use rxk::config::Config;
use rxk::daemon::{Daemon, Options};
use rxk::git::Repository;
use rxk::home::Home;
use rxk::protocol::{CheckoutInfo, Request, Status, SyncState};
use rxk::target::Timing;
use serde_json::Value;
use tempfile::TempDir;

use fixture::Fixture;
use studio::FakeStudio;

pub struct Rig {
    pub fixture: Fixture,
    pub home: Home,
    pub studio: FakeStudio,
    pub daemon: Option<Daemon>,
    pub timing: Timing,
    _directory: TempDir,
}

pub fn timing() -> Timing {
    Timing {
        snapshot: Duration::from_secs(2),
        apply: Duration::from_secs(2),
        ..Timing::default()
    }
}

pub async fn trust(home: &Home, checkout: &Path, builds: bool) {
    let repository = Repository::discover(checkout).await.unwrap();
    let config = Config::load(checkout).unwrap();
    let ids = if builds {
        let checkouts = repository.checkouts().await.unwrap();
        checkouts.into_iter().map(|c| c.id).collect()
    } else {
        vec![]
    };
    let mut trust = home.trust().unwrap();
    trust.approve(&repository.key(), &config, ids);
    home.save_trust(&trust).unwrap();
}

impl Rig {
    pub async fn new() -> Rig {
        let directory = tempfile::tempdir().unwrap();
        let fixture = fixture::create(&directory.path().join("repo"));
        Rig::with(directory, fixture).await
    }

    pub async fn with(directory: TempDir, fixture: Fixture) -> Rig {
        let home = Home::at(directory.path().join("home"));
        trust(&home, &fixture.main, false).await;
        let mut rig = Rig {
            fixture,
            home,
            studio: FakeStudio::new("studio-1"),
            daemon: None,
            timing: timing(),
            _directory: directory,
        };
        rig.start().await;
        let code = rig.daemon().pairing_code();
        rig.studio.connect(rig.port(), &code).await.unwrap();
        rig.settled().await;
        rig
    }

    pub async fn start(&mut self) {
        self.start_on(0).await;
    }

    pub async fn start_on(&mut self, port: u16) {
        let options = Options {
            port,
            timing: self.timing,
            announce: |_| {},
        };
        let daemon = Daemon::start(&self.fixture.main, self.home.clone(), options).await;
        self.daemon = Some(daemon.unwrap());
    }

    pub async fn stop(&mut self) {
        self.daemon.take().unwrap().stop().await;
        self.studio.disconnect();
    }

    pub async fn reconnect(&mut self) {
        let port = self.port();
        self.studio.connect(port, "").await.unwrap();
    }

    pub fn daemon(&self) -> &Daemon {
        self.daemon.as_ref().unwrap()
    }

    pub fn port(&self) -> u16 {
        self.daemon().port
    }

    pub async fn cli(&self, request: Request) -> Result<Value, Problem> {
        let mut client = Client::connect(self.port(), &self.home).await?;
        client.ask(None, &request).await
    }

    pub async fn status(&self) -> Status {
        serde_json::from_value(self.cli(Request::Status).await.unwrap()).unwrap()
    }

    pub async fn worktrees(&self) -> Vec<CheckoutInfo> {
        serde_json::from_value(self.cli(Request::WorktreeList).await.unwrap()).unwrap()
    }

    pub async fn id(&self, path: &Path) -> String {
        let path = path.display().to_string();
        let worktrees = self.worktrees().await;
        let found = worktrees.into_iter().find(|w| w.path == path);
        found.expect("checkout is listed").id
    }

    pub async fn main_id(&self) -> String {
        self.id(&self.fixture.main).await
    }

    pub async fn combat_id(&self) -> String {
        self.id(&self.fixture.combat).await
    }

    pub async fn settled(&self) -> Status {
        for _ in 0..1000 {
            let status = self.status().await;
            if matches!(
                status.state,
                SyncState::Verified | SyncState::Idle | SyncState::Blocked
            ) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never settled: {:?}", self.status().await);
    }

    pub async fn blocked(&self) -> Problem {
        self.until("a problem", |status| status.problem.is_some())
            .await
            .problem
            .unwrap()
    }

    pub async fn until(&self, what: &str, accept: impl Fn(&Status) -> bool) -> Status {
        for _ in 0..1000 {
            let status = self.status().await;
            if accept(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never saw {what}: {:?}", self.status().await);
    }

    pub async fn until_source(&self, name: &str, source: &str) {
        for _ in 0..1000 {
            if self.studio.source(name).as_deref() == Some(source) {
                self.settled().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "{name} is {:?}, expected {source:?}; {:?}",
            self.studio.source(name),
            self.status().await
        );
    }

    pub async fn quiet(&self) {
        tokio::time::sleep(Duration::from_millis(900)).await;
    }
}
