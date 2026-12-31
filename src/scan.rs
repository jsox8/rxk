use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::Root;
use crate::manifest::{
    Digest, InstancePath, MAX_NAME_CHARS, Manifest, Node, canonical_source, digest, display_path,
};
use crate::protocol::{Code, Problem};

const TIMESTAMP_GRANULARITY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    inode: u64,
}

#[derive(Clone, Debug)]
enum Entry {
    Folder,
    Module {
        digest: Digest,
        stamp: Stamp,
        read_at: SystemTime,
    },
}

type Entries = BTreeMap<String, Entry>;

#[derive(Clone, Debug)]
pub struct Tree {
    base: PathBuf,
    roots: Vec<Root>,
    entries: Entries,
    warm_sources: HashMap<String, String>,
    keep_sources: bool,
    pub files_read: usize,
}

#[derive(Clone, Debug)]
pub struct Frozen {
    base: PathBuf,
    pub manifest: Manifest,
    files: BTreeMap<InstancePath, String>,
    warm_sources: HashMap<String, String>,
}

enum Mapped {
    Module(String),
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
        if stem == "init" || stem.starts_with("init.") {
            return Mapped::Unsupported("init scripts are not supported yet");
        }
        if [".server", ".client", ".plugin"]
            .iter()
            .any(|suffix| stem.ends_with(suffix))
        {
            return Mapped::Unsupported("only ModuleScripts are supported yet");
        }
        return Mapped::Module(stem.to_string());
    }
    let extension = lower.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension {
        "json" | "toml" | "yaml" | "yml" | "csv" | "txt" | "rbxm" | "rbxmx" => {
            Mapped::Unsupported("this file type is not supported yet")
        }
        _ => Mapped::Ignored,
    }
}

fn is_nested_checkout(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

fn stamp(meta: &fs::Metadata) -> std::io::Result<Stamp> {
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(not(unix))]
    let inode = 0;
    Ok(Stamp {
        len: meta.len(),
        modified: meta.modified()?,
        inode,
    })
}

fn failed(path: &str, reason: impl std::fmt::Display) -> Problem {
    Problem::new(Code::Unsupported, format!("{path}: {reason}")).with_paths([path.to_string()])
}

pub fn missing_root(path: &str) -> Problem {
    Problem::new(
        Code::OutputMissing,
        format!("managed directory `{path}` does not exist"),
    )
    .with_paths([path.to_string()])
    .with_action("Restore the directory or finish the build; Studio keeps its last good state.")
}

impl Tree {
    pub fn scan(base: &Path, roots: &[Root], previous: Option<&Tree>) -> Result<Tree, Problem> {
        let mut tree = Tree {
            base: base.to_path_buf(),
            roots: roots.to_vec(),
            entries: Entries::new(),
            warm_sources: HashMap::new(),
            keep_sources: false,
            files_read: 0,
        };
        let known = previous.map(|tree| &tree.entries);
        for root in roots {
            check_root(base, root)?;
            tree.walk(&root.path, known)?;
        }
        Ok(tree)
    }

    pub fn refresh(&mut self, dirty: &BTreeSet<PathBuf>) -> Result<(), Problem> {
        self.keep_sources = true;
        for root in &self.roots {
            check_root(&self.base, root)?;
        }
        for path in dirty {
            let Some(rel) = relative(&self.base, path) else {
                continue;
            };
            if let Some(target) = self.shallowest_unknown(&rel) {
                let known = self.detach(&target);
                self.visit(&target, Some(&known))?;
            }
        }
        Ok(())
    }

    pub fn freeze(&mut self) -> Result<Frozen, Problem> {
        let mut frozen = Frozen {
            base: self.base.clone(),
            manifest: Manifest::default(),
            files: BTreeMap::new(),
            warm_sources: std::mem::take(&mut self.warm_sources),
        };
        for (rel, entry) in &self.entries {
            let Some(path) = self.instance_path(rel, entry) else {
                continue;
            };
            if let Some(other) = frozen.files.insert(path.clone(), rel.clone()) {
                return Err(Problem::new(
                    Code::Ambiguous,
                    format!("`{other}` and `{rel}` both map to {}", display_path(&path)),
                )
                .with_paths([other, rel.clone()])
                .with_action("Rename or remove one of them."));
            }
            let node = match entry {
                Entry::Folder => Node::folder(),
                Entry::Module { digest, .. } => Node::module(digest.clone()),
            };
            frozen.manifest.0.insert(path, node);
        }
        Ok(frozen)
    }

