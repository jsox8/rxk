use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::config::Config;
use crate::git::Repository;
use crate::home::{Home, TargetState, random_hex};
use crate::protocol::{Code, Problem};
use crate::server::{self, Gate};
use crate::target::{Target, Timing};

const INBOX: usize = 256;

pub struct Options {
    pub port: u16,
    pub timing: Timing,
    pub announce: fn(&str),
}

pub struct Daemon {
    pub port: u16,
    pub epoch: String,
    pub repository: Repository,
    pub config: Config,
    gate: Arc<Gate>,
    tasks: JoinSet<()>,
}

impl Daemon {
    pub async fn start(start: &Path, home: Home, options: Options) -> Result<Daemon, Problem> {
        let repository = Repository::discover(start).await?;
        let config = Config::load(&repository.start)?;
        let key = repository.key();
        if !home.trust()?.approves(&key, &config) {
            return Err(Problem::new(
                Code::Untrusted,
                "this repository's rxk.json has not been approved, or it changed since",
            )
            .with_action("Review rxk.json, then run `rxk trust`."));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port))
            .await
            .map_err(|error| match error.kind() {
                ErrorKind::AddrInUse => Problem::new(
                    Code::AlreadyRunning,
                    format!("port {} is already in use", options.port),
                ),
                _ => Problem::new(Code::Storage, format!("cannot listen: {error}")),
            })?;
        let port = listener
            .local_addr()
            .map_err(|error| Problem::new(Code::Storage, error.to_string()))?
            .port();

        let state_file = home.state_file(&key, &config.target);
        let mut state = TargetState::load(&state_file, &key, &config)?;
        state.generation += 1;
        state.save(&state_file)?;

        let epoch = random_hex(8);
        let (inbox, messages) = mpsc::channel(INBOX);
        let gate = Arc::new(Gate::new(
            home.clone(),
            epoch.clone(),
            state.generation,
            port,
            inbox,
            options.announce,
        ));
        let target = Target::new(
            config.clone(),
            repository.clone(),
            home,
            state,
            state_file,
            epoch.clone(),
            options.timing,
            messages,
        );
        let mut tasks = JoinSet::new();
        tasks.spawn(target.run());
        tasks.spawn(server::serve(listener, gate.clone()));
        Ok(Daemon {
            port,
            epoch,
            repository,
            config,
            gate,
            tasks,
        })
    }

    pub fn pairing_code(&self) -> String {
        self.gate.code()
    }

    pub async fn finished(&mut self) {
        self.tasks.join_next().await;
    }

    pub async fn stop(mut self) {
        self.tasks.shutdown().await;
    }
}
