use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::config::{Mapping, Root};
use crate::data::plain_json;
use crate::deps;
use crate::files::{Files, Script};
use crate::manifest::{Class, Digest, InstancePath, MAX_NAME_CHARS, Manifest, Node, display_path};
use crate::project::{Glob, Layout, Project, directory};
use crate::protocol::{Code, Problem};

const NESTED_PROJECT: &str = "default.project.json";
const MODULES: &str = "node_modules";
const PACKAGE_SETTINGS: &[&str] = &["package.json", "tsconfig.json"];
const MODELS: &[&str] = &[".rbxm", ".rbxmx", ".model.json", ".model.jsonc"];
const SETTINGS: &[&str] = &[".meta.jsonc", ".project.jsonc"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Module,
    Server,
    Client,
    Plugin,
}

#[derive(Clone, Debug)]
enum Entry {
    Folder,
    Project,
    Script { kind: Kind, script: Script },
}

type Entries = BTreeMap<String, Entry>;

#[derive(Clone, Debug)]
struct Rules {
    ignore: Vec<(String, Arc<[Glob]>)>,
    legacy: bool,
    projects: Vec<String>,
}

#[derive(Clone, Debug)]
struct Mount {
    path: String,
    instance: InstancePath,
    anchored: bool,
    rules: Rules,
    entries: Entries,
    links: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Tree {
    base: PathBuf,
    files: Files,
    layout: Layout,
    mounts: Vec<Mount>,
    deciders: BTreeSet<String>,
    is_partial: bool,
}

#[derive(Clone, Debug)]
pub struct Frozen {
    base: PathBuf,
    files: Files,
    sources: BTreeMap<InstancePath, String>,
    pub manifest: Manifest,
    pub notes: Vec<String>,
    pub unpopulated: Vec<Unpopulated>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unpopulated {
    pub path: String,
    pub instance: InstancePath,
    pub others: Vec<InstancePath>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    At {
        instance: InstancePath,
        is_root: bool,
    },
    Gone(InstancePath),
    Skipped(String),
}

enum Mapped {
    Script { stem: String, kind: Kind },
    Data { stem: String },
    Project { stem: String },
    Meta,
    Ignored,
    Unsupported(&'static str),
}

fn map_file(name: &str) -> Mapped {
    let lower = name.to_ascii_lowercase();
    if name.starts_with('.') || lower.ends_with(".d.ts") {
        return Mapped::Ignored;
    }
    if let Some(stem) = name
        .strip_suffix(".luau")
        .or_else(|| name.strip_suffix(".lua"))
    {
        let (stem, kind) = [
            (".server", Kind::Server),
            (".client", Kind::Client),
            (".plugin", Kind::Plugin),
        ]
        .into_iter()
        .find_map(|(suffix, kind)| Some((stem.strip_suffix(suffix)?, kind)))
        .unwrap_or((stem, Kind::Module));
        return Mapped::Script {
            stem: stem.to_string(),
            kind,
        };
    }
    if let Some(stem) = name.strip_suffix(".project.json") {
        return Mapped::Project { stem: stem.into() };
    }
    if name.ends_with(".meta.json") {
        return Mapped::Meta;
    }
    if is_model(name) || SETTINGS.iter().any(|suffix| name.ends_with(suffix)) {
        return Mapped::Unsupported("this file type is not supported yet");
    }
    if let Some((stem, "json" | "jsonc" | "toml")) = name.rsplit_once('.') {
        return Mapped::Data { stem: stem.into() };
    }
    let extension = lower.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension {
        "json" | "jsonc" | "toml" | "yaml" | "yml" | "csv" | "txt" | "rbxm" | "rbxmx" => {
            Mapped::Unsupported("this file type is not supported yet")
        }
        _ => Mapped::Ignored,
    }
}

fn is_model(name: &str) -> bool {
    MODELS.iter().any(|suffix| name.ends_with(suffix))
}

fn is_package_settings(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    is_packaged(rel) && PACKAGE_SETTINGS.contains(&name)
}

pub fn is_packaged(rel: &str) -> bool {
    rel.split('/').any(|part| part == MODULES)
}

pub fn is_nested_checkout(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

fn failed(path: &str, reason: impl std::fmt::Display) -> Problem {
    Problem::new(Code::Unsupported, format!("{path}: {reason}")).with_paths([path.to_string()])
}

pub fn missing_root(path: &str) -> Problem {
    let action = if is_packaged(path) {
        "Install this worktree's packages; Studio keeps its last good state."
    } else {
        "Restore the directory or finish the build; Studio keeps its last good state."
    };
    Problem::new(
        Code::OutputMissing,
        format!("managed directory `{path}` does not exist"),
    )
    .with_paths([path.to_string()])
    .with_action(action)
}

fn load_project(base: &Path, file: &str) -> Result<Project, Problem> {
    let text = fs::read_to_string(base.join(file)).map_err(|error| {
        Problem::new(Code::Config, format!("cannot read {file}: {error}"))
            .with_paths([file.to_string()])
    })?;
    Project::parse(file, &text)
}

impl Rules {
    fn top() -> Self {
        Rules {
            ignore: Vec::new(),
            legacy: true,
            projects: Vec::new(),
        }
    }

    fn within(&self, project: &Project, file: &str) -> Self {
        let mut rules = self.clone();
        if !project.ignore.is_empty() {
            let ignore = (directory(file).to_string(), project.ignore.clone().into());
            rules.ignore.push(ignore);
        }
        rules.legacy = project.legacy.unwrap_or(rules.legacy);
        rules.projects.push(file.to_string());
        rules
    }

    fn ignores(&self, rel: &str) -> bool {
        self.ignore.iter().any(|(dir, globs)| {
            let inner = if dir.is_empty() {
                Some(rel)
            } else {
                rel.strip_prefix(dir.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            inner.is_some_and(|inner| globs.iter().any(|glob| glob.matches(inner)))
        })
    }

    fn class(&self, kind: Kind) -> Class {
        match (kind, self.legacy) {
            (Kind::Module, _) => Class::ModuleScript,
            (Kind::Plugin, _) => Class::PluginScript,
            (Kind::Server, true) => Class::Script,
            (Kind::Client, true) => Class::LocalScript,
            (Kind::Server, false) => Class::ServerScript,
            (Kind::Client, false) => Class::ClientScript,
        }
    }
}

struct Nested {
    file: String,
    instance: InstancePath,
    rules: Rules,
}

struct Walk<'a> {
    base: &'a Path,
    files: &'a Files,
    keep_warm: bool,
    seen: &'a mut BTreeSet<String>,
    mount: &'a mut Mount,
    nested: Vec<Nested>,
}

impl Walk<'_> {
    fn enter(&mut self) -> Result<(), Problem> {
        let path = self.mount.path.clone();
        self.seen.insert(path.clone());
        let target = fs::canonicalize(self.base.join(&path)).map_err(|_| missing_root(&path))?;
        let real = self.inside(&path, &target)?;
        self.link(&path, &real);
        if target.is_dir() {
            return self.walk(&path, &real);
        }
        if self.mount.anchored {
            return Err(failed(&path, "a file cannot replace a service"));
        }
        self.file(&path, &real)?;
        if self.mount.entries.is_empty() {
            return Err(failed(&path, "this file type is not supported yet"));
        }
        Ok(())
    }

    fn link(&mut self, rel: &str, real: &str) {
        self.seen.extend([rel.to_string(), real.to_string()]);
        self.mount.links.insert(rel.to_string(), real.to_string());
    }

    fn inside(&self, rel: &str, target: &Path) -> Result<String, Problem> {
        relative(self.base, target)
            .filter(|real| !real.is_empty() && !is_within(real, ".git"))
            .ok_or_else(|| failed(rel, "links outside this worktree"))
    }

    fn nest(&mut self, rel: &str, file: String, stem: Option<&str>) -> Result<(), Problem> {
        if self.mount.rules.projects.contains(&file) {
            return Err(failed(&file, "this project includes itself"));
        }
        if self.mount.anchored && rel == self.mount.path {
            return Err(failed(&file, "a nested project cannot replace a service"));
        }
        self.seen.insert(file.clone());
        let project = load_project(self.base, &file)?;
        let mut instance = self.mount.instance_of(rel);
        if rel != self.mount.path
            && let Some(name) = project.name.as_deref().or(stem)
        {
            check_name(&file, name)?;
            instance.pop();
            instance.push(name.to_string());
        }
        self.mount.entries.insert(rel.to_string(), Entry::Project);
        let rules = self.mount.rules.within(&project, &file);
        self.nested.push(Nested {
            file,
            instance,
            rules,
        });
        Ok(())
    }

    fn walk(&mut self, rel: &str, real: &str) -> Result<(), Problem> {
        let listing = match fs::read_dir(self.base.join(real)) {
            Ok(listing) => listing,
            Err(error) if error.kind() == ErrorKind::NotFound => return self.vanished(rel),
            Err(error) => return Err(failed(rel, error)),
        };
        let mut names = Vec::new();
        for item in listing {
            let name = item.map_err(|error| failed(rel, error))?.file_name();
            match name.into_string() {
                Ok(name) => names.push(name),
                Err(name) => return Err(failed(rel, format!("{name:?} is not valid UTF-8"))),
            }
        }
        if names.iter().any(|name| name == NESTED_PROJECT) {
            return self.nest(rel, format!("{real}/{NESTED_PROJECT}"), None);
        }
        self.mount.entries.insert(rel.to_string(), Entry::Folder);
        let scopes_only = real.rsplit('/').next() == Some(MODULES);
        for name in names {
            if !scopes_only || name.starts_with('@') {
                self.visit(&format!("{rel}/{name}"), &format!("{real}/{name}"))?;
            }
        }
        Ok(())
    }

    fn vanished(&mut self, rel: &str) -> Result<(), Problem> {
        if rel == self.mount.path {
            return Err(missing_root(rel));
        }
        self.mount.detach(rel);
        Ok(())
    }

    fn visit(&mut self, rel: &str, real: &str) -> Result<(), Problem> {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if name.starts_with('.') || self.mount.rules.ignores(rel) {
            return Ok(());
        }
        let full = self.base.join(real);
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return self.vanished(rel),
            Err(error) => return Err(failed(rel, error)),
        };
        let mut real = real.to_string();
        let mut is_dir = meta.is_dir();
        if meta.is_symlink() {
            let target = fs::canonicalize(&full).ok();
            is_dir = target.as_ref().is_some_and(|target| target.is_dir());
            if !is_dir && matches!(map_file(name), Mapped::Ignored) {
                return Ok(());
            }
            let target = target.ok_or_else(|| failed(rel, "the link is broken"))?;
            real = self.inside(rel, &target)?;
            if is_dir && self.mount.loops(rel, &real) {
                return Err(failed(rel, "links back to a directory that contains it"));
            }
            self.link(rel, &real);
        }
        if !is_dir {
            return self.file(rel, &real);
        }
        if is_nested_checkout(&self.base.join(&real)) {
            return Ok(());
        }
        check_name(rel, name)?;
        self.walk(rel, &real)
    }

    fn file(&mut self, rel: &str, real: &str) -> Result<(), Problem> {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        match map_file(name) {
            Mapped::Ignored => Ok(()),
            Mapped::Unsupported(_) if is_packaged(rel) && !is_model(name) => Ok(()),
            Mapped::Unsupported(reason) => Err(failed(rel, reason)),
            Mapped::Meta => check_meta(rel, &self.base.join(real)),
            Mapped::Project { stem } => self.nest(rel, real.to_string(), Some(&stem)),
            Mapped::Data { .. } if is_package_settings(rel) => Ok(()),
            Mapped::Data { stem } => self.script(rel, real, &stem, Kind::Module),
            Mapped::Script { stem, kind } => self.script(rel, real, &stem, kind),
        }
    }

    fn script(&mut self, rel: &str, real: &str, stem: &str, kind: Kind) -> Result<(), Problem> {
        check_name(rel, stem)?;
        let loaded = self.files.load(&self.base.join(real), self.keep_warm);
        let Some(loaded) = loaded.map_err(|error| failed(rel, error))? else {
            return self.vanished(rel);
        };
        let script = loaded
            .script
            .expect("scripts are recognised by their extension")
            .map_err(|reason| failed(rel, reason))?;
        let entry = Entry::Script { kind, script };
        self.mount.entries.insert(rel.to_string(), entry);
        Ok(())
    }
}

impl Mount {
    fn detach(&mut self, rel: &str) -> Entries {
        let mut removed = split_subtree(&mut self.entries, rel);
        removed.extend(self.entries.remove_entry(rel));
        split_subtree(&mut self.links, rel);
        if rel != self.path {
            self.links.remove(rel);
        }
        removed
    }