    fn shallowest_unknown(&self, rel: &str) -> Option<String> {
        let root = self.roots.iter().find(|root| is_within(rel, &root.path))?;
        let mut current = root.path.clone();
        for part in rel[root.path.len()..].split('/').filter(|p| !p.is_empty()) {
            let dir = self.base.join(&current);
            if part.starts_with('.') || (current != root.path && is_nested_checkout(&dir)) {
                return None;
            }
            if !matches!(self.entries.get(&current), Some(Entry::Folder)) {
                break;
            }
            current = format!("{current}/{part}");
        }
        Some(current)
    }

    fn detach(&mut self, rel: &str) -> Entries {
        let prefix = format!("{rel}/");
        let mut removed = self.entries.split_off(&prefix);
        let past_children = format!("{rel}{}", char::from(b'/' + 1));
        let mut after = removed.split_off(&past_children);
        self.entries.append(&mut after);
        removed.extend(self.entries.remove_entry(rel));
        self.warm_sources.remove(rel);
        removed
    }

    fn walk(&mut self, rel: &str, known: Option<&Entries>) -> Result<(), Problem> {
        let listing = match fs::read_dir(self.base.join(rel)) {
            Ok(listing) => listing,
            Err(error) if error.kind() == ErrorKind::NotFound => return self.vanished(rel),
            Err(error) => return Err(failed(rel, error)),
        };
        self.entries.insert(rel.to_string(), Entry::Folder);
        for item in listing {
            let name = item.map_err(|error| failed(rel, error))?.file_name();
            let Some(name) = name.to_str() else {
                return Err(failed(rel, format!("{name:?} is not a valid UTF-8 name")));
            };
            self.visit(&format!("{rel}/{name}"), known)?;
        }
        Ok(())
    }

    fn vanished(&mut self, rel: &str) -> Result<(), Problem> {
        if self.roots.iter().any(|root| root.path == rel) {
            return Err(missing_root(rel));
        }
        self.detach(rel);
        Ok(())
    }

    fn visit(&mut self, rel: &str, known: Option<&Entries>) -> Result<(), Problem> {
        if self.roots.iter().any(|root| root.path == rel) {
            return self.walk(rel, known);
        }
        let full = self.base.join(rel);
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if name.starts_with('.') {
            return Ok(());
        }
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return self.vanished(rel),
            Err(error) => return Err(failed(rel, error)),
        };
        if meta.is_symlink() {
            return match map_file(name) {
                Mapped::Ignored if !full.is_dir() => Ok(()),
                _ => Err(failed(rel, "symbolic links are not followed")),
            };
        }
        if meta.is_dir() {
            if is_nested_checkout(&full) {
                return Ok(());
            }
            if name == "node_modules" {
                return Err(failed(rel, "node_modules is not a supported mapping yet"));
            }
            check_name(rel, name)?;
            return self.walk(rel, known);
        }
        match map_file(name) {
            Mapped::Ignored => Ok(()),
            Mapped::Unsupported(reason) => Err(failed(rel, reason)),
            Mapped::Module(stem) => {
                check_name(rel, &stem)?;
                self.read_module(rel, &full, &meta, known)
            }
        }
    }

    fn read_module(
        &mut self,
        rel: &str,
        full: &Path,
        meta: &fs::Metadata,
        known: Option<&Entries>,
    ) -> Result<(), Problem> {
        let stamp = stamp(meta).map_err(|error| failed(rel, error))?;
        if let Some(entry) = known.and_then(|entries| entries.get(rel))
            && entry.is_unchanged(&stamp)
        {
            self.entries.insert(rel.to_string(), entry.clone());
            return Ok(());
        }
        let read_at = SystemTime::now();
        let bytes = match fs::read(full) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed(rel, error)),
        };
        self.files_read += 1;
        let source = canonical_source(bytes).map_err(|reason| failed(rel, reason))?;
        let entry = Entry::Module {
            digest: digest(source.as_bytes()),
            stamp,
            read_at,
        };
        self.entries.insert(rel.to_string(), entry);
        if self.keep_sources {
            self.warm_sources.insert(rel.to_string(), source);
        }
        Ok(())
    }

    fn instance_path(&self, rel: &str, entry: &Entry) -> Option<InstancePath> {
        let root = self.roots.iter().find(|root| is_within(rel, &root.path))?;
        let mut parts: Vec<&str> = rel[root.path.len()..]
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let last = parts.pop()?;
        let name = match (entry, map_file(last)) {
            (Entry::Module { .. }, Mapped::Module(stem)) => stem,
            _ => last.to_string(),
        };
        let mut path = root.instance.clone();
        path.extend(parts.into_iter().map(String::from));
        path.push(name);
        Some(path)
    }
}

