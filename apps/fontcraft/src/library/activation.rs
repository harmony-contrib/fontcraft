//! Font activation in the window: the activation worker over the library's snapshots, each
//! family's activation summary for the views and the badges, and the changes the activation
//! commands ask for.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use craft::font_catalog::Source;
use craft::font_catalog::{Catalog, FontEnv, font_store_dir};
use craft::font_store::OsFontFolder;
use craft::settings::paths;
use craft::ui::contract::{Politeness, announce};
use craft::ui::runtime::env::Label;
use craft_font_activation::conflicts::{Origin as PlaceOrigin, Places, system_catalog};
use craft_font_activation::{
    ActivationService, ActivationState, Artifact, Blocked, Config, Disabled, FaceState, LedgerStore, OsFonts, ReadOnly, Refused, Request,
};
use craft_font_library::{ActivationIndex, FaceActivity, FaceId, FamilyKey, Origin, Snapshot, Status, View};

use super::Library;
use crate::prefs::{self, DataPlace};
use crate::words::LibraryWords;

/// What the worker needs from the app, before it starts.
pub struct Setup {
    os: Box<dyn OsFonts>,
    dir: PathBuf,
    catalog: Catalog,
    places: Places,
    link_dir: Option<PathBuf>,
    scratch: Option<Scratch>,
    /// The fonts installed on the system and in the font store, which the library lists beside
    /// its own.
    installed: Arc<Catalog>,
    /// The font store's folder, where its record of what it installed is.
    store_dir: Option<PathBuf>,
}

impl Setup {
    /// The backend of this system with its ledger in the app's data folder; the `Disabled`
    /// backend when the settings keep nothing (`place` is `Nowhere`) or there is no data folder.
    /// Uses host-provided `data_dir`, shared `installed` catalog, and `env` when supplied.
    pub fn for_app_with(place: &DataPlace, data_dir: Option<&Path>, installed: Arc<Catalog>, env: FontEnv) -> Setup {
        let dir = match (place, data_dir) {
            (DataPlace::Nowhere, _) => None,
            (DataPlace::At { .. }, Some(base)) => Some(base.join(craft_font_activation::FOLDER)),
            (DataPlace::At { .. }, None) => paths::data_dir(prefs::SETTINGS_ID).map(|dir| dir.join(craft_font_activation::FOLDER)),
        };
        let store = OsFontFolder::for_env(&env).ok().map(|folder| folder.dir().to_path_buf());
        let places = Places::for_env(&env, store);
        let store_dir = font_store_dir(&env);
        let Some(dir) = dir else { return Setup::disabled(places, installed, store_dir) };
        let (os, link_dir) = system_backend();
        Setup { os, dir, catalog: system_catalog(), places, link_dir, scratch: None, installed, store_dir }
    }

    /// Activation that changes nothing, with its ledger in a scratch folder that goes when the
    /// worker does.
    fn disabled(places: Places, installed: Arc<Catalog>, store_dir: Option<PathBuf>) -> Setup {
        let scratch = Scratch(std::env::temp_dir().join(format!("fontcraft-activation-{}", std::process::id())));
        Setup {
            os: Box::new(Disabled),
            dir: scratch.0.clone(),
            catalog: Catalog::of_files(Vec::new()),
            places,
            link_dir: None,
            scratch: Some(scratch),
            installed,
            store_dir,
        }
    }

    /// The backend `os` with its ledger in `dir`, and the font files `installed` on the system.
    #[cfg(test)]
    pub fn with_installed(os: Box<dyn OsFonts>, dir: PathBuf, installed: Vec<PathBuf>) -> Setup {
        let env = FontEnv::from_process();
        Setup {
            os,
            dir,
            catalog: Catalog::of_files(installed.clone()),
            places: Places::for_env(&env, None),
            link_dir: None,
            scratch: None,
            installed: Arc::new(Catalog::of_files(installed)),
            store_dir: None,
        }
    }