    fn loops(&self, rel: &str, real: &str) -> bool {
        let mut dir = rel;
        while let Some((parent, _)) = dir.rsplit_once('/') {
            if !is_within(parent, &self.path) {
                return false;
            }
            if is_within(&self.real(parent), real) {
                return true;
            }
            dir = parent;
        }
        false
    }

    fn real(&self, rel: &str) -> String {
        let mut dir = rel;
        loop {
            if let Some(real) = self.links.get(dir) {
                return format!("{real}{}", &rel[dir.len()..]);
            }
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => return rel.to_string(),
            }
        }
    }

    fn aliases(&self, rel: &str) -> BTreeSet<String> {
        let mut found: BTreeSet<String> = self
            .links
            .iter()
            .filter(|(_, real)| is_within(rel, real))
            .map(|(link, real)| format!("{link}{}", &rel[real.len()..]))
            .collect();
        if is_within(rel, &self.path) {
            found.insert(rel.to_string());
        }
        if is_within(&self.path, rel) || is_within(&self.links[&self.path], rel) {
            found.insert(self.path.clone());
        }
        found
    }

    fn shallowest_unknown(&self, base: &Path, rel: &str) -> Option<String> {
        let mut current = self.path.clone();
        for part in rel[self.path.len()..].split('/').filter(|p| !p.is_empty()) {
            let is_nested = current != self.path && is_nested_checkout(&base.join(&current));
            if part.starts_with('.') || is_nested || self.rules.ignores(&current) {
                return None;
            }
            match self.entries.get(&current) {
                Some(Entry::Folder) => current = format!("{current}/{part}"),
                Some(Entry::Project) => return None,
                _ => break,
            }
        }
        Some(current)
    }

