use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use notify::event::{AccessKind, EventKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

use crate::protocol::{Code, Problem};

const MAX_DIRTY_PATHS: usize = 4096;

#[derive(Debug, Default)]
pub struct Dirty {
    pub paths: BTreeSet<PathBuf>,
    pub rescan: bool,
}

impl Dirty {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.rescan
    }

    fn record(&mut self, event: notify::Result<notify::Event>) {
        match event {
            Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
            Ok(event) => {
                self.rescan |= event.need_rescan() || event.paths.is_empty();
                self.paths.extend(event.paths);
            }
            Err(_) => self.rescan = true,
        }
        if self.paths.len() > MAX_DIRTY_PATHS {
            self.rescan = true;
        }
        if self.rescan {
            self.paths.clear();
        }
    }
}

pub struct Watch {
    _watcher: RecommendedWatcher,
    dirty: Arc<Mutex<Dirty>>,
}

impl Watch {
    pub fn start(base: &Path, paths: &[String], wake: Arc<Notify>) -> Result<Watch, Problem> {
        let dirty = Arc::new(Mutex::new(Dirty::default()));
        let shared = dirty.clone();
        let interesting: Vec<PathBuf> = paths.iter().map(|path| base.join(path)).collect();
        let (watched, ancestors) = watch_list(base, &interesting);
        let mut watcher = notify::recommended_watcher(move |event| {
            let mut dirty = shared.lock().unwrap_or_else(PoisonError::into_inner);
            dirty.record(relevant(event, &interesting));
            if !dirty.is_empty() {
                wake.notify_one();
            }
        })
        .map_err(|error| failed(base, error))?;
        let mut batch = watcher.paths_mut();
        for (path, mode) in watched
            .iter()
            .map(|path| (path, RecursiveMode::Recursive))
            .chain(ancestors.iter().map(|p| (p, RecursiveMode::NonRecursive)))
        {
            batch.add(path, mode).map_err(|error| failed(path, error))?;
        }
        batch.commit().map_err(|error| failed(base, error))?;
        Ok(Watch {
            _watcher: watcher,
            dirty,
        })
    }

    pub fn take(&self) -> Dirty {
        std::mem::take(&mut self.dirty.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn is_quiet(&self) -> bool {
        self.dirty
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }
}

// macOS reports a deleted directory only on its ancestors, and notify drops events above a watched path.
fn watch_list(base: &Path, interesting: &[PathBuf]) -> (Vec<PathBuf>, BTreeSet<PathBuf>) {
    let directories = interesting.iter().filter(|path| path.is_dir());
    let ancestors = interesting
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|path| path.starts_with(base) && path.is_dir())
        .map(Path::to_path_buf)
        .collect();
    (directories.cloned().collect(), ancestors)
}

fn relevant(
    event: notify::Result<notify::Event>,
    interesting: &[PathBuf],
) -> notify::Result<notify::Event> {
    let mut event = event?;
    let had_paths = !event.paths.is_empty();
    event.paths.retain(|path| {
        interesting
            .iter()
            .any(|target| path.starts_with(target) || target.starts_with(path))
    });
    if had_paths && event.paths.is_empty() && !event.need_rescan() {
        event.kind = EventKind::Access(AccessKind::Any);
    }
    Ok(event)
}

fn failed(path: &Path, error: notify::Error) -> Problem {
    Problem::new(
        Code::Storage,
        format!("cannot watch {}: {error}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{Flag, ModifyKind};

    #[test]
    fn only_the_watched_paths_and_their_ancestors_are_relevant() {
        let interesting = [
            PathBuf::from("/repo/src"),
            PathBuf::from("/repo/tsconfig.json"),
        ];
        let recorded = |path: &str| {
            let mut dirty = Dirty::default();
            let event =
                notify::Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path.into());
            dirty.record(relevant(Ok(event), &interesting));
            !dirty.is_empty()
        };
        assert!(recorded("/repo/src/a/b.ts"));
        assert!(recorded("/repo/tsconfig.json"));
        assert!(recorded("/repo"));
        assert!(!recorded("/repo/README.md"));
        assert!(!recorded("/repo/src2/a.ts"));
    }

    #[test]
    fn overflow_becomes_a_rescan_and_reads_are_ignored() {
        let mut dirty = Dirty::default();
        dirty.record(Ok(
            notify::Event::new(EventKind::Access(AccessKind::Read)).add_path("/a".into())
        ));
        assert!(dirty.is_empty());

        let modify = EventKind::Modify(ModifyKind::Any);
        dirty.record(Ok(notify::Event::new(modify).add_path("/a".into())));
        dirty.record(Ok(notify::Event::new(modify).add_path("/a".into())));
        assert_eq!(dirty.paths.len(), 1);

        dirty.record(Ok(
            notify::Event::new(EventKind::Other).set_flag(Flag::Rescan)
        ));
        assert!(dirty.rescan && dirty.paths.is_empty());

        let mut flooded = Dirty::default();
        for i in 0..=MAX_DIRTY_PATHS {
            flooded.record(Ok(
                notify::Event::new(modify).add_path(format!("/{i}").into())
            ));
        }
        assert!(flooded.rescan);
    }
}
