use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::manifest::{InstancePath, digest};
use crate::project::directory;
use crate::protocol::{Code, Problem};
use crate::scan::is_within;

pub const FILE_NAME: &str = "rxk.json";

pub const APPROVED_SERVICES: &[&str] = &[
    "ReplicatedFirst",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub targets: Vec<Deployment>,
    pub packages: Vec<Package>,
    digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deployment {
    pub name: String,
    pub place_id: Option<String>,
    pub mapping: Mapping,
    pub steps: Vec<Step>,
    pub builds_everything: bool,
    pub packages: Vec<Package>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mapping {
    Roots(Vec<Root>),
    Project(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub root: String,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub dir: String,
    pub command: Vec<String>,
    pub timeout_seconds: u64,
    pub inputs: Vec<String>,
    pub output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub path: String,
    pub instance: InstancePath,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct File {
    target: Option<String>,
    place_id: Option<String>,
    #[serde(default)]
    roots: Vec<Root>,
    project: Option<String>,
    build: Option<Build>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    packages: BTreeMap<String, PackageEntry>,
    #[serde(default)]
    targets: BTreeMap<String, TargetEntry>,
}

#[derive(Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TargetEntry {
    place_id: Option<String>,
    #[serde(default)]
    roots: Vec<Root>,
    project: Option<String>,
    build: Option<Build>,
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PackageEntry {
    root: String,
    output: String,
    build: Option<Build>,
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Build {
    command: Vec<String>,
    inputs: Vec<String>,
    #[serde(default = "default_timeout")]
    timeout_seconds: u64,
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

fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_string()
    } else {
        format!("{dir}/{path}")
    }
}

fn check_roots(roots: &[Root]) -> Result<(), Problem> {
    for (index, root) in roots.iter().enumerate() {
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
        for other in &roots[..index] {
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
    Ok(())
}

impl File {
    fn needed(&self, names: &[String]) -> Result<Vec<&str>, Problem> {
        let mut order = Vec::new();
        let mut open = Vec::new();
        for name in names {
            self.visit(name, &mut open, &mut order)?;
        }
        Ok(order)
    }

    fn visit<'a>(
        &'a self,
        name: &str,
        open: &mut Vec<&'a str>,
        order: &mut Vec<&'a str>,
    ) -> Result<(), Problem> {
        let Some((name, package)) = self.packages.get_key_value(name) else {
            return Err(invalid(format!("there is no package `{name}`")));
        };
        if open.contains(&name.as_str()) {
            return Err(invalid(format!("package `{name}` depends on itself")));
        }
        if !order.contains(&name.as_str()) {
            open.push(name);
            for other in &package.depends_on {
                self.visit(other, open, order)?;
            }
            open.pop();
            order.push(name);
        }
        Ok(())
    }

    fn package(&self, name: &str) -> Package {
        let entry = &self.packages[name];
        Package {
            name: name.to_string(),
            root: entry.root.clone(),
            output: join(&entry.root, &entry.output),
        }
    }

    fn step(&self, name: String, dir: &str, build: &Build, uses: &[&str]) -> Result<Step, Problem> {
        if build.command.is_empty() || build.inputs.is_empty() {
            return Err(invalid("`build` needs a `command` and its `inputs`"));
        }
        let mut inputs = Vec::new();
        for input in &build.inputs {
            check_relative(input)?;
            inputs.push(join(dir, input));
        }
        for used in uses {
            let package = &self.packages[*used];
            match &package.build {
                Some(build) => inputs.extend(build.inputs.iter().map(|i| join(&package.root, i))),
                None => inputs.push(self.package(used).output),
            }
        }
        inputs.sort();
        inputs.dedup();
        Ok(Step {
            name,
            dir: dir.to_string(),
            command: build.command.clone(),
            timeout_seconds: build.timeout_seconds,
            inputs,
            output: None,
        })
    }

    fn deployment(&self, name: &str, entry: &TargetEntry) -> Result<Deployment, Problem> {
        let mapping = match (&entry.project, &entry.roots[..]) {
            (Some(file), []) => {
                check_relative(file)?;
                if !file.ends_with(".project.json") {
                    return Err(invalid(format!("`{file}` must end in .project.json")));
                }
                Mapping::Project(file.clone())
            }
            (None, [_, ..]) => {
                check_roots(&entry.roots)?;
                Mapping::Roots(entry.roots.clone())
            }
            _ => {
                return Err(invalid(format!(
                    "target `{name}` needs either a `project` or `roots`"
                )));
            }
        };
        if name.is_empty() {
            return Err(invalid("a target needs a name"));
        }
        let packages = self.needed(&entry.depends_on)?;
        let mut steps = Vec::new();
        for used in &packages {
            let package = &self.packages[*used];
            if let Some(build) = &package.build {
                let inner = self.needed(&package.depends_on)?;
                let step = self.step(format!("package {used}"), &package.root, build, &inner)?;
                steps.push(Step {
                    output: Some(self.package(used).output),
                    ..step
                });
            }
        }
        if let Some(build) = &entry.build {
            let dir = match &mapping {
                Mapping::Project(file) => directory(file),
                Mapping::Roots(_) => "",
            };
            steps.push(self.step(format!("target {name}"), dir, build, &packages)?);
        }
        Ok(Deployment {
            name: name.to_string(),
            place_id: entry.place_id.clone(),
            mapping,
            builds_everything: steps.len() == packages.len() + 1,
            steps,
            packages: packages.iter().map(|used| self.package(used)).collect(),
        })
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
        let unreadable = |error: serde_json::Error| invalid(error.to_string());
        let normalised: serde_json::Value = serde_json::from_str(text).map_err(unreadable)?;
        let mut file: File = serde_json::from_str(text).map_err(unreadable)?;
        let only = TargetEntry {
            place_id: file.place_id.take(),
            roots: std::mem::take(&mut file.roots),
            project: file.project.take(),
            build: file.build.take(),
            depends_on: std::mem::take(&mut file.depends_on),
        };
        for package in file.packages.values() {
            check_relative(&package.root)?;
            check_relative(&package.output)?;
        }
        file.needed(&file.packages.keys().cloned().collect::<Vec<_>>())?;
        let targets = match (&file.target, file.targets.is_empty()) {
            (Some(name), true) => vec![file.deployment(name, &only)?],
            (None, false) if only == TargetEntry::default() => file
                .targets
                .iter()
                .map(|(name, entry)| file.deployment(name, entry))
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(invalid(
                    "use either `target` for one place or `targets` for several",
                ));
            }
        };
        let mut places = BTreeMap::new();
        for target in &targets {
            if let Some(place) = &target.place_id
                && let Some(other) = places.insert(place, &target.name)
            {
                return Err(invalid(format!(
                    "targets `{other}` and `{}` both use place {place}",
                    target.name
                )));
            }
        }
        Ok(Config {
            targets,
            packages: file
                .packages
                .keys()
                .map(|name| file.package(name))
                .collect(),
            digest: digest(normalised.to_string().as_bytes()),
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_root(path: &str, instance: &str) -> String {
        format!(r#"{{"target":"t","roots":[{{"path":"{path}","instance":{instance}}}]}}"#)
    }

    const WORKSPACE: &str = r#"{
      "packages": {
        "combat": { "root": "packages/combat", "output": "out", "dependsOn": ["maths"],
          "build": { "command": ["build"], "inputs": ["src"] } },
        "maths": { "root": "packages/maths", "output": "out",
          "build": { "command": ["build"], "inputs": ["src"] } },
        "art": { "root": "packages/art", "output": "lib" }
      },
      "targets": {
        "lobby": { "project": "apps/lobby/default.project.json", "placeId": "100001",
          "dependsOn": ["combat"], "build": { "command": ["build"], "inputs": ["src"] } },
        "match": { "project": "apps/match/default.project.json", "placeId": "100002",
          "dependsOn": ["art", "combat"] }
      }
    }"#;

    #[test]
    fn the_examples_are_valid() {
        Config::parse(include_str!("../examples/rxk.json")).unwrap();
        Config::parse(include_str!("../examples/workspace.json")).unwrap();
    }

    #[test]
    fn accepts_the_demo_mapping() {
        let text = with_root("demo", r#"["ReplicatedStorage","RxkDemo"]"#);
        assert_eq!(Config::parse(&text).unwrap().targets.len(), 1);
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

    #[test]
    fn packages_are_built_before_what_uses_them() {
        let config = Config::parse(WORKSPACE).unwrap();
        let steps = |target: usize| -> Vec<(&str, &str)> {
            let steps = config.targets[target].steps.iter();
            steps.map(|s| (s.name.as_str(), s.dir.as_str())).collect()
        };
        let packages = [
            ("package maths", "packages/maths"),
            ("package combat", "packages/combat"),
        ];
        assert_eq!(steps(1), packages);
        assert_eq!(steps(0)[..2], packages);
        assert_eq!(steps(0)[2], ("target lobby", "apps/lobby"));
        assert!(config.targets[0].builds_everything);
        assert!(!config.targets[1].builds_everything);
        assert_eq!(
            config.targets[0].steps[2].inputs,
            [
                "apps/lobby/src",
                "packages/combat/src",
                "packages/maths/src"
            ]
        );
    }

    #[test]
    fn rejects_workspaces_that_cannot_work() {
        for (from, to) in [
            (r#""dependsOn": ["maths"]"#, r#""dependsOn": ["combat"]"#),
            (r#""dependsOn": ["maths"]"#, r#""dependsOn": ["absent"]"#),
            ("100002", "100001"),
            (r#""packages": {"#, r#""target": "t", "packages": {"#),
            ("apps/match/default.project.json", "../default.project.json"),
            ("apps/match/default.project.json", "apps/match/place.json"),
        ] {
            assert!(
                Config::parse(&WORKSPACE.replacen(from, to, 1)).is_err(),
                "{to}"
            );
        }
        assert!(Config::parse("{}").is_err());
    }
}