    /// The font store's folder.
    pub fn store_dir(&self) -> Option<PathBuf> {
        self.store_dir.clone()
    }

    /// What the library needs to list the installed fonts beside its own; the worker takes the
    /// rest.
    pub fn installed_fonts(&self) -> InstalledFonts {
        let catalog = Arc::clone(&self.installed);
        catalog.scan_in_background();
        InstalledFonts {
            catalog,
            places: self.places.clone(),
            link_dir: self.link_dir.clone(),
            ledger: self.scratch.is_none().then(|| LedgerStore::new(&self.dir)),
            seen: None,
            since: Instant::now(),
        }
    }
}

/// The fonts installed on the system and in the font store, as the library service reads them:
/// every installed file outside what activation put in place. The service sets aside the files in
/// the library's folders itself, so removing a folder needs no new list.
pub struct InstalledFonts {
    catalog: Arc<Catalog>,
    places: Places,
    link_dir: Option<PathBuf>,
    /// The activation ledger, whose files are the library's own.
    ledger: Option<LedgerStore>,
    /// The catalog generation and library folders the list was last sent for.
    seen: Option<(u64, Vec<PathBuf>)>,
    /// When the catalog's first scan was asked for.
    since: Instant,
}

impl InstalledFonts {
    /// Whether the catalog's first scan has ended.
    pub fn ready(&self) -> bool {
        self.catalog.is_ready()
    }

    /// When the catalog's first scan was asked for.
    pub fn since(&self) -> Instant {
        self.since
    }

