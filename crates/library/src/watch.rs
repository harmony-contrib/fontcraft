//! How the library hears that its folders changed: the system's change reports as hints, and a
//! poll of the folders' modification times as the backstop for drives and dropped events the
//! system doesn't report. Neither reads a font; the service decides what to read again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

/// How a library hears about changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchMode {
    /// The system's change reports, with the poll as a backstop.
    Events,
    /// The poll alone. A font rewritten in place under its own name changes no folder's time, so
    /// it is found by the check of every file's stamp each tenth poll, or by
    /// [`crate::LibraryService::rescan`].
    Poll,
}

/// Where the system says something changed.
#[derive(Debug)]
pub(crate) enum Hint {
    /// At or under these paths.
    Paths(Vec<PathBuf>),
    /// Somewhere: the system lost track (its queue overflowed, or it failed).
    Anywhere,
}

/// The system's change reports for the library's folders, each watched with its subfolders.
pub(crate) struct Hints {
    watcher: Option<RecommendedWatcher>,
    watched: HashSet<PathBuf>,
}

impl Hints {
    /// Reports go to `send`; with [`WatchMode::Poll`], or where the system can't watch, there are
    /// none.
    pub(crate) fn new(mode: WatchMode, send: impl Fn(Hint) + Send + 'static) -> Hints {
        // OpenHarmony apps get no usable inotify (the watcher fails or reports noise), so the
        // poll alone looks for changes there.
        let mode = if cfg!(target_env = "ohos") { WatchMode::Poll } else { mode };
        let watcher = match mode {
            WatchMode::Poll => None,
            WatchMode::Events => notify::recommended_watcher(move |event: notify::Result<Event>| {
                if let Some(hint) = hint(event) {
                    send(hint);
                }
            })
            .map_err(|e| log::warn!("can't watch the library's folders, checking them every so often instead: {e}"))
            .ok(),
        };
        Hints { watcher, watched: HashSet::new() }
    }

    /// Whether the system reports changes; without it only the poll looks.
    pub(crate) fn watching(&self) -> bool {
        self.watcher.is_some()
    }

    /// Watches exactly `roots`, those of them that are there now; a folder that comes back is
    /// watched by the next call.
    pub(crate) fn watch(&mut self, roots: &[PathBuf]) {
        let Some(watcher) = &mut self.watcher else { return };
        let wanted: HashSet<&PathBuf> = roots.iter().filter(|r| r.is_dir()).collect();
        self.watched.retain(|root| {
            let keep = wanted.contains(root);
            if !keep {
                let _ = watcher.unwatch(root);
            }
            keep
        });
        for root in wanted {
            if !self.watched.contains(root) {
                match watcher.watch(root, RecursiveMode::Recursive) {
                    Ok(()) => {
                        self.watched.insert(root.clone());
                    }
                    Err(e) => log::warn!("{}: can't watch it: {e}", root.display()),
                }
            }
        }
    }
}

/// What a system report says for the library. Reads (the library's own among them) are no change.
fn hint(event: notify::Result<Event>) -> Option<Hint> {
    let event = match event {
        Ok(event) => event,
        Err(e) => {
            log::debug!("folder watch: {e}");
            return Some(Hint::Anywhere);
        }
    };
    if event.need_rescan() || event.paths.is_empty() {
        return Some(Hint::Anywhere);
    }
    match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => Some(Hint::Paths(event.paths)),
        EventKind::Access(_) => None,
        _ => Some(Hint::Paths(event.paths)),
    }
}

/// The modification times of a walk's folders: a file added, removed or renamed in one changes it.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderTimes(Vec<(PathBuf, Option<SystemTime>)>);

impl FolderTimes {
    /// The times of `dirs` now.
    pub(crate) fn of(dirs: &[PathBuf]) -> FolderTimes {
        FolderTimes(dirs.iter().map(|d| (d.clone(), modified(d))).collect())
    }

    /// Whether a folder changed, or went, since the times were taken. Gives up, answering
    /// false, once `stop` says so.
    pub(crate) fn changed(&self, stop: &dyn Fn() -> bool) -> bool {
        self.0.iter().any(|(dir, time)| !stop() && modified(dir) != *time)
    }
}

fn modified(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).ok().filter(std::fs::Metadata::is_dir).and_then(|m| m.modified().ok())
}