impl Entry {
    fn is_unchanged(&self, current: &Stamp) -> bool {
        match self {
            Entry::Folder => false,
            Entry::Module { stamp, read_at, .. } => {
                stamp == current && stamp.modified + TIMESTAMP_GRANULARITY < *read_at
            }
        }
    }
}

impl Frozen {
    pub fn empty() -> Self {
        Frozen {
            base: PathBuf::new(),
            manifest: Manifest::default(),
            files: BTreeMap::new(),
            warm_sources: HashMap::new(),
        }
    }

    pub fn source(&self, path: &InstancePath, expected: &Digest) -> Result<String, Problem> {
        let rel = self.files.get(path).expect("path comes from this manifest");
        if let Some(source) = self.warm_sources.get(rel)
            && digest(source.as_bytes()) == *expected
        {
            return Ok(source.clone());
        }
        let bytes = fs::read(self.base.join(rel)).map_err(|_| changed_underfoot(rel))?;
        let source = canonical_source(bytes).map_err(|_| changed_underfoot(rel))?;
        if digest(source.as_bytes()) != *expected {
            return Err(changed_underfoot(rel));
        }
        Ok(source)
    }
}

fn changed_underfoot(rel: &str) -> Problem {
    Problem::new(
        Code::SourceChanged,
        format!("`{rel}` changed while it was being prepared"),
    )
    .with_paths([rel.to_string()])
}

pub fn check_root(base: &Path, root: &Root) -> Result<(), Problem> {
    let mut dir = base.to_path_buf();
    for part in root.path.split('/') {
        dir.push(part);
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(failed(&root.path, "must be a real directory, not a link")),
            Err(_) => return Err(missing_root(&root.path)),
        }
    }
    Ok(())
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