    /// The installed files and where each came from, when the catalog's first scan is done and
    /// the catalog or the library folders `roots` changed since the last list; `None` while there
    /// is nothing new to send. The first list goes out even when empty, so it clears the cached
    /// one, and an unchanged list goes out again when the catalog moved: the service looks at
    /// each file again, and reads one rewritten in place.
    pub fn changed(&mut self, roots: &[PathBuf]) -> Option<Vec<(PathBuf, Origin)>> {
        if !self.catalog.is_ready() {
            return None;
        }
        let key = (self.catalog.generation(), roots.to_vec());
        if self.seen.as_ref() == Some(&key) {
            return None;
        }
        self.seen = Some(key);
        let own = self.ledger_files();
        let mut files: Vec<(PathBuf, Origin)> = Vec::new();
        for face in self.catalog.scanned_faces() {
            let Some(path) = face.path else { continue };
            let origin = match face.source {
                Source::Store => Origin::Store,
                Source::System if self.places.origin(&path) == PlaceOrigin::FontStore => Origin::Store,
                Source::System => Origin::System,
                _ => continue,
            };
            let ours = self.link_dir.as_ref().is_some_and(|dir| path.starts_with(dir)) || own.contains(&path);
            if !ours {
                files.push((path, origin));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files.dedup_by(|a, b| a.0 == b.0);
        Some(files)
    }

    /// The files activation registered, and the links it made for them.
    fn ledger_files(&self) -> HashSet<PathBuf> {
        let Some(ledger) = self.ledger.as_ref().and_then(|store| store.load().ok()) else { return HashSet::new() };
        let mut files = HashSet::new();
        for file in ledger.files {
            if let Artifact::Link { link, .. } = &file.artifact {
                files.insert(link.clone());
            }
            files.insert(file.path);
        }
        files
    }
}

/// This system's backend, and its folder of links in the user's fonts where it has one.
#[cfg(target_os = "macos")]
fn system_backend() -> (Box<dyn OsFonts>, Option<PathBuf>) {
    (Box::new(craft_font_activation::backend::MacOs::new()), None)
}

/// This system's backend, and its folder of links in the user's fonts where it has one.
#[cfg(windows)]
fn system_backend() -> (Box<dyn OsFonts>, Option<PathBuf>) {
    (Box::new(craft_font_activation::backend::Windows::new()), None)
}

/// This system's backend, and its folder of links in the user's fonts where it has one.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_env = "ohos"))))]
fn system_backend() -> (Box<dyn OsFonts>, Option<PathBuf>) {
    let linux = craft_font_activation::backend::Linux::from_process();
    let link_dir = linux.folder().map(Path::to_path_buf);
    (Box::new(linux), link_dir)
}

/// HarmonyOS app sandboxes cannot install system-wide fontconfig links.
#[cfg(target_env = "ohos")]
fn system_backend() -> (Box<dyn OsFonts>, Option<PathBuf>) {
    (Box::new(craft_font_activation::Ohos), None)
}

/// A system without a backend: activation says it is unsupported.
#[cfg(not(any(target_os = "macos", windows, target_env = "ohos", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
fn system_backend() -> (Box<dyn OsFonts>, Option<PathBuf>) {
    (Box::new(Disabled), None)
}

/// A folder of the worker's own, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The faces of the last request, until none of them waits.
struct Batch {
    activate: bool,
    faces: Vec<FaceId>,
}

/// The result of a finished request, for the live region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// It activated; else it deactivated.
    pub activate: bool,
    /// The faces that ended where the request asked.
    pub done: usize,
    /// The faces that did not.
    pub skipped: usize,
}

/// The activation worker and what the window reads of it.
pub struct Activation {
    service: ActivationService,
    state: Arc<ActivationState>,
    /// The snapshot generation and unavailable folders the worker last heard of.
    sent: (u64, Vec<PathBuf>),
    index: Arc<ActivationIndex>,
    /// The state and snapshot generations the index was made from.
    index_key: (u64, u64),
    batch: Option<Batch>,
    outcome: Option<Outcome>,
    // Dropped after the service, whose worker holds the folder.
    _scratch: Option<Scratch>,
}

impl Activation {
    /// Starts the worker of `setup` over `snapshot`; it calls `wake` when it publishes a state.
    pub fn start(setup: Setup, snapshot: Arc<Snapshot>, wake: craft_font_library::Wake) -> Activation {
        let Setup { os, dir, catalog, places, link_dir, scratch, .. } = setup;
        let generation = snapshot.generation;
        let service = ActivationService::start(Config { dir, os, catalog, places, link_dir, snapshot }, wake);
        Activation {
            state: service.state(),
            service,
            sent: (generation, Vec::new()),
            index: Arc::new(ActivationIndex::default()),
            index_key: (u64::MAX, u64::MAX),
            batch: None,
            outcome: None,
            _scratch: scratch,
        }
    }

    /// Tells the worker about a new library snapshot `library`, reads its newest state, and makes
    /// the index of `shown` again when either changed. Returns whether the index changed.
    pub fn sync(&mut self, library: &Arc<Snapshot>, status: &Status, shown: &Snapshot) -> bool {
        if self.sent.0 != library.generation || self.sent.1 != status.unavailable {
            self.sent = (library.generation, status.unavailable.clone());
            self.service.send(Request::LibraryChanged(Arc::clone(library), status.clone()));
        }
        self.state = self.service.state();
        self.settle_batch();
        let key = (self.state.generation, shown.generation);
        if key == self.index_key {
            return false;
        }
        self.index_key = key;
        let state = &self.state;
        self.index = Arc::new(ActivationIndex::build(shown, |face| activity(state.face(face))));
        true
    }

    fn settle_batch(&mut self) {
        let Some(batch) = &self.batch else { return };
        if batch.faces.iter().any(|&face| *self.state.face(face) == FaceState::Pending) {
            return;
        }
        let reached = |state: &FaceState| match batch.activate {
            true => matches!(state, FaceState::Active | FaceState::Implied),
            false => matches!(state, FaceState::Inactive | FaceState::Implied),
        };
        let done = batch.faces.iter().filter(|&&face| reached(self.state.face(face))).count();
        self.outcome = Some(Outcome { activate: batch.activate, done, skipped: batch.faces.len() - done });
        self.batch = None;
    }

