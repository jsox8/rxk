use serde_json::{Map, Value};

use crate::config::APPROVED_SERVICES;
use crate::data::plain_json;
use crate::manifest::{InstancePath, MAX_NAME_CHARS, display_path};
use crate::protocol::{Code, Problem};

const CONTAINERS: &[&str] = &["StarterPlayerScripts", "StarterCharacterScripts"];
const FIELDS: &[&str] = &[
    "$className",
    "$path",
    "$properties",
    "$attributes",
    "$ignoreUnknownInstances",
    "$id",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub instance: InstancePath,
    pub anchored: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub places: Vec<Place>,
    pub folders: Vec<InstancePath>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Project {
    file: String,
    pub name: Option<String>,
    pub legacy: Option<bool>,
    pub ignore: Vec<Glob>,
    tree: Value,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Game,
    Service,
    Container,
    Inside,
}

pub fn directory(file: &str) -> &str {
    file.rsplit_once('/').map_or("", |(dir, _)| dir)
}

pub fn resolve(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains(['\\', ':']) {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some(parts.join("/"))
}

impl Project {
    pub fn parse(file: &str, text: &str) -> Result<Project, Problem> {
        let bad = |reason: String| {
            Problem::new(Code::Config, format!("{file}: {reason}")).with_paths([file.to_string()])
        };
        let value: Value =
            serde_json::from_str(&plain_json(text)).map_err(|error| bad(error.to_string()))?;
        let tree = value.get("tree").cloned();
        let mut ignore = Vec::new();
        for pattern in value["globIgnorePaths"].as_array().into_iter().flatten() {
            let text = pattern
                .as_str()
                .ok_or_else(|| bad("`globIgnorePaths` must hold text".into()))?;
            ignore.extend(Glob::parse(text).map_err(bad)?);
        }
        Ok(Project {
            file: file.into(),
            name: value["name"].as_str().map(String::from),
            legacy: value["emitLegacyScripts"].as_bool(),
            ignore,
            tree: tree.ok_or_else(|| bad("`tree` is missing".into()))?,
        })
    }

    pub fn game(&self) -> Result<Layout, Problem> {
        let mut layout = Layout::default();
        self.describe(&mut layout, Vec::new(), &self.tree, Role::Game)?;
        Ok(layout)
    }

    pub fn nested(&self, instance: InstancePath) -> Result<Layout, Problem> {
        let mut layout = Layout::default();
        self.describe(&mut layout, instance, &self.tree, Role::Inside)?;
        Ok(layout)
    }

    fn unsupported(&self, instance: &InstancePath, reason: &str) -> Problem {
        let at = if instance.is_empty() {
            "the tree".into()
        } else {
            display_path(instance)
        };
        Problem::new(Code::Unsupported, format!("{}: {at} {reason}", self.file))
            .with_paths([self.file.clone()])
    }

    fn describe(
        &self,
        layout: &mut Layout,
        instance: InstancePath,
        value: &Value,
        role: Role,
    ) -> Result<(), Problem> {
        let refuse = |reason: &str| self.unsupported(&instance, reason);
        let node = value
            .as_object()
            .ok_or_else(|| refuse("must be an object"))?;
        if let Some(field) = node
            .keys()
            .find(|key| key.starts_with('$') && !FIELDS.contains(&key.as_str()))
        {
            return Err(refuse(&format!("uses `{field}`, which rxk does not know")));
        }
        let name = instance.last().map_or("", String::as_str);
        let class = node.get("$className").and_then(Value::as_str);
        let expected = match role {
            Role::Game => Some("DataModel"),
            Role::Service | Role::Container => Some(name),
            Role::Inside => Some("Folder"),
        };
        let creatable = class.is_none() || class == expected;
        let reachable = role != Role::Service || APPROVED_SERVICES.contains(&name);
        if !creatable || !reachable {
            let syncs = if creatable {
                children(node).any(|(_, child)| maps_files(child)) || node.contains_key("$path")
            } else {
                maps_files(value)
            };
            if role == Role::Game || syncs {
                return Err(refuse(&match (role, class) {
                    (Role::Game, _) => "is not a place; its root must be a DataModel".into(),
                    (_, Some(class)) if !creatable => {
                        format!("is a {class}, so rxk cannot sync the files below it yet")
                    }
                    _ => "is not a service that rxk writes to".into(),
                }));
            }
            if !creatable || children(node).next().is_some() {
                let what = class.filter(|_| !creatable).unwrap_or("not only scripts");
                layout
                    .notes
                    .push(format!("Not synced: {} ({what})", display_path(&instance)));
            } else {
                self.note_properties(layout, &instance, node);
            }
            return Ok(());
        }
        self.note_properties(layout, &instance, node);

        let path = match node.get("$path") {
            None => None,
            Some(Value::String(path)) => Some(path),
            Some(_) => {
                return Err(refuse(
                    "has an optional `$path`, which is not supported yet",
                ));
            }
        };
        let anchored = matches!(role, Role::Service | Role::Container);
        match path {
            Some(_) if role == Role::Game => return Err(refuse("cannot be a `$path`")),
            Some(path) => {
                let resolved = resolve(directory(&self.file), path)
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        refuse(&format!("maps `{path}`, which is not inside this worktree"))
                    })?;
                layout.places.push(Place {
                    path: resolved,
                    instance: instance.clone(),
                    anchored,
                });
            }
            None if role == Role::Inside && class.is_none() => {
                return Err(refuse("needs `$className` or `$path`"));
            }
            None if role == Role::Inside => layout.folders.push(instance.clone()),
            None => {}
        }
        for (name, child) in children(node) {
            let mut path = instance.clone();
            path.push(name.clone());
            if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
                return Err(self.unsupported(&path, "is not a name Studio accepts"));
            }
            let role = match role {
                Role::Game => Role::Service,
                Role::Service
                    if instance[0] == "StarterPlayer" && CONTAINERS.contains(&name.as_str()) =>
                {
                    Role::Container
                }
                _ => Role::Inside,
            };
            self.describe(layout, path, child, role)?;
        }
        Ok(())
    }

    fn note_properties(
        &self,
        layout: &mut Layout,
        instance: &InstancePath,
        node: &Map<String, Value>,
    ) {
        let sets = |field: &str| {
            node.get(field)
                .and_then(Value::as_object)
                .is_some_and(|values| !values.is_empty())
        };
        if sets("$properties") || sets("$attributes") {
            layout.notes.push(format!(
                "Not synced: properties of {}",
                display_path(instance)
            ));
        }
    }
}

