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
use crate::protocol::{Code, Problem, TargetInfo};
use crate::server::{self, Gate, Route};
use crate::target::{Setup, Shared, Target, Timing};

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
    pub shared: Shared,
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

        let epoch = random_hex(8);
        let shared = Shared::default();
        let mut tasks = JoinSet::new();
        let mut routes = Vec::new();
        for deployment in &config.targets {
            let state_file = home.state_file(&key, &deployment.name);
            let mut state = TargetState::load(&state_file, &key, &deployment.name)?;
            state.generation += 1;
            state.save(&state_file)?;
            let (inbox, messages) = mpsc::channel(INBOX);
            routes.push(Route {
                info: TargetInfo {
                    name: deployment.name.clone(),
                    place_id: deployment.place_id.clone(),
                },
                state_file: state_file.clone(),
                inbox,
            });
            let target = Target::new(Setup {
                config: config.clone(),
                deployment: deployment.clone(),
                repository: repository.clone(),
                home: home.clone(),
                shared: shared.clone(),
                epoch: epoch.clone(),
                timing: options.timing,
                state,
                state_file,
                inbox: messages,
            });
            tasks.spawn(target.run());
        }
        let gate = Arc::new(Gate::new(
            home,
            epoch.clone(),
            port,
            routes,
            options.announce,
        ));
        tasks.spawn(server::serve(listener, gate.clone()));
        Ok(Daemon {
            port,
            epoch,
            repository,
            config,
            shared,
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