    /// The summary of every family of the shown snapshot.
    pub fn index(&self) -> &Arc<ActivationIndex> {
        &self.index
    }

    /// The state as last read.
    pub fn state(&self) -> &ActivationState {
        &self.state
    }

    /// The state as last read, to keep.
    pub fn state_arc(&self) -> Arc<ActivationState> {
        Arc::clone(&self.state)
    }

    /// Why activation can't be changed now, in the words of `words`; `None` while it can.
    pub fn refused(&self, words: &LibraryWords) -> Option<Label> {
        let label = match self.state.refused.as_ref()? {
            Refused::ReadOnly(ReadOnly::OtherInstance) => words.activation_elsewhere.clone(),
            Refused::ReadOnly(why) => Label::from(words.activation_read_only.fill(&[("reason", &why.to_string())]).to_string()),
            Refused::Unsupported(why) => Label::from(words.activation_unsupported.fill(&[("reason", why)]).to_string()),
        };
        Some(label)
    }

    /// Asks the worker to activate `faces`, or to deactivate them.
    fn change(&mut self, activate: bool, faces: Vec<FaceId>) {
        if faces.is_empty() {
            return;
        }
        self.batch = Some(Batch { activate, faces: faces.clone() });
        self.service.send(if activate { Request::Activate(faces) } else { Request::Deactivate(faces) });
        self.state = self.service.state();
    }

    /// Asks the worker to deactivate every face.
    fn deactivate_all(&mut self) {
        let faces: Vec<FaceId> =
            self.state.faces().filter(|(_, state)| !matches!(state, FaceState::Installed | FaceState::Implied)).map(|(id, _)| id).collect();
        self.batch = (!faces.is_empty()).then_some(Batch { activate: false, faces });
        self.service.send(Request::DeactivateAll);
        self.state = self.service.state();
    }

    /// Sends `request` to the worker as it is: the answers to a decision and the commands that
    /// need no bookkeeping here.
    pub fn request(&mut self, request: Request) {
        self.service.send(request);
        self.state = self.service.state();
    }

    /// What the app does as it quits; see [`ActivationService::quit`].
    pub fn quit(&self, deactivate_all: bool) -> bool {
        self.service.quit(deactivate_all)
    }

    /// The result of the last request once it finished, once.
    pub fn take_outcome(&mut self) -> Option<Outcome> {
        self.outcome.take()
    }

    /// Waits until the worker handled every request, at most `timeout`.
    #[cfg(test)]
    pub fn wait_idle(&self, timeout: std::time::Duration) -> bool {
        self.service.wait_idle(timeout)
    }
}

/// Where `state` stands for views, smart filters and badges.
pub fn activity(state: &FaceState) -> FaceActivity {
    match state {
        FaceState::Inactive => FaceActivity::Inactive,
        FaceState::Pending => FaceActivity::Pending,
        FaceState::Active => FaceActivity::Active,
        FaceState::Implied => FaceActivity::Implied,
        FaceState::Installed => FaceActivity::Installed,
        FaceState::Waiting(_) => FaceActivity::Waiting,
        FaceState::Blocked(Blocked::Conflict(_)) => FaceActivity::Conflict,
        FaceState::Blocked(Blocked::Damaged(_)) => FaceActivity::Damaged,
        FaceState::Failed(_) => FaceActivity::Failed,
        FaceState::Unsupported(_) => FaceActivity::Unsupported,
    }
}

/// Whether activation can change a face in `state`: an installed or unsupported font is left as
/// it is.
pub(crate) fn changeable(state: &FaceState) -> bool {
    !matches!(state, FaceState::Installed | FaceState::Unsupported(_))
}

/// Whether a face in `state` counts as on for a toggle: active, or wanted active.
pub(crate) fn wanted(state: &FaceState) -> bool {
    matches!(
        state,
        FaceState::Active | FaceState::Implied | FaceState::Pending | FaceState::Waiting(_) | FaceState::Blocked(_) | FaceState::Failed(_)
    )
}

/// How many fonts one request may turn on before the user is asked to confirm it.
pub(crate) const ASK_ABOVE: usize = 50;

/// What an activation command acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// These families.
    Families(Vec<FamilyKey>),
    /// These faces.
    Faces(Vec<FaceId>),
    /// The faces a sidebar view holds now.
    View(View),
}