    fn instance_of(&self, rel: &str) -> InstancePath {
        let mut path = self.instance.clone();
        let mut parts: Vec<&str> = rel[self.path.len()..]
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let Some(last) = parts.pop() else {
            return path;
        };
        path.extend(parts.into_iter().map(String::from));
        match (self.entries.get(rel), map_file(last)) {
            (Some(Entry::Folder), _) => path.push(last.to_string()),
            (_, Mapped::Script { stem, .. }) if stem == "init" => {}
            (_, Mapped::Script { stem, .. } | Mapped::Data { stem }) => path.push(stem),
            _ => path.push(last.to_string()),
        }
        path
    }

    fn is_init(&self, rel: &str) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        rel != self.path && matches!(map_file(name), Mapped::Script { stem, .. } if stem == "init")
    }

    fn inits(&self) -> Result<BTreeMap<&str, &String>, Problem> {
        let mut found: BTreeMap<&str, &String> = BTreeMap::new();
        for (rel, entry) in &self.entries {
            if !matches!(entry, Entry::Script { .. }) || !self.is_init(rel) {
                continue;
            }
            let dir = directory(rel);
            if self.anchored && dir == self.path {
                return Err(failed(rel, "an init script cannot replace a service"));
            }
            if let Some(other) = found.insert(dir, rel) {
                return Err(ambiguous(other, rel, &self.instance_of(dir)));
            }
        }
        Ok(found)
    }

    fn is_delegated(&self, rel: &str) -> bool {
        self.entries
            .iter()
            .any(|(path, entry)| matches!(entry, Entry::Project) && is_within(rel, path))
    }

    fn has_scripts(&self, rel: &str) -> bool {
        let below = format!("{rel}/");
        self.entries
            .range(below.clone()..)
            .take_while(|(path, _)| path.starts_with(&below))
            .any(|(_, entry)| !matches!(entry, Entry::Folder))
    }

