use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::manifest::{InstancePath, digest};
use crate::protocol::{Code, Problem};
use crate::scan::is_within;

pub const FILE_NAME: &str = "rxk.json";

const APPROVED_SERVICES: &[&str] = &[
    "ReplicatedFirst",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_id: Option<String>,
    pub roots: Vec<Root>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub path: String,
    pub instance: InstancePath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Build {
    pub command: Vec<String>,
    pub inputs: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

fn default_timeout() -> u64 {
    300
}

fn invalid(message: impl Into<String>) -> Problem {
    Problem::new(Code::Config, format!("{FILE_NAME}: {}", message.into()))
}

fn check_relative(path: &str) -> Result<(), Problem> {
    let portable = !path.is_empty()
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'));
    if portable {
        Ok(())
    } else {
        Err(invalid(format!(
            "`{path}` must be a relative path inside the checkout using `/`"
        )))
    }
}

impl Config {
    pub fn load(checkout: &Path) -> Result<Config, Problem> {
        let file = checkout.join(FILE_NAME);
        let text = std::fs::read_to_string(&file)
            .map_err(|error| invalid(format!("cannot read {}: {error}", file.display())))?;
        Config::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Config, Problem> {
        let config: Config =
            serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), Problem> {
        if self.target.is_empty() || self.roots.is_empty() {
            return Err(invalid("`target` and at least one root are required"));
        }
        for (index, root) in self.roots.iter().enumerate() {
            check_relative(&root.path)?;
            let service = root.instance.first().map_or("", String::as_str);
            if !APPROVED_SERVICES.contains(&service) || root.instance.len() < 2 {
                return Err(invalid(format!(
                    "root `{}` must map to a folder below one of: {}",
                    root.path,
                    APPROVED_SERVICES.join(", ")
                )));
            }
            if root.instance.iter().any(String::is_empty) {
                return Err(invalid("instance path segments cannot be empty"));
            }
            for other in &self.roots[..index] {
                let instances_overlap = root.instance.starts_with(&other.instance)
                    || other.instance.starts_with(&root.instance);
                let paths_overlap =
                    is_within(&root.path, &other.path) || is_within(&other.path, &root.path);
                if instances_overlap || paths_overlap {
                    return Err(invalid(format!(
                        "roots `{}` and `{}` overlap",
                        other.path, root.path
                    )));
                }
            }
        }
        if let Some(build) = &self.build {
            if build.command.is_empty() || build.inputs.is_empty() {
                return Err(invalid("`build` needs a `command` and its `inputs`"));
            }
            for input in &build.inputs {
                check_relative(input)?;
            }
        }
        Ok(())
    }

    pub fn digest(&self) -> String {
        digest(&serde_json::to_vec(self).expect("config serialises"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_root(path: &str, instance: &str) -> String {
        format!(r#"{{"target":"t","roots":[{{"path":"{path}","instance":{instance}}}]}}"#)
    }

    #[test]
    fn the_example_is_valid() {
        Config::parse(include_str!("../examples/rxk.json")).unwrap();
    }

    #[test]
    fn accepts_the_demo_mapping() {
        let text = with_root("demo", r#"["ReplicatedStorage","RxkDemo"]"#);
        assert_eq!(Config::parse(&text).unwrap().roots.len(), 1);
    }

    #[test]
    fn rejects_paths_and_instances_outside_approved_roots() {
        let good = r#"["ReplicatedStorage","RxkDemo"]"#;
        for path in ["", "/etc", "../other", "a/../b", "C:\\\\x", ".git", "a//b"] {
            assert!(Config::parse(&with_root(path, good)).is_err(), "{path}");
        }
        for instance in [r#"["ReplicatedStorage"]"#, r#"["Workspace","X"]"#, "[]"] {
            assert!(Config::parse(&with_root("demo", instance)).is_err());
        }
    }

    #[test]
    fn rejects_overlapping_roots_and_unknown_fields() {
        let overlapping = r#"{"target":"t","roots":[
            {"path":"a","instance":["ReplicatedStorage","A"]},
            {"path":"b","instance":["ReplicatedStorage","A","B"]}]}"#;
        assert!(Config::parse(overlapping).is_err());
        let unknown = r#"{"target":"t","roots":[],"shell":"rm"}"#;
        assert!(Config::parse(unknown).is_err());
    }
}