/// What an activation command does to its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Activate,
    Deactivate,
    /// Deactivate when every face that can be is active or wanted, else activate.
    Toggle,
}

impl Library {
    /// The library faces `target` stands for now. A collection, a tag or the favourites gives the
    /// faces it holds, a folder the faces with a copy in it, any other view all faces of its
    /// families. Faces with no copy in the library's folders are left out: activation never
    /// changes an installed font.
    pub(crate) fn target_faces(&mut self, target: &Target) -> Vec<FaceId> {
        let snapshot = Arc::clone(&self.snapshot);
        let mut faces = self.faces_of_target(&snapshot, target);
        faces.retain(|&face| snapshot.face(face).is_some_and(|face| face.in_library()));
        faces
    }

    /// Whether the selection holds families and none of them has a face in the library.
    pub(crate) fn selection_installed_only(&self) -> bool {
        let installed = |key: &FamilyKey| self.snapshot.family(key).is_some_and(|family| !family.in_library());
        !self.selection.items.is_empty() && self.selection.items.iter().all(installed)
    }

    /// How many faces of `target` are installed on the system and not in the library, which
    /// activation leaves alone.
    pub(crate) fn outside_library_count(&mut self, target: &Target) -> u32 {
        let snapshot = Arc::clone(&self.snapshot);
        let faces = self.faces_of_target(&snapshot, target);
        let outside = faces.iter().filter(|&&face| snapshot.face(face).is_some_and(|face| !face.in_library())).count();
        u32::try_from(outside).unwrap_or(u32::MAX)
    }

    /// Whether `target` holds faces and none of them is in the library.
    pub(crate) fn installed_only(&mut self, target: &Target) -> bool {
        let snapshot = Arc::clone(&self.snapshot);
        let faces = self.faces_of_target(&snapshot, target);
        !faces.is_empty() && faces.iter().all(|&face| snapshot.face(face).is_some_and(|face| !face.in_library()))
    }

    fn faces_of_target(&mut self, snapshot: &Snapshot, target: &Target) -> Vec<FaceId> {
        let present = |faces: &[FaceId]| faces.iter().copied().filter(|&face| snapshot.face(face).is_some()).collect();
        let data = self.marks.data();
        match target {
            Target::Families(keys) => super::view::faces_of(snapshot, keys),
            Target::Faces(faces) => present(faces),
            Target::View(View::Collection(id)) => data.collections.iter().find(|c| c.id == *id).map_or_else(Vec::new, |c| present(&c.members)),
            Target::View(View::Tag(id)) => data.tags.iter().find(|t| t.id == *id).map_or_else(Vec::new, |t| present(&t.members)),
            Target::View(View::Favourites) => present(&data.favourites),
            Target::View(View::Folder(path)) => faces_in(snapshot, path),
            Target::View(view) => {
                let results = self.query.view(snapshot, &self.marks, view);
                let keys: Vec<FamilyKey> = results.keys(snapshot).cloned().collect();
                super::view::faces_of(snapshot, &keys)
            }
        }
    }