    fn placement(&self, base: &Path, rel: &str) -> Placement {
        let is_root = rel == self.path;
        let is_empty_package = is_packaged(rel) && !self.has_scripts(rel);
        if let Some(entry @ (Entry::Folder | Entry::Script { .. })) = self.entries.get(rel)
            && !(matches!(entry, Entry::Folder) && is_empty_package)
        {
            return Placement::At {
                instance: self.instance_of(rel),
                is_root,
            };
        }
        let mut dir = self.path.clone();
        for part in rel[self.path.len()..].split('/').filter(|p| !p.is_empty()) {
            dir = format!("{dir}/{part}");
            if part.starts_with('.') {
                return Placement::Skipped("hidden files are not synced".into());
            }
            if self.rules.ignores(&dir) {
                let file = self.rules.projects.last().map_or("", String::as_str);
                return Placement::Skipped(format!("excluded by globIgnorePaths in {file}"));
            }
            if is_nested_checkout(&base.join(self.real(&dir))) {
                return Placement::Skipped(format!("belongs to the worktree at {dir}"));
            }
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let real = base.join(self.real(rel));
        match map_file(name) {
            _ if real.is_dir() => Placement::Skipped("holds no scripts".into()),
            Mapped::Data { .. } if is_package_settings(rel) => {
                Placement::Skipped("a package's own settings are not synced".into())
            }
            Mapped::Script { .. } | Mapped::Data { .. } => Placement::Gone(self.instance_of(rel)),
            Mapped::Ignored if !real.exists() && !name.contains('.') => {
                Placement::Gone(self.instance_of(rel))
            }
            Mapped::Meta => Placement::Skipped("a settings file for the file next to it".into()),
            Mapped::Project { .. } => Placement::Skipped("a project file".into()),
            Mapped::Unsupported(reason) => Placement::Skipped(reason.into()),
            Mapped::Ignored => Placement::Skipped("this kind of file is not synced".into()),
        }
    }
}

fn split_subtree<T>(map: &mut BTreeMap<String, T>, rel: &str) -> BTreeMap<String, T> {
    let mut inside = map.split_off(&format!("{rel}/"));
    let mut after = inside.split_off(&format!("{rel}{}", char::from(b'/' + 1)));
    map.append(&mut after);
    inside
}

fn ambiguous(first: &str, second: &str, path: &InstancePath) -> Problem {
    Problem::new(
        Code::Ambiguous,
        format!(
            "`{first}` and `{second}` both map to {}",
            display_path(path)
        ),
    )
    .with_paths([first.to_string(), second.to_string()])
    .with_action("Rename or remove one of them.")
}

fn check_meta(rel: &str, full: &Path) -> Result<(), Problem> {
    let text = match fs::read_to_string(full) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(rel, error)),
    };
    let value: serde_json::Value =
        serde_json::from_str(&plain_json(&text)).map_err(|error| failed(rel, error))?;
    let changes_nothing = |key: &str, value: &serde_json::Value| match key {
        "ignoreUnknownInstances" | "id" => true,
        "className" => value == "Folder",
        _ => value.as_object().is_some_and(|map| map.is_empty()),
    };
    let unknown = value
        .as_object()
        .into_iter()
        .flatten()
        .find(|(key, value)| !changes_nothing(key, value));
    match unknown {
        Some((key, _)) => Err(failed(
            rel,
            format!("sets `{key}`, which is not supported yet"),
        )),
        None => Ok(()),
    }
}

fn check_name(rel: &str, name: &str) -> Result<(), Problem> {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(failed(
            rel,
            format!("names must have 1 to {MAX_NAME_CHARS} characters"),
        ));
    }
    Ok(())
}

impl Tree {
    pub fn scan(
        base: &Path,
        mapping: &Mapping,
        files: &Files,
        seen: &mut BTreeSet<String>,
    ) -> Result<Tree, Problem> {
        let mut tree = Tree {
            base: base.to_path_buf(),
            files: files.clone(),
            layout: Layout::default(),
            mounts: Vec::new(),
            deciders: BTreeSet::new(),
            is_partial: matches!(mapping, Mapping::Roots(_)),
        };
        match mapping {
            Mapping::Roots(roots) => {
                for Root { path, instance } in roots {
                    if !base.join(path).is_dir() {
                        return Err(missing_root(path));
                    }
                    tree.mount(path, instance, true, Rules::top(), seen)?;
                }
            }
            Mapping::Project(file) => {
                seen.insert(file.clone());
                let project = load_project(base, file)?;
                let rules = Rules::top().within(&project, file);
                tree.deciders.insert(file.clone());
                tree.extend(project.game()?, &rules, seen)?;
                let packages: Vec<&str> = tree
                    .mounts
                    .iter()
                    .map(|mount| mount.path.as_str())
                    .filter(|path| is_packaged(path))
                    .collect();
                let report = deps::check(base, directory(file), &packages);
                tree.layout.notes.extend(report.notes);
                seen.extend(report.files.iter().cloned());
                tree.deciders.extend(report.files);
            }
        }
        Ok(tree)
    }

    fn extend(
        &mut self,
        layout: Layout,
        rules: &Rules,
        seen: &mut BTreeSet<String>,
    ) -> Result<(), Problem> {
        seen.extend(layout.places.iter().map(|place| place.path.clone()));
        let missing = layout
            .places
            .iter()
            .find(|place| !self.base.join(&place.path).exists());
        if let Some(place) = missing {
            return Err(missing_root(&place.path));
        }
        for place in &layout.places {
            let rules = rules.clone();
            self.mount(&place.path, &place.instance, place.anchored, rules, seen)?;
        }
        self.layout.folders.extend(layout.folders);
        self.layout.notes.extend(layout.notes);
        Ok(())
    }

    fn mount(
        &mut self,
        path: &str,
        instance: &InstancePath,
        anchored: bool,
        rules: Rules,
        seen: &mut BTreeSet<String>,
    ) -> Result<(), Problem> {
        let mut mount = Mount {
            path: path.to_string(),
            instance: instance.clone(),
            anchored,
            rules,
            entries: Entries::new(),
            links: BTreeMap::new(),
        };
        let mut walk = Walk {
            base: &self.base,
            files: &self.files,
            keep_warm: false,
            seen: &mut *seen,
            mount: &mut mount,
            nested: Vec::new(),
        };
        walk.enter()?;
        let nested = walk.nested;
        self.mounts.push(mount);
        for Nested {
            file,
            instance,
            rules,
        } in nested
        {
            let layout = load_project(&self.base, &file)?.nested(instance)?;
            self.deciders.insert(file);
            self.extend(layout, &rules, seen)?;
        }
        Ok(())
    }

