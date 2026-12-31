use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::manifest::{Digest, InstancePath, canonical_source, digest};

const COARSE_CLOCK: Duration = Duration::from_secs(2);
const FINE_CLOCK: Duration = Duration::from_millis(10);
const MAX_WARM_CHARS: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub digest: Digest,
    pub imports: Arc<[InstancePath]>,
}

#[derive(Clone, Debug)]
pub struct Loaded {
    pub raw: Digest,
    pub script: Option<Result<Script, String>>,
}

#[derive(Clone, Debug)]
struct Known {
    stamp: Stamp,
    read_at: SystemTime,
    loaded: Loaded,
}

#[derive(Debug, Default)]
struct Inner {
    known: HashMap<PathBuf, Known>,
    warm: VecDeque<(Digest, Arc<str>)>,
    warm_chars: usize,
    reads: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Files(Arc<Mutex<Inner>>);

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

impl Known {
    fn still_holds(&self, current: &Stamp) -> bool {
        let fraction = current
            .modified
            .duration_since(UNIX_EPOCH)
            .map_or(0, |age| age.subsec_nanos());
        let clock = if fraction == 0 {
            COARSE_CLOCK
        } else {
            FINE_CLOCK
        };
        self.stamp == *current && current.modified + clock < self.read_at
    }
}

impl Files {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn reads(&self) -> usize {
        self.lock().reads
    }

    pub fn load(&self, path: &Path, keep_warm: bool) -> std::io::Result<Option<Loaded>> {
        let missing = |error: std::io::Error| match error.kind() {
            ErrorKind::NotFound => {
                self.lock().known.remove(path);
                Ok(None)
            }
            _ => Err(error),
        };
        let stamp = match fs::metadata(path).and_then(|meta| stamp(&meta)) {
            Ok(stamp) => stamp,
            Err(error) => return missing(error),
        };
        if let Some(known) = self.lock().known.get(path)
            && known.still_holds(&stamp)
        {
            return Ok(Some(known.loaded.clone()));
        }
        let read_at = SystemTime::now();
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => return missing(error),
        };
        let raw = digest(&bytes);
        let is_script = path
            .extension()
            .is_some_and(|extension| extension == "luau" || extension == "lua");
        let mut warm: Option<(Digest, Arc<str>)> = None;
        let script = is_script.then(|| {
            let source = canonical_source(bytes)?;
            let script = Script {
                digest: digest(source.as_bytes()),
                imports: imports(&source).into(),
            };
            warm = keep_warm.then(|| (script.digest.clone(), Arc::from(source)));
            Ok(script)
        });
        let loaded = Loaded { raw, script };
        let mut inner = self.lock();
        inner.reads += 1;
        if let Some((digest, source)) = warm {
            inner.warm_chars += source.len();
            inner.warm.push_back((digest, source));
            while inner.warm_chars > MAX_WARM_CHARS {
                let dropped = inner.warm.pop_front();
                inner.warm_chars -= dropped.map_or(0, |(_, source)| source.len());
            }
        }
        let known = Known {
            stamp,
            read_at,
            loaded: loaded.clone(),
        };
        inner.known.insert(path.to_path_buf(), known);
        Ok(Some(loaded))
    }

    pub fn source(&self, path: &Path, expected: &Digest) -> Option<String> {
        let warm = self.lock();
        if let Some((_, source)) = warm.warm.iter().rev().find(|(d, _)| d == expected) {
            return Some(source.to_string());
        }
        drop(warm);
        let source = canonical_source(fs::read(path).ok()?).ok()?;
        self.lock().reads += 1;
        (digest(source.as_bytes()) == *expected).then_some(source)
    }
}

fn imports(source: &str) -> Vec<InstancePath> {
    let mut found = Vec::new();
    for start in ["TS.import(script, ", "local TS = require("] {
        for (at, _) in source.match_indices(start) {
            let Some(mut rest) = source[at + start.len()..].strip_prefix("game:GetService(") else {
                continue;
            };
            let mut path = InstancePath::new();
            while let Some((name, after)) = quoted(rest) {
                path.push(name.to_string());
                let next = after
                    .strip_prefix(", ")
                    .or_else(|| after.strip_prefix("):WaitForChild("))
                    .or_else(|| after.strip_prefix("), "));
                match next {
                    Some(next) => rest = next,
                    None => break,
                }
            }
            if path.len() > 1 {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn quoted(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix('"')?.split_once('"')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_absolute_imports_that_roblox_ts_writes() {
        let source = r#"-- Compiled with roblox-ts v3.0.0
local TS = require(game:GetService("ReplicatedStorage"):WaitForChild("rbxts_include"):WaitForChild("RuntimeLib"))
local Players = TS.import(script, game:GetService("ReplicatedStorage"), "rbxts_include", "node_modules", "@rbxts", "services").Players
local near = TS.import(script, script.Parent, "Near")
local text = "game:GetService(\"Nope\")"
local value = TS.import(script, game:GetService("ReplicatedStorage"), "Combat").value
"#;
        let found: Vec<String> = imports(source).iter().map(|p| p.join(".")).collect();
        assert_eq!(
            found,
            [
                "ReplicatedStorage.Combat",
                "ReplicatedStorage.rbxts_include.RuntimeLib",
                "ReplicatedStorage.rbxts_include.node_modules.@rbxts.services",
            ]
        );
    }

    #[test]
    fn an_unchanged_file_is_read_once_and_a_quick_second_write_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("A.luau");
        let files = Files::default();
        fs::write(&path, "return 1").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let first = files.load(&path, true).unwrap().unwrap();
        assert_eq!(files.load(&path, true).unwrap().unwrap().raw, first.raw);
        assert_eq!(files.reads(), 1);
        for value in 2..30 {
            let text = format!("return {}", value % 10);
            fs::write(&path, &text).unwrap();
            let loaded = files.load(&path, true).unwrap().unwrap();
            assert_eq!(loaded.raw, digest(text.as_bytes()));
            let script = loaded.script.unwrap().unwrap();
            assert_eq!(files.source(&path, &script.digest).unwrap(), text);
        }
    }
}