    /// Carries out `change` on the faces of `target` that activation can change.
    pub(crate) fn change_activation(&mut self, target: &Target, change: Change) {
        if self.activation.state().refused.is_some() {
            return;
        }
        let state = Arc::clone(&self.activation.state);
        let faces: Vec<FaceId> = self.target_faces(target).into_iter().filter(|&face| changeable(state.face(face))).collect();
        let activate = match change {
            Change::Activate => true,
            Change::Deactivate => false,
            Change::Toggle => !faces.iter().all(|&face| wanted(state.face(face))),
        };
        // Many fonts turned on at once is asked about first, so a click on a big folder or view
        // doesn't do it by accident.
        let newly = faces.iter().filter(|&&face| !wanted(state.face(face))).count();
        if activate && newly > ASK_ABOVE {
            self.ask(super::Action::AskActivate(faces));
            return;
        }
        self.activation.change(activate, faces);
    }

    /// Activates `faces` once the user confirmed it: those activation can still change.
    pub(crate) fn activate_confirmed(&mut self, faces: Vec<FaceId>) {
        if self.activation.state().refused.is_some() {
            return;
        }
        let state = Arc::clone(&self.activation.state);
        let faces: Vec<FaceId> = faces.into_iter().filter(|&face| changeable(state.face(face))).collect();
        self.activation.change(true, faces);
    }

    /// Deactivates every face.
    pub(crate) fn deactivate_all(&mut self) {
        if self.activation.state().refused.is_none() {
            self.activation.deactivate_all();
        }
    }

    /// Announces the result of the last activation request once it finished.
    pub fn announce_activation(&mut self, ctx: &craft::egui::Context, words: &LibraryWords, format: &craft::i18n::Format) {
        super::activation_ui::announce_changes(self, ctx, words, format);
        let Some(outcome) = self.activation.take_outcome() else { return };
        let done = outcome.done as u64;
        let template = if outcome.activate { &words.fonts_activated } else { &words.fonts_deactivated };
        let mut text = template.text(done, &format.integer(done)).to_string();
        if outcome.skipped > 0 {
            let skipped = outcome.skipped as u64;
            text.push_str(words.outcome_join.as_str());
            text.push_str(&words.fonts_skipped.text(skipped, &format.integer(skipped)));
        }
        announce(ctx, text, Politeness::Polite);
    }
}

/// The faces of `snapshot` with a copy in the folder `path` or below it.
fn faces_in(snapshot: &Snapshot, path: &Path) -> Vec<FaceId> {
    snapshot
        .faces
        .iter()
        .filter(|face| snapshot.copies(face).iter().any(|copy| snapshot.files.get(copy.file as usize).is_some_and(|f| f.key.path.starts_with(path))))
        .map(|face| face.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use epaint_default_fonts::{HACK_REGULAR, UBUNTU_LIGHT};

    use super::{Disabled, Setup};
    use crate::library::flow_tests::temp_folder;

    #[test]
    fn the_installed_list_goes_out_first_even_empty_and_again_once_a_file_changes_in_place() {
        let (ledger, system) = (temp_folder("installed-list-ledger"), temp_folder("installed-list-system"));
        let mut none = Setup::with_installed(Box::new(Disabled), ledger.0.clone(), Vec::new()).installed_fonts();
        none.catalog.rescan();
        assert_eq!(none.changed(&[]), Some(Vec::new()), "an empty first list clears the cached one");

        let file = system.0.join("Installed.ttf");
        std::fs::write(&file, HACK_REGULAR).expect("an installed font is written");
        let mut fonts = Setup::with_installed(Box::new(Disabled), ledger.0.clone(), vec![file.clone()]).installed_fonts();
        fonts.catalog.rescan();
        let first = fonts.changed(&[]).expect("the first list goes out");
        assert!(first.iter().any(|(path, _)| *path == file), "the list holds the installed file: {first:?}");
        assert_eq!(fonts.changed(&[]), None, "nothing moved, nothing goes out");

        std::fs::write(&file, UBUNTU_LIGHT).expect("the installed font is rewritten in place");
        fonts.catalog.rescan();
        assert_eq!(fonts.changed(&[]), Some(first), "the same list goes out again, so the file is read again");
    }
}