fn check_name(rel: &str, name: &str) -> Result<(), Problem> {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(failed(
            rel,
            format!("instance names must be 1 to {MAX_NAME_CHARS} characters"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn roots() -> Vec<Root> {
        vec![Root {
            path: "demo".into(),
            instance: vec!["ReplicatedStorage".into(), "RxkDemo".into()],
        }]
    }

    fn write(dir: &Path, rel: &str, text: &str) -> PathBuf {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn names(tree: &mut Tree) -> Vec<String> {
        let manifest = tree.freeze().unwrap().manifest;
        manifest.0.keys().map(|p| p[2..].join("/")).collect()
    }

    #[test]
    fn maps_folders_and_modules_and_ignores_the_rest() {
        let dir = tempdir().unwrap();
        write(dir.path(), "demo/A.luau", "return 1");
        write(dir.path(), "demo/Sub/B.lua", "return 2");
        write(dir.path(), "demo/Sub/B.d.ts", "");
        write(dir.path(), "demo/.hidden/C.luau", "");
        write(dir.path(), "demo/nested/.git", "gitdir: elsewhere");
        write(dir.path(), "demo/nested/D.luau", "");
        write(dir.path(), "demo/notes.md", "");
        let mut tree = Tree::scan(dir.path(), &roots(), None).unwrap();
        assert_eq!(names(&mut tree), ["A", "Sub", "Sub/B"]);
    }

    #[test]
    fn blocks_missing_roots_ambiguity_and_unsupported_files() {
        let dir = tempdir().unwrap();
        let missing = Tree::scan(dir.path(), &roots(), None).unwrap_err();
        assert_eq!(missing.code, Code::OutputMissing);

        write(dir.path(), "demo/A.luau", "");
        let extra = write(dir.path(), "demo/A.lua", "");
        let mut tree = Tree::scan(dir.path(), &roots(), None).unwrap();
        assert_eq!(tree.freeze().unwrap_err().code, Code::Ambiguous);
        fs::remove_file(extra).unwrap();

        for name in ["X.server.luau", "init.luau", "data.json", "m.rbxm"] {
            let file = write(dir.path(), &format!("demo/{name}"), "");
            let error = Tree::scan(dir.path(), &roots(), None).unwrap_err();
            assert_eq!(error.code, Code::Unsupported, "{name}");
            assert_eq!(error.paths, [format!("demo/{name}")]);
            fs::remove_file(file).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape_the_managed_root() {
        let dir = tempdir().unwrap();
        let secret = write(dir.path(), "secret.luau", "return 'secret'");
        write(dir.path(), "demo/A.luau", "");
        std::os::unix::fs::symlink(secret, dir.path().join("demo/B.luau")).unwrap();
        assert!(Tree::scan(dir.path(), &roots(), None).is_err());
    }

    #[test]
    fn refresh_reads_only_the_changed_file() {
        let dir = tempdir().unwrap();
        for i in 0..50 {
            write(dir.path(), &format!("demo/M{i}.luau"), "return 0");
        }
        let mut tree = Tree::scan(dir.path(), &roots(), None).unwrap();
        let before = tree.files_read;
        let changed = write(dir.path(), "demo/M7.luau", "return 7");
        tree.refresh(&BTreeSet::from([changed])).unwrap();
        assert_eq!(tree.files_read - before, 1);

        let frozen = tree.freeze().unwrap();
        let path: InstancePath = ["ReplicatedStorage", "RxkDemo", "M7"]
            .map(String::from)
            .to_vec();
        let expected = frozen.manifest.0[&path].digest.clone().unwrap();
        assert_eq!(frozen.source(&path, &expected).unwrap(), "return 7");
    }

    #[test]
    fn refresh_follows_creates_removals_and_swapped_directories() {
        let dir = tempdir().unwrap();
        write(dir.path(), "demo/Old/A.luau", "return 1");
        let gone = write(dir.path(), "demo/Gone.luau", "");
        let mut tree = Tree::scan(dir.path(), &roots(), None).unwrap();

        fs::remove_file(&gone).unwrap();
        let deep = write(dir.path(), "demo/New/Deep/B.luau", "");
        tree.refresh(&BTreeSet::from([gone, deep])).unwrap();
        assert_eq!(
            names(&mut tree),
            ["New", "New/Deep", "New/Deep/B", "Old", "Old/A"]
        );

        let before = tree.freeze().unwrap().manifest;
        write(dir.path(), "staging/A.luau", "return 2");
        fs::remove_dir_all(dir.path().join("demo/Old")).unwrap();
        fs::rename(dir.path().join("staging"), dir.path().join("demo/Old")).unwrap();
        tree.refresh(&BTreeSet::from([dir.path().join("demo/Old")]))
            .unwrap();
        assert_ne!(tree.freeze().unwrap().manifest, before);

        fs::remove_dir_all(dir.path().join("demo")).unwrap();
        let error = tree.refresh(&BTreeSet::new()).unwrap_err();
        assert_eq!(error.code, Code::OutputMissing);
    }

    #[test]
    fn a_source_that_changed_after_freezing_is_rejected() {
        let dir = tempdir().unwrap();
        let file = write(dir.path(), "demo/A.luau", "return 1");
        let mut tree = Tree::scan(dir.path(), &roots(), None).unwrap();
        let frozen = tree.freeze().unwrap();
        fs::write(file, "return 2").unwrap();
        let (path, node) = frozen.manifest.0.first_key_value().unwrap();
        let error = frozen
            .source(path, node.digest.as_ref().unwrap())
            .unwrap_err();
        assert_eq!(error.code, Code::SourceChanged);
    }
}
