use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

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

#[derive(Default)]
struct Interest {
    paths: Vec<PathBuf>,
    dirty: Dirty,
}

struct Subscriber {
    interest: Mutex<Interest>,
    wake: Arc<Notify>,
}

#[derive(Default)]
struct Streams {
    watchers: Vec<RecommendedWatcher>,
    recursive: BTreeSet<PathBuf>,
    single: BTreeSet<PathBuf>,
}

struct Hub {
    base: PathBuf,
    subscribers: Arc<Mutex<Vec<Weak<Subscriber>>>>,
    streams: Mutex<Streams>,
}

#[derive(Clone, Default)]
pub struct Watchers(Arc<Mutex<BTreeMap<PathBuf, Weak<Hub>>>>);

pub struct Watch {
    hub: Arc<Hub>,
    subscriber: Arc<Subscriber>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watchers {
    pub fn open(&self, base: &Path, paths: &[String], wake: Arc<Notify>) -> Result<Watch, Problem> {
        let mut hubs = lock(&self.0);
        hubs.retain(|_, hub| hub.strong_count() > 0);
        let hub = hubs.get(base).and_then(Weak::upgrade).unwrap_or_else(|| {
            let hub = Arc::new(Hub {
                base: base.to_path_buf(),
                subscribers: Arc::default(),
                streams: Mutex::default(),
            });
            hubs.insert(base.to_path_buf(), Arc::downgrade(&hub));
            hub
        });
        drop(hubs);
        let subscriber = Arc::new(Subscriber {
            interest: Mutex::default(),
            wake,
        });
        lock(&hub.subscribers).push(Arc::downgrade(&subscriber));
        let watch = Watch { hub, subscriber };
        watch.extend(paths)?;
        Ok(watch)
    }

    pub fn forget(&self, base: &Path) {
        lock(&self.0).remove(base);
    }
}

impl Hub {
    fn cover(&self, interesting: &[PathBuf]) -> Result<(), Problem> {
        let mut streams = lock(&self.streams);
        let (directories, ancestors) = watch_list(&self.base, interesting);
        let is_covered = |streams: &Streams, path: &Path| {
            path.ancestors().any(|dir| streams.recursive.contains(dir))
        };
        let mut recursive = BTreeSet::new();
        for path in directories {
            if !is_covered(&streams, &path) {
                recursive.insert(path);
            }
        }
        let single: BTreeSet<PathBuf> = ancestors
            .into_iter()
            .filter(|path| !streams.single.contains(path) && !is_covered(&streams, path))
            .collect();
        if recursive.is_empty() && single.is_empty() {
            return Ok(());
        }
        let subscribers = self.subscribers.clone();
        // Adding a path to a running macOS watcher restarts its stream and can drop events.
        let mut watcher = notify::recommended_watcher(move |event| {
            let mut subscribers = lock(&subscribers);
            subscribers.retain(|subscriber| subscriber.strong_count() > 0);
            for subscriber in subscribers.iter().filter_map(Weak::upgrade) {
                subscriber.record(&event);
            }
        })
        .map_err(|error| failed(&self.base, error))?;
        let mut batch = watcher.paths_mut();
        let modes = recursive
            .iter()
            .map(|path| (path, RecursiveMode::Recursive))
            .chain(single.iter().map(|p| (p, RecursiveMode::NonRecursive)));
        for (path, mode) in modes {
            batch.add(path, mode).map_err(|error| failed(path, error))?;
        }
        batch.commit().map_err(|error| failed(&self.base, error))?;
        streams.watchers.push(watcher);
        streams.recursive.extend(recursive);
        streams.single.extend(single);
        Ok(())
    }
}

impl Subscriber {
    fn record(&self, event: &notify::Result<notify::Event>) {
        let mut interest = lock(&self.interest);
        let Interest { paths, dirty } = &mut *interest;
        dirty.record(relevant(event, paths));
        if !dirty.is_empty() {
            self.wake.notify_one();
        }
    }
}

impl Watch {
    pub fn covers(&self, paths: &[String]) -> bool {
        let interest = lock(&self.subscriber.interest);
        paths.iter().all(|path| {
            let full = self.hub.base.join(path);
            interest.paths.iter().any(|known| full.starts_with(known))
        })
    }

    pub fn extend(&self, paths: &[String]) -> Result<(), Problem> {
        let interesting: Vec<PathBuf> = paths.iter().map(|path| self.hub.base.join(path)).collect();
        lock(&self.subscriber.interest)
            .paths
            .extend(interesting.iter().cloned());
        self.hub.cover(&interesting)
    }

    pub fn take(&self) -> Dirty {
        std::mem::take(&mut lock(&self.subscriber.interest).dirty)
    }

    pub fn is_quiet(&self) -> bool {
        lock(&self.subscriber.interest).dirty.is_empty()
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
    event: &notify::Result<notify::Event>,
    interesting: &[PathBuf],
) -> notify::Result<notify::Event> {
    let Ok(event) = event else {
        return Err(notify::Error::generic("the watcher failed"));
    };
    let mut event = event.clone();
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
    use std::time::{Duration, Instant};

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
            dirty.record(relevant(&Ok(event), &interesting));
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

    #[test]
    fn a_shared_directory_is_watched_once_and_reaches_only_its_subscribers() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        for name in ["shared", "lobby", "match"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        let watchers = Watchers::default();
        let open = |own: &str| {
            let paths = ["shared".to_string(), own.to_string()];
            watchers.open(&base, &paths, Arc::default()).unwrap()
        };
        let (lobby, game) = (open("lobby"), open("match"));
        assert!(Arc::ptr_eq(&lobby.hub, &game.hub));
        let streams = lock(&lobby.hub.streams).watchers.len();
        assert_eq!(streams, 2);
        let again = open("match");
        assert_eq!(lock(&again.hub.streams).watchers.len(), streams);
        drop(again);

        let saw = |watch: &Watch, file: &Path| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if watch.take().paths.contains(file) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        };
        std::thread::sleep(Duration::from_millis(300));
        lobby.take();
        game.take();
        let own = base.join("lobby/A.luau");
        std::fs::write(&own, "1").unwrap();
        assert!(saw(&lobby, &own));
        assert!(game.is_quiet());
        let shared = base.join("shared/A.luau");
        std::fs::write(&shared, "1").unwrap();
        assert!(saw(&lobby, &shared) && saw(&game, &shared));
    }
}