fn children(node: &Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    node.iter().filter(|(key, _)| !key.starts_with('$'))
}

fn maps_files(value: &Value) -> bool {
    value.as_object().is_some_and(|node| {
        node.contains_key("$path") || children(node).any(|(_, child)| maps_files(child))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Literal(char),
    Any,
    Many,
    Directories,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glob(Vec<Token>);

impl Glob {
    pub fn parse(pattern: &str) -> Result<Vec<Glob>, String> {
        if let Some((before, rest)) = pattern.split_once('{') {
            let (choices, after) = rest
                .split_once('}')
                .filter(|(choices, _)| !choices.contains('{'))
                .ok_or_else(|| format!("rxk cannot read the pattern `{pattern}`"))?;
            let mut globs = Vec::new();
            for choice in choices.split(',') {
                globs.extend(Glob::parse(&format!("{before}{choice}{after}"))?);
            }
            return Ok(globs);
        }
        if pattern.contains(['[', ']', '}', '\\']) {
            return Err(format!("rxk cannot read the pattern `{pattern}`"));
        }
        let characters: Vec<char> = pattern.chars().collect();
        let mut tokens = Vec::new();
        let mut at = 0;
        while at < characters.len() {
            let starts_part = at == 0 || characters[at - 1] == '/';
            let token = match characters[at..] {
                ['*', '*', '/', ..] if starts_part => {
                    at += 2;
                    Token::Directories
                }
                ['*', ..] => Token::Many,
                ['?', ..] => Token::Any,
                [character, ..] => Token::Literal(character),
                [] => break,
            };
            tokens.push(token);
            at += 1;
        }
        Ok(vec![Glob(tokens)])
    }

    pub fn matches(&self, path: &str) -> bool {
        let text: Vec<char> = path.chars().collect();
        let mut reached = vec![false; text.len() + 1];
        reached[0] = true;
        for token in &self.0 {
            let mut next = vec![false; text.len() + 1];
            let mut open = false;
            for at in 0..=text.len() {
                let previous = at.checked_sub(1);
                next[at] = match token {
                    Token::Literal(wanted) => {
                        previous.is_some_and(|p| reached[p] && text[p] == *wanted)
                    }
                    Token::Any => previous.is_some_and(|p| reached[p]),
                    Token::Many => open || reached[at],
                    Token::Directories => {
                        reached[at] || (open && previous.is_some_and(|p| text[p] == '/'))
                    }
                };
                open |= reached[at];
            }
            reached = next;
        }
        reached[text.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(tree: &str) -> Result<Layout, Problem> {
        let text = format!(r#"{{"name":"p","tree":{tree}}}"#);
        Project::parse("apps/lobby/default.project.json", &text)?.game()
    }

    fn path(text: &str) -> InstancePath {
        text.split('.').map(String::from).collect()
    }

    #[test]
    fn reads_a_roblox_ts_place() {
        let layout = layout(
            r#"{
            "$className": "DataModel",
            "ServerScriptService": { "TS": { "$path": "out/server" } },
            "ReplicatedStorage": {
                "$className": "ReplicatedStorage",
                "rbxts_include": {
                    "$path": "include",
                    "node_modules": { "$className": "Folder", "@rbxts": { "$path": "node_modules/@rbxts" } }
                },
                "Combat": { "$path": "../../packages/combat/out" }
            },
            "StarterPlayer": { "StarterPlayerScripts": { "$path": "out/client" } },
            "HttpService": { "$properties": { "HttpEnabled": true } },
            "Workspace": { "Baseplate": { "$className": "Part", "$properties": { "Anchored": true } } }
        }"#,
        )
        .unwrap();
        let places: Vec<(String, String, bool)> = layout
            .places
            .iter()
            .map(|p| (p.path.clone(), display_path(&p.instance), p.anchored))
            .collect();
        let expected = [
            ("packages/combat/out", "ReplicatedStorage.Combat", false),
            (
                "apps/lobby/include",
                "ReplicatedStorage.rbxts_include",
                false,
            ),
            (
                "apps/lobby/node_modules/@rbxts",
                "ReplicatedStorage.rbxts_include.node_modules.@rbxts",
                false,
            ),
            ("apps/lobby/out/server", "ServerScriptService.TS", false),
            (
                "apps/lobby/out/client",
                "StarterPlayer.StarterPlayerScripts",
                true,
            ),
        ];
        assert_eq!(
            places,
            expected.map(|(path, instance, anchored)| (path.into(), instance.into(), anchored))
        );
        assert_eq!(
            layout.folders,
            [path("ReplicatedStorage.rbxts_include.node_modules")]
        );
        assert_eq!(layout.notes.len(), 2, "{:?}", layout.notes);
    }

    #[test]
    fn refuses_what_would_leave_code_out_and_notes_the_rest() {
        for tree in [
            r#"{ "$path": "src" }"#,
            r#"{ "$className": "Folder" }"#,
            r#"{ "Workspace": { "Scripts": { "$path": "src" } } }"#,
            r#"{ "ReplicatedStorage": { "M": { "$className": "Model", "S": { "$path": "src" } } } }"#,
            r#"{ "ReplicatedStorage": { "A": {} } }"#,
            r#"{ "ReplicatedStorage": { "A": { "$path": "../../../outside" } } }"#,
            r#"{ "ReplicatedStorage": { "A": { "$path": "/etc" } } }"#,
            r#"{ "ReplicatedStorage": { "A": { "$path": { "optional": "x" } } } }"#,
            r#"{ "ReplicatedStorage": { "A": { "$path": "a", "$shell": "rm" } } }"#,
            r#"{ "ReplicatedStorage": { "$className": "Folder", "A": { "$path": "a" } } }"#,
        ] {
            assert!(layout(tree).is_err(), "{tree}");
        }
        let fire = r#"{ "ReplicatedStorage": { "Fire": { "$className": "RemoteEvent" } } }"#;
        let noted = layout(fire).unwrap();
        assert_eq!(
            noted.notes,
            ["Not synced: ReplicatedStorage.Fire (RemoteEvent)"]
        );
    }

    #[test]
    fn patterns_cross_directories_like_rojo() {
        let matches = |pattern: &str, path: &str| {
            let globs = Glob::parse(pattern).unwrap();
            globs.iter().any(|glob| glob.matches(path))
        };
        for (pattern, path, expected) in [
            ("**/package.json", "package.json", true),
            ("**/package.json", "a/b/package.json", true),
            ("**/package.json", "a/my-package.json", false),
            ("*.spec.luau", "src/deep/b.spec.luau", true),
            ("src/deep", "src/deep", true),
            ("src/deep", "src/deep/x", false),
            ("src/**", "src", false),
            ("src/**", "src/a/b", true),
            ("src/**/x.lua", "src/x.lua", true),
            ("src/**/x.lua", "src/a/b/x.lua", true),
            ("src/**/x.lua", "src/ax.lua", false),
            ("**/*.{spec,story}.lua*", "a/b.story.luau", true),
            ("?.lua", "a.lua", true),
            ("?.lua", "ab.lua", false),
        ] {
            assert_eq!(matches(pattern, path), expected, "{pattern} {path}");
        }
        assert!(Glob::parse("[ab].lua").is_err());
    }
}