    pub fn refresh(
        &mut self,
        dirty: &BTreeSet<PathBuf>,
        seen: &mut BTreeSet<String>,
    ) -> Result<bool, Problem> {
        for mount in &self.mounts {
            if !self.base.join(&mount.path).exists() {
                return Err(missing_root(&mount.path));
            }
        }
        for path in dirty {
            let Some(rel) = relative(&self.base, path) else {
                continue;
            };
            if rel.ends_with(".project.json") || self.deciders.contains(&rel) {
                return Ok(false);
            }
            for mount in &mut self.mounts {
                for alias in mount.aliases(&rel) {
                    let Some(target) = mount.shallowest_unknown(&self.base, &alias) else {
                        continue;
                    };
                    let (parent, name) = target.rsplit_once('/').unwrap_or(("", &target));
                    let real = format!("{}/{name}", mount.real(parent));
                    let removed = mount.detach(&target);
                    let had_project = removed.values().any(|e| matches!(e, Entry::Project));
                    let is_root = target == mount.path;
                    let mut walk = Walk {
                        base: &self.base,
                        files: &self.files,
                        keep_warm: true,
                        seen: &mut *seen,
                        mount,
                        nested: Vec::new(),
                    };
                    if is_root {
                        walk.enter()?;
                    } else {
                        walk.visit(&target, &real)?;
                    }
                    if had_project || !walk.nested.is_empty() {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    pub fn freeze(&self) -> Result<Frozen, Problem> {
        let mut frozen = Frozen {
            base: self.base.clone(),
            files: self.files.clone(),
            sources: BTreeMap::new(),
            manifest: Manifest::default(),
            notes: self.layout.notes.clone(),
            unpopulated: Vec::new(),
        };
        let mut origins: BTreeMap<InstancePath, String> = BTreeMap::new();
        let mut claim = |path: &InstancePath, origin: &str| match origins
            .insert(path.clone(), origin.to_string())
        {
            Some(other) => Err(ambiguous(&other, origin, path)),
            None => Ok(()),
        };
        for path in &self.layout.folders {
            claim(path, "the project file")?;
            frozen.manifest.0.insert(path.clone(), Node::folder());
        }
        let mut imports: Vec<(String, &Script)> = Vec::new();
        for mount in &self.mounts {
            let inits = mount.inits()?;
            for (rel, entry) in &mount.entries {
                let (origin, entry) = match (entry, inits.get(rel.as_str())) {
                    (Entry::Project, _) => continue,
                    (Entry::Folder, Some(init)) => (*init, &mount.entries[*init]),
                    (Entry::Script { .. }, _) if mount.is_init(rel) => continue,
                    _ => (rel, entry),
                };
                let is_empty_package =
                    matches!(entry, Entry::Folder) && is_packaged(rel) && !mount.has_scripts(rel);
                if is_empty_package || (mount.anchored && *rel == mount.path) {
                    continue;
                }
                let path = mount.instance_of(rel);
                claim(&path, origin)?;
                let node = match entry {
                    Entry::Script { kind, script } => {
                        frozen.sources.insert(path.clone(), mount.real(origin));
                        if !script.imports.is_empty() {
                            imports.push((origin.clone(), script));
                        }
                        Node::script(mount.rules.class(*kind), script.digest.clone())
                    }
                    _ => Node::folder(),
                };
                frozen.manifest.0.insert(path, node);
            }
            let is_file = matches!(mount.entries.get(&mount.path), Some(Entry::Script { .. }));
            let has_scripts = is_file || mount.has_scripts(&mount.path);
            if !has_scripts {
                let inner = |other: &&Mount| {
                    other.instance.len() > mount.instance.len()
                        && other.instance.starts_with(&mount.instance)
                };
                frozen.unpopulated.push(Unpopulated {
                    path: mount.path.clone(),
                    instance: mount.instance.clone(),
                    others: self
                        .mounts
                        .iter()
                        .filter(inner)
                        .map(|m| m.instance.clone())
                        .collect(),
                });
            }
        }
        if !self.is_partial {
            check_imports(&imports, &frozen.manifest)?;
        }
        Ok(frozen)
    }

    pub fn sources(&self) -> Vec<String> {
        let paths: BTreeSet<&String> = self.mounts.iter().map(|mount| &mount.path).collect();
        paths.into_iter().cloned().collect()
    }

    pub fn placements(&self, rel: &str) -> Vec<Placement> {
        let mut found: Vec<Placement> = Vec::new();
        let mut is_delegated = false;
        for mount in &self.mounts {
            let aliases = mount.aliases(rel);
            for alias in aliases
                .iter()
                .filter(|alias| is_within(rel, &mount.real(alias)))
            {
                if mount.is_delegated(alias) {
                    is_delegated = true;
                    continue;
                }
                let placement = mount.placement(&self.base, alias);
                if !found.contains(&placement) {
                    found.push(placement);
                }
            }
        }
        if found.iter().any(|p| !matches!(p, Placement::Skipped(_))) {
            found.retain(|p| !matches!(p, Placement::Skipped(_)));
        } else if found.is_empty() && is_delegated {
            found.push(Placement::Skipped(
                "left out by the project file in its directory".into(),
            ));
        }
        found
    }

    pub fn outputs_named(&self, dir: &str, module: &str) -> Vec<InstancePath> {
        let module = match module.rsplit_once('/') {
            Some((parent, name)) => format!("{parent}/{}", index_as_init(name)),
            None => index_as_init(module),
        };
        let suffix = format!("/{module}");
        let mut found = BTreeSet::new();
        for mount in &self.mounts {
            for (rel, entry) in &mount.entries {
                let real = mount.real(rel);
                let stem = real
                    .strip_suffix(".luau")
                    .or_else(|| real.strip_suffix(".lua"))
                    .or_else(|| real.strip_suffix(".json"));
                if matches!(entry, Entry::Script { .. })
                    && (dir.is_empty() || is_within(&real, dir))
                    && !is_packaged(&real)
                    && stem.is_some_and(|stem| stem.ends_with(&suffix))
                {
                    found.insert(mount.instance_of(rel));
                }
            }
        }
        found.into_iter().collect()
    }
}

fn index_as_init(name: &str) -> String {
    match name.strip_prefix("index") {
        Some(rest) if rest.is_empty() || rest.starts_with('.') => format!("init{rest}"),
        _ => name.to_string(),
    }
}

fn check_imports(imports: &[(String, &Script)], manifest: &Manifest) -> Result<(), Problem> {
    let broken: Vec<(&String, &InstancePath)> = imports
        .iter()
        .flat_map(|(file, script)| script.imports.iter().map(move |path| (file, path)))
        .filter(|(_, path)| !manifest.0.contains_key(*path))
        .collect();
    let Some((file, path)) = broken.first() else {
        return Ok(());
    };
    Err(Problem::new(
        Code::ImportUnmapped,
        format!(
            "`{file}` was compiled to import {}, which this project does not map",
            display_path(path)
        ),
    )
    .with_paths(broken.iter().map(|(file, _)| (*file).clone()))
    .with_action(
        "Install the package or map it at that place, then rebuild. A shared package must be mapped at the same place in every project that uses its output.",
    ))
}

impl Frozen {
    pub fn empty() -> Self {
        Frozen {
            base: PathBuf::new(),
            files: Files::default(),
            sources: BTreeMap::new(),
            manifest: Manifest::default(),
            notes: Vec::new(),
            unpopulated: Vec::new(),
        }
    }

    pub fn source(&self, path: &InstancePath, expected: &Digest) -> Result<String, Problem> {
        let rel = self
            .sources
            .get(path)
            .expect("path comes from this manifest");
        let source = self.files.source(&self.base.join(rel), expected);
        source.ok_or_else(|| {
            Problem::new(
                Code::SourceChanged,
                format!("`{rel}` changed while it was being prepared"),
            )
            .with_paths([rel.clone()])
        })
    }
}

pub fn relative(base: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let parts: Option<Vec<&str>> = rel
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    Some(parts?.join("/"))
}

pub fn is_within(rel: &str, root: &str) -> bool {
    rel.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    struct Checkout {
        dir: TempDir,
        mapping: Mapping,
        files: Files,
    }

    fn write(dir: &Path, rel: &str, text: &str) -> PathBuf {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    impl Checkout {
        fn with(mapping: Mapping) -> Self {
            Checkout {
                dir: tempdir().unwrap(),
                mapping,
                files: Files::default(),
            }
        }

        fn demo() -> Self {
            Checkout::with(Mapping::Roots(vec![Root {
                path: "demo".into(),
                instance: vec!["ReplicatedStorage".into(), "RxkDemo".into()],
            }]))
        }

        fn project(tree: &str) -> Self {
            let checkout = Checkout::with(Mapping::Project("app/default.project.json".into()));
            checkout.map(tree);
            checkout
        }

        fn map(&self, tree: &str) {
            let text = format!(r#"{{"name":"app","tree":{tree}}}"#);
            self.write("app/default.project.json", &text);
        }

        fn base(&self) -> PathBuf {
            fs::canonicalize(self.dir.path()).unwrap()
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            write(&self.base(), rel, text)
        }

        fn link(&self, target: &str, link: &str) {
            let link = self.base().join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(self.base().join(target), link).unwrap();
        }

        fn scan(&self) -> Result<Tree, Problem> {
            Tree::scan(
                &self.base(),
                &self.mapping,
                &self.files,
                &mut BTreeSet::new(),
            )
        }

        fn failure(&self) -> Problem {
            self.scan().and_then(|tree| tree.freeze()).unwrap_err()
        }

        fn shown(&self) -> Vec<String> {
            shown(&self.scan().unwrap())
        }
    }

    fn shown(tree: &Tree) -> Vec<String> {
        let manifest = tree.freeze().unwrap().manifest;
        let line = |(path, node): (&InstancePath, &Node)| {
            format!("{} {}", display_path(path), node.class.name())
        };
        manifest.0.iter().map(line).collect()
    }

    fn refresh(tree: &mut Tree, dirty: impl IntoIterator<Item = PathBuf>) -> bool {
        let dirty = dirty.into_iter().collect();
        tree.refresh(&dirty, &mut BTreeSet::new()).unwrap()
    }

    #[test]
    fn maps_every_script_class_and_ignores_the_rest() {
        let checkout = Checkout::demo();
        for file in [
            "A.luau",
            "Sub/B.lua",
            "Sub/B.d.ts",
            "S.server.luau",
            "C.client.lua",
            "P.plugin.luau",
            ".hidden/C.luau",
            "notes.md",
            "Pack/init.luau",
            "Pack/Child.luau",
            "Boot/init.server.luau",
        ] {
            checkout.write(&format!("demo/{file}"), "return 1");
        }
        checkout.write("demo/nested/.git", "gitdir: elsewhere");
        checkout.write("demo/nested/D.luau", "");
        assert_eq!(
            checkout.shown(),
            [
                "ReplicatedStorage.RxkDemo.A ModuleScript",
                "ReplicatedStorage.RxkDemo.Boot Script",
                "ReplicatedStorage.RxkDemo.C LocalScript",
                "ReplicatedStorage.RxkDemo.P Script:Plugin",
                "ReplicatedStorage.RxkDemo.Pack ModuleScript",
                "ReplicatedStorage.RxkDemo.Pack.Child ModuleScript",
                "ReplicatedStorage.RxkDemo.S Script",
                "ReplicatedStorage.RxkDemo.Sub Folder",
                "ReplicatedStorage.RxkDemo.Sub.B ModuleScript",
            ]
        );
    }

    #[test]
    fn data_files_become_modules_and_packages_keep_their_data() {
        let checkout = Checkout::demo();
        checkout.write("demo/Sub/init.json", "1");
        checkout.write("demo/Items.jsonc", "{} // none");
        checkout.write("demo/w.server.toml", "");
        checkout.write("demo/node_modules/@rbxts/p/data.json", "2");
        checkout.write("demo/node_modules/@rbxts/p/package.json", "not json");
        checkout.write("demo/node_modules/@rbxts/types/package.json", "{}");
        let frozen = checkout.scan().unwrap().freeze().unwrap();
        let modules: Vec<String> = frozen
            .manifest
            .0
            .iter()
            .filter(|(_, node)| node.digest.is_some())
            .map(|(path, node)| format!("{} {}", display_path(&path[2..]), node.class.name()))
            .collect();
        assert_eq!(
            modules,
            [
                "Items ModuleScript",
                "Sub.init ModuleScript",
                "node_modules.@rbxts.p.data ModuleScript",
                "w.server ModuleScript",
            ]
        );
        let types: InstancePath = [
            "ReplicatedStorage",
            "RxkDemo",
            "node_modules",
            "@rbxts",
            "types",
        ]
        .map(String::from)
        .into();
        assert!(!frozen.manifest.0.contains_key(&types));
    }

    #[test]
    fn blocks_missing_roots_ambiguity_and_unsupported_files() {
        let checkout = Checkout::demo();
        assert_eq!(checkout.failure().code, Code::OutputMissing);
        checkout.write("demo/A.luau", "");
        for (extra, code) in [
            ("A.lua", Code::Ambiguous),
            ("A.server.luau", Code::Ambiguous),
            ("init.luau", Code::Unsupported),
            ("A.json", Code::Ambiguous),
            ("wrong.json", Code::Unsupported),
            ("data.yaml", Code::Unsupported),
            ("B.model.json", Code::Unsupported),
            ("B.meta.jsonc", Code::Unsupported),
            ("m.rbxm", Code::Unsupported),
        ] {
            let text = if extra == "A.json" { "{}" } else { "" };
            let file = checkout.write(&format!("demo/{extra}"), text);
            let problem = checkout.failure();
            assert_eq!(problem.code, code, "{extra}");
            assert!(problem.paths.contains(&format!("demo/{extra}")), "{extra}");
            fs::remove_file(file).unwrap();
        }
        checkout.write("demo/P/init.luau", "");
        checkout.write("demo/P/init.server.luau", "");
        assert_eq!(checkout.failure().code, Code::Ambiguous);
    }

    #[test]
    fn settings_files_are_accepted_only_when_they_change_nothing() {
        let checkout = Checkout::demo();
        checkout.write("demo/A.luau", "");
        checkout.write("demo/A.meta.json", r#"{"ignoreUnknownInstances":true}"#);
        assert!(checkout.scan().is_ok());
        checkout.write("demo/A.meta.json", r#"{"properties":{"Disabled":true}}"#);
        let problem = checkout.failure();
        assert_eq!(problem.code, Code::Unsupported);
        assert!(problem.message.contains("properties"));
    }

    #[test]
    fn links_must_stay_inside_the_checkout_and_cannot_loop() {
        let checkout = Checkout::demo();
        checkout.write("demo/A.luau", "");
        let outside = tempdir().unwrap();
        let secret = write(outside.path(), "secret.luau", "return 'secret'");
        let link = checkout.base().join("demo/B.luau");
        std::os::unix::fs::symlink(secret, &link).unwrap();
        assert!(checkout.failure().message.contains("outside"));
        fs::remove_file(link).unwrap();
        checkout.link("demo", "demo/Loop");
        assert!(checkout.failure().message.contains("contains it"));
        fs::remove_file(checkout.base().join("demo/Loop")).unwrap();
        checkout.link(".git", "demo/Git");
        checkout.write(".git/hooks/x.luau", "");
        assert!(checkout.failure().message.contains("outside"));
    }

    #[test]
    fn refresh_reads_only_the_changed_file() {
        let checkout = Checkout::demo();
        for i in 0..50 {
            checkout.write(&format!("demo/M{i}.luau"), "return 0");
        }
        let mut tree = checkout.scan().unwrap();
        let before = checkout.files.reads();
        let changed = checkout.write("demo/M7.luau", "return 7");
        assert!(refresh(&mut tree, [changed]));
        assert_eq!(checkout.files.reads() - before, 1);

        let frozen = tree.freeze().unwrap();
        let path: InstancePath = ["ReplicatedStorage", "RxkDemo", "M7"]
            .map(String::from)
            .to_vec();
        let expected = frozen.manifest.0[&path].digest.clone().unwrap();
        assert_eq!(frozen.source(&path, &expected).unwrap(), "return 7");
    }

    #[test]
    fn refresh_follows_creates_removals_and_swapped_directories() {
        let checkout = Checkout::demo();
        let base = checkout.base();
        checkout.write("demo/Old/A.luau", "return 1");
        let gone = checkout.write("demo/Gone.luau", "");
        let mut tree = checkout.scan().unwrap();

        fs::remove_file(&gone).unwrap();
        let deep = checkout.write("demo/New/Deep/B.luau", "");
        let init = checkout.write("demo/Old/init.server.luau", "");
        assert!(refresh(&mut tree, [gone, deep, init]));
        assert_eq!(shown(&tree), checkout.shown());
        assert!(shown(&tree).contains(&"ReplicatedStorage.RxkDemo.Old Script".into()));

        let before = tree.freeze().unwrap().manifest;
        checkout.write("staging/A.luau", "return 2");
        fs::remove_dir_all(base.join("demo/Old")).unwrap();
        fs::rename(base.join("staging"), base.join("demo/Old")).unwrap();
        assert!(refresh(&mut tree, [base.join("demo/Old")]));
        assert_ne!(tree.freeze().unwrap().manifest, before);
        assert_eq!(shown(&tree), checkout.shown());

        fs::remove_dir_all(base.join("demo")).unwrap();
        let error = tree.refresh(&BTreeSet::new(), &mut BTreeSet::new());
        assert_eq!(error.unwrap_err().code, Code::OutputMissing);
    }

    #[test]
    fn a_source_that_changed_after_freezing_is_rejected() {
        let checkout = Checkout::demo();
        checkout.write("demo/A.luau", "return 1");
        let frozen = checkout.scan().unwrap().freeze().unwrap();
        checkout.write("demo/A.luau", "return 2");
        let (path, node) = frozen.manifest.0.first_key_value().unwrap();
        let error = frozen.source(path, node.digest.as_ref().unwrap());
        assert_eq!(error.unwrap_err().code, Code::SourceChanged);
    }

    const PLACE: &str = r#"{
        "$className": "DataModel",
        "ReplicatedStorage": {
            "rbxts_include": {
                "$path": "include",
                "node_modules": { "$className": "Folder", "@rbxts": { "$path": "node_modules/@rbxts" } }
            },
            "Combat": { "$path": "../packages/combat/out" }
        },
        "ServerScriptService": { "Main": { "$path": "out/main.server.luau" } },
        "StarterPlayer": { "StarterPlayerScripts": { "$path": "out/client" } }
    }"#;

    fn place() -> Checkout {
        let checkout = Checkout::project(PLACE);
        checkout.write("app/include/RuntimeLib.lua", "return {}");
        checkout.write("app/out/main.server.luau", "");
        checkout.write("app/out/client/Hud.client.luau", "");
        checkout.write("packages/combat/out/Damage.luau", "return 1");
        checkout.write("app/node_modules/.pnpm/services/init.lua", "return {}");
        checkout.write("app/node_modules/.pnpm/services/package.json", "{}");
        checkout.write("app/node_modules/@rbxts/types/index.d.ts", "");
        checkout.write("app/node_modules/left-pad/index.lua", "");
        checkout.link(
            "app/node_modules/.pnpm/services",
            "app/node_modules/@rbxts/services",
        );
        checkout
    }

    #[test]
    fn a_project_maps_packages_links_and_single_files() {
        let checkout = place();
        assert_eq!(
            checkout.shown(),
            [
                "ReplicatedStorage.Combat Folder",
                "ReplicatedStorage.Combat.Damage ModuleScript",
                "ReplicatedStorage.rbxts_include Folder",
                "ReplicatedStorage.rbxts_include.RuntimeLib ModuleScript",
                "ReplicatedStorage.rbxts_include.node_modules Folder",
                "ReplicatedStorage.rbxts_include.node_modules.@rbxts Folder",
                "ReplicatedStorage.rbxts_include.node_modules.@rbxts.services ModuleScript",
                "ServerScriptService.Main Script",
                "StarterPlayer.StarterPlayerScripts.Hud LocalScript",
            ]
        );
    }

    #[test]
    fn a_change_behind_a_link_or_in_a_shared_package_is_followed() {
        let checkout = place();
        let mut tree = checkout.scan().unwrap();
        let real = checkout.write("app/node_modules/.pnpm/services/init.lua", "return 2");
        let extra = checkout.write("app/node_modules/.pnpm/services/Extra.lua", "");
        let shared = checkout.write("packages/combat/out/Damage.luau", "return 2");
        assert!(refresh(&mut tree, [real, extra, shared]));
        let expected = checkout.scan().unwrap().freeze().unwrap().manifest;
        assert_eq!(tree.freeze().unwrap().manifest, expected);
        assert!(
            shown(&tree)
                .iter()
                .any(|line| line.contains("services.Extra"))
        );
    }

    #[test]
    fn a_changed_project_needs_a_full_scan() {
        let checkout = place();
        let mut tree = checkout.scan().unwrap();
        let file = checkout.base().join("app/default.project.json");
        assert!(!refresh(&mut tree, [file]));
    }

    #[test]
    fn nested_projects_replace_their_directory() {
        let checkout =
            Checkout::project(r#"{ "ReplicatedStorage": { "Lib": { "$path": "lib" } } }"#);
        checkout.write("app/lib/A.luau", "");
        checkout.write("app/lib/pack/README.luau", "");
        checkout.write("app/lib/pack/src/init.luau", "");
        let nested = r#"{"name":"Pack","tree":{"$path":"src"}}"#;
        checkout.write("app/lib/pack/default.project.json", nested);
        assert_eq!(
            checkout.shown(),
            [
                "ReplicatedStorage.Lib Folder",
                "ReplicatedStorage.Lib.A ModuleScript",
                "ReplicatedStorage.Lib.Pack ModuleScript",
            ]
        );
        let tree = checkout.scan().unwrap();
        assert_eq!(
            tree.placements("app/lib/pack/src/init.luau"),
            [Placement::At {
                instance: ["ReplicatedStorage", "Lib", "Pack"]
                    .map(String::from)
                    .to_vec(),
                is_root: false,
            }]
        );
        let left_out = tree.placements("app/lib/pack/README.luau");
        assert!(
            matches!(&left_out[..], [Placement::Skipped(reason)] if reason.contains("project"))
        );

        let looping = r#"{"name":"Pack","tree":{"$path":"../../lib"}}"#;
        checkout.write("app/lib/pack/default.project.json", looping);
        assert!(checkout.failure().message.contains("includes itself"));
    }

    #[test]
    fn excludes_and_run_contexts_come_from_the_project() {
        let checkout = place();
        let text = format!(
            r#"{{"name":"app","emitLegacyScripts":false,"globIgnorePaths":["**/*.spec.luau"],"tree":{PLACE}}}"#
        );
        checkout.write("app/default.project.json", &text);
        checkout.write("app/out/client/Hud.spec.luau", "");
        let shown = checkout.shown();
        assert!(shown.contains(&"ServerScriptService.Main Script:Server".into()));
        assert!(shown.contains(&"StarterPlayer.StarterPlayerScripts.Hud Script:Client".into()));
        assert!(!shown.iter().any(|line| line.contains("spec")));
        let placement = checkout
            .scan()
            .unwrap()
            .placements("app/out/client/Hud.spec.luau");
        assert!(
            matches!(&placement[..], [Placement::Skipped(why)] if why.contains("globIgnorePaths"))
        );
    }

    #[test]
    fn an_import_that_the_project_does_not_map_is_an_error() {
        let checkout = place();
        let source = r#"local s = TS.import(script, game:GetService("ReplicatedStorage"), "rbxts_include", "node_modules", "@rbxts", "services")"#;
        checkout.write("packages/combat/out/Damage.luau", source);
        assert!(checkout.scan().unwrap().freeze().is_ok());
        let source = source.replace("services", "gone");
        checkout.write("packages/combat/out/Damage.luau", &source);
        let problem = checkout.failure();
        assert_eq!(problem.code, Code::ImportUnmapped);
        assert_eq!(problem.paths, ["packages/combat/out/Damage.luau"]);
    }

    #[test]
    fn a_directory_without_scripts_is_reported() {
        let checkout = place();
        fs::remove_file(checkout.base().join("app/out/client/Hud.client.luau")).unwrap();
        let frozen = checkout.scan().unwrap().freeze().unwrap();
        let empty: Vec<&str> = frozen.unpopulated.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(empty, ["app/out/client"]);
    }
}
