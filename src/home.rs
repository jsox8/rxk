use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::manifest::{InstancePath, Manifest, digest};
use crate::plan::Change;
use crate::protocol::{Code, Problem};

const STATE_VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct Home(PathBuf);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trust {
    pub control_token: String,
    #[serde(default)]
    pub pairings: BTreeMap<String, String>,
    #[serde(default)]
    pub approvals: BTreeMap<String, Approval>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub config_digest: String,
    #[serde(default)]
    pub build_checkouts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub session: String,
    pub place_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transition {
    pub op: String,
    pub switch: bool,
    pub from: Option<String>,
    pub to: Option<String>,
    pub revision: u64,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetState {
    pub version: u32,
    pub repository: String,
    pub target: String,
    pub roots: Vec<InstancePath>,
    pub binding: Option<Binding>,
    pub generation: u64,
    pub revision: u64,
    pub active: Option<String>,
    pub previous: Option<String>,
    pub paused: bool,
    pub owned: Manifest,
    #[serde(default)]
    pub removed: Manifest,
    pub pending: Option<Transition>,
}

pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the operating system provides randomness");
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn storage(action: &str, path: &Path, error: impl std::fmt::Display) -> Problem {
    Problem::new(
        Code::Storage,
        format!("cannot {action} {}: {error}", path.display()),
    )
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, Problem> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| storage("understand", path, error)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(storage("read", path, error)),
    }
}

fn replace_json<T: Serialize>(path: &Path, value: &T) -> Result<(), Problem> {
    let write = || -> std::io::Result<()> {
        let parent = path.parent().expect("state files live in a directory");
        fs::create_dir_all(parent)?;
        let temporary = path.with_extension(format!("{}.tmp", random_hex(4)));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        let written = file
            .write_all(&serde_json::to_vec(value)?)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, path));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    };
    write().map_err(|error| storage("write", path, error))
}

impl Home {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Home(path.into())
    }

    pub fn from_env() -> Result<Self, Problem> {
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        if let Some(path) = var("RXK_HOME") {
            return Ok(Home(path.into()));
        }
        let base = if cfg!(target_os = "macos") {
            var("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
        } else if cfg!(windows) {
            var("LOCALAPPDATA").map(PathBuf::from)
        } else {
            var("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        };
        base.map(|base| Home(base.join("rxk")))
            .ok_or_else(|| Problem::new(Code::Storage, "cannot locate a home directory"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn trust_file(&self) -> PathBuf {
        self.0.join("trust.json")
    }

    pub fn trust(&self) -> Result<Trust, Problem> {
        if let Some(trust) = read_json(&self.trust_file())? {
            return Ok(trust);
        }
        let trust = Trust {
            control_token: random_hex(32),
            ..Trust::default()
        };
        self.save_trust(&trust)?;
        Ok(trust)
    }

    pub fn existing_trust(&self) -> Result<Option<Trust>, Problem> {
        read_json(&self.trust_file())
    }

    pub fn save_trust(&self, trust: &Trust) -> Result<(), Problem> {
        replace_json(&self.trust_file(), trust)
    }

    pub fn state_file(&self, repository: &str, target: &str) -> PathBuf {
        let key = digest(format!("{repository}\n{target}").as_bytes());
        self.0.join("targets").join(format!("{}.json", &key[..16]))
    }
}

impl Trust {
    pub fn approves(&self, repository: &str, config: &Config) -> bool {
        self.approvals
            .get(repository)
            .is_some_and(|approval| approval.config_digest == config.digest())
    }

    pub fn approves_build(&self, repository: &str, config: &Config, checkout: &str) -> bool {
        self.approves(repository, config)
            && self.approvals[repository]
                .build_checkouts
                .iter()
                .any(|id| id == checkout)
    }

    pub fn approve(&mut self, repository: &str, config: &Config, checkouts: Vec<String>) {
        let approval = self.approvals.entry(repository.to_string()).or_default();
        if approval.config_digest != config.digest() {
            approval.config_digest = config.digest();
            approval.build_checkouts.clear();
        }
        for checkout in checkouts {
            if !approval.build_checkouts.contains(&checkout) {
                approval.build_checkouts.push(checkout);
            }
        }
    }
}

impl TargetState {
    pub fn load(path: &Path, repository: &str, config: &Config) -> Result<Self, Problem> {
        let roots: Vec<InstancePath> = config.roots.iter().map(|r| r.instance.clone()).collect();
        let Some(state) = read_json::<TargetState>(path)? else {
            return Ok(TargetState {
                version: STATE_VERSION,
                repository: repository.into(),
                target: config.target.clone(),
                roots,
                binding: None,
                generation: 0,
                revision: 0,
                active: None,
                previous: None,
                paused: false,
                owned: Manifest::default(),
                removed: Manifest::default(),
                pending: None,
            });
        };
        if state.version != STATE_VERSION {
            return Err(storage(
                "use",
                path,
                format!("state version {} is not supported", state.version),
            ));
        }
        if state.roots != roots && !(state.owned.0.is_empty() && state.pending.is_none()) {
            return Err(storage(
                "use",
                path,
                "the managed roots changed while rxk still owns instances under the old ones; \
                 restore the old mapping, or delete this file and clear the old folders in Studio",
            ));
        }
        Ok(TargetState { roots, ..state })
    }

    pub fn save(&self, path: &Path) -> Result<(), Problem> {
        replace_json(path, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Node;

    fn config(instance: &str) -> Config {
        Config::parse(&format!(
            r#"{{"target":"t","roots":[{{"path":"d","instance":["ReplicatedStorage","{instance}"]}}]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn state_survives_a_round_trip_and_rejects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let file = Home::at(dir.path()).state_file("/repo", "t");
        let mut state = TargetState::load(&file, "/repo", &config("A")).unwrap();
        state.generation = 4;
        state
            .owned
            .0
            .insert(vec!["ReplicatedStorage".into()], Node::folder());
        state.save(&file).unwrap();
        assert_eq!(
            TargetState::load(&file, "/repo", &config("A")).unwrap(),
            state
        );
        assert!(TargetState::load(&file, "/repo", &config("B")).is_err());

        let leftovers = fs::read_dir(file.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
        fs::write(&file, "{").unwrap();
        assert!(TargetState::load(&file, "/repo", &config("A")).is_err());
    }

    #[test]
    fn a_changed_config_loses_its_approval() {
        let mut trust = Trust::default();
        trust.approve("/repo", &config("A"), vec!["wt-1".into()]);
        assert!(trust.approves_build("/repo", &config("A"), "wt-1"));
        assert!(!trust.approves_build("/repo", &config("A"), "wt-2"));
        assert!(!trust.approves("/repo", &config("B")));
        trust.approve("/repo", &config("B"), vec![]);
        assert!(!trust.approves_build("/repo", &config("B"), "wt-1"));
    }

    #[cfg(unix)]
    #[test]
    fn trust_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let token = home.trust().unwrap().control_token;
        assert_eq!(home.trust().unwrap().control_token, token);
        let mode = fs::metadata(home.trust_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
