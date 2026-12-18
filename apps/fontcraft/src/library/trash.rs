//! Moving library fonts to the system's Trash or Recycle Bin, and putting them back. Nothing is
//! deleted for good: a file the system can't recycle stays where it is and is reported. Active
//! fonts are deactivated first, so the system lets go of their files and the activation ledger
//! forgets them. Each move is recorded with where its files went, so Undo can move them back to
//! their folders, in this session or a later one.

use std::collections::{BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use craft::egui::Ui;
use craft::i18n::Format;
use craft::theme::variant::Tone;
use craft::ui::contract::{Politeness, Show as _, announce};
use craft::ui::dialog::{DialogHost, PromptAnswer, PromptChoice, StandardPrompt};
use craft::ui::notices::{Notice, NoticeAction, NoticeLayout};
use craft::ui::runtime::env::{Env, Label};
use craft_font_activation::FaceState;
use craft_font_library::{FaceId, FamilyKey, Snapshot};
use serde::{Deserialize, Serialize};

use super::activation::{Change, Target};
use super::{Action, Library};
use crate::words::LibraryWords;

/// A file moved to the trash, and where it went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trashed {
    /// Where the file was.
    pub from: PathBuf,
    /// Where the file is in the trash.
    pub at: PathBuf,
    /// The system's note about the file in the trash, removed when the file comes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<PathBuf>,
}

impl Trashed {
    /// Whether the file is still in the trash where this app can reach it. macOS keeps apps
    /// without Full Disk Access out of the Trash folder; this check fails there without asking the
    /// user anything, so Undo is not offered.
    fn reachable(&self) -> bool {
        std::fs::symlink_metadata(&self.at).is_ok()
    }
}

/// Moves files to the system's trash. The library holds one so tests can stand in for the real
/// trash.
pub trait Trasher: Send + Sync {
    /// Moves each of `paths` to the trash, in order: where each went (`None` when the system
    /// doesn't say), or the system's message when it stays where it is.
    fn trash(&self, paths: &[PathBuf]) -> Vec<Result<Option<Trashed>, String>>;
}

/// The system's Trash or Recycle Bin.
pub struct SystemTrash;

/// On macOS the file manager's own call moves the file and says where it went.
#[cfg(target_os = "macos")]
impl Trasher for SystemTrash {
    fn trash(&self, paths: &[PathBuf]) -> Vec<Result<Option<Trashed>, String>> {
        let one = |from: &PathBuf| craft_font_os_macos_shim::trash_file(from).map(|at| Trashed { from: from.clone(), at, info: None });
        paths.iter().map(|from| one(from).map(Some).map_err(|e| e.to_string())).collect()
    }
}

/// On HarmonyOS, sandboxed apps do not have a desktop Trash daemon.
#[cfg(target_env = "ohos")]
impl Trasher for SystemTrash {
    fn trash(&self, paths: &[PathBuf]) -> Vec<Result<Option<Trashed>, String>> {
        let message = "Moving files to Trash is not supported in HarmonyOS app sandboxes";
        paths.iter().map(|_| Err(message.to_owned())).collect()
    }
}

/// Elsewhere the trash is listed before and after the move: its new items are the moved files.
#[cfg(all(not(target_os = "macos"), not(target_env = "ohos")))]
impl Trasher for SystemTrash {
    fn trash(&self, paths: &[PathBuf]) -> Vec<Result<Option<Trashed>, String>> {
        let listed = || ::trash::os_limited::list().inspect_err(|e| log::warn!("listing the trash: {e}")).ok();
        let before: Option<HashSet<std::ffi::OsString>> = listed().map(|items| items.into_iter().map(|item| item.id).collect());
        // The trash records the path with its folder resolved, as it was before the move.
        let resolved: Vec<PathBuf> = paths.iter().map(|path| resolved(path)).collect();
        let context = ::trash::TrashContext::new();
        let done: Vec<Result<(), String>> = paths.iter().map(|path| context.delete(path).map_err(|e| e.to_string())).collect();
        let mut new = match before {
            Some(before) if done.iter().any(Result::is_ok) => {
                listed().unwrap_or_default().into_iter().filter(|item| !before.contains(&item.id)).collect()
            }
            _ => Vec::new(),
        };
        let mut found = |from: &PathBuf, resolved: &Path| {
            let index = new.iter().position(|item| {
                let original = plain(&item.original_path());
                original == plain(from) || original == plain(resolved)
            })?;
            let item = new.swap_remove(index);
            let (at, info) = in_trash(Path::new(&item.id));
            at.exists().then(|| Trashed { from: from.clone(), at, info })
        };
        paths.iter().zip(&resolved).zip(done).map(|((from, resolved), done)| done.map(|()| found(from, resolved))).collect()
    }
}

/// `path` with its folder resolved, as the trash records it.
#[cfg(all(not(target_os = "macos"), not(target_env = "ohos")))]
fn resolved(path: &Path) -> PathBuf {
    match (path.parent().and_then(|folder| folder.canonicalize().ok()), path.file_name()) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => path.to_path_buf(),
    }
}

/// `path` as text to compare: without Windows' long-path prefix, and on Windows in lower case.
#[cfg(all(not(target_os = "macos"), not(target_env = "ohos")))]
fn plain(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    if cfg!(windows) { text.to_lowercase() } else { text.to_owned() }
}

/// The file in the Recycle Bin of the item `id` (the file's own path, `$R…`) and its note (the
/// `$I…` file beside it).
#[cfg(windows)]
fn in_trash(id: &Path) -> (PathBuf, Option<PathBuf>) {
    let info =
        id.file_name().and_then(|name| name.to_str()).and_then(|name| name.strip_prefix("$R")).map(|rest| id.with_file_name(format!("$I{rest}")));
    (id.to_path_buf(), info)
}

/// The file in the freedesktop trash of the item `id` (its `info/<name>.trashinfo` note): the
/// trash's `files/<name>`, and the note.
#[cfg(all(not(windows), not(target_os = "macos"), not(target_env = "ohos")))]
fn in_trash(id: &Path) -> (PathBuf, Option<PathBuf>) {
    let at = match (id.parent().and_then(Path::parent), id.file_stem()) {
        (Some(trash), Some(name)) => trash.join("files").join(name),
        _ => PathBuf::new(),
    };
    (at, Some(id.to_path_buf()))
}

/// What a Move to Trash moves: each library file of the families with the faces in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    files: Vec<(PathBuf, Vec<FaceId>)>,
}

impl Plan {
    fn faces(&self) -> impl Iterator<Item = FaceId> + '_ {
        self.files.iter().flat_map(|(_, faces)| faces.iter().copied())
    }
}

/// The tag of the Move to Trash prompt.
struct TrashFiles(Plan);

/// What a move to the trash has to report: each file with the reason it stayed.
type Stayed = Vec<(PathBuf, String)>;

/// A move to the trash, once it is done.
struct Moved {
    /// How many files moved.
    moved: usize,
    /// Each file that stayed, with the reason.
    stayed: Stayed,
    /// The moved files Undo can put back.
    back: Vec<Trashed>,
}

/// The moves to the trash Undo can take back, the latest last, kept in a file so they outlast the
/// session.
#[derive(Default)]
struct Record {
    moves: Vec<Vec<Trashed>>,
    file: Option<PathBuf>,
}

/// How many moves the record keeps.
const KEPT: usize = 20;

/// The record's file name in the library's data folder.
pub(super) const RECORD_FILE: &str = "trash-record.v1.json";

impl Record {
    /// The record in `file`, without the files that left the trash since.
    fn open(file: PathBuf) -> Record {
        let moves: Vec<Vec<Trashed>> = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log::warn!("the trash record {} is unreadable: {e}", file.display());
                Vec::new()
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                log::warn!("reading the trash record {}: {e}", file.display());
                Vec::new()
            }
        };
        let mut record = Record { moves, file: Some(file) };
        let before: usize = record.moves.iter().map(Vec::len).sum();
        for files in &mut record.moves {
            files.retain(Trashed::reachable);
        }
        record.moves.retain(|files| !files.is_empty());
        if record.moves.iter().map(Vec::len).sum::<usize>() != before {
            record.save();
        }
        record
    }

    fn push(&mut self, files: Vec<Trashed>) {
        if files.is_empty() {
            return;
        }
        self.moves.push(files);
        let over = self.moves.len().saturating_sub(KEPT);
        self.moves.drain(..over);
        self.save();
    }

    fn take_last(&mut self) -> Option<Vec<Trashed>> {
        let last = self.moves.pop();
        self.save();
        last
    }

    /// Writes the record to its file, through a file beside it so a crash leaves the old one.
    fn save(&self) {
        let Some(file) = &self.file else { return };
        let written = serde_json::to_vec(&self.moves).map_err(std::io::Error::other).and_then(|bytes| {
            if let Some(folder) = file.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let next = file.with_extension("json.new");
            std::fs::write(&next, bytes)?;
            std::fs::rename(&next, file)
        });
        if let Err(e) = written {
            log::warn!("writing the trash record {}: {e}", file.display());
        }
    }
}

/// Why a file was not put back.
#[derive(Debug, PartialEq, Eq)]
enum NotBack {
    /// It is no longer in the trash, or this app can't reach it there.
    Gone,
    /// The system's message.
    Failed(String),
}

/// Moves the file of `entry` out of the trash into its old folder, under its old name or, when
/// that is taken, the first free numbered form of it: where it went.
fn put_back(entry: &Trashed) -> Result<PathBuf, NotBack> {
    if !entry.reachable() {
        return Err(NotBack::Gone);
    }
    let failed = |e: std::io::Error| NotBack::Failed(e.to_string());
    if let Some(folder) = entry.from.parent() {
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    let to = free_path(&entry.from);
    match std::fs::rename(&entry.at, &to) {
        Ok(()) => {}
        // A trash on another volume than the folder.
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            std::fs::copy(&entry.at, &to).map_err(failed)?;
            if let Err(e) = std::fs::remove_file(&entry.at) {
                log::warn!("removing {} from the trash after copying it back: {e}", entry.at.display());
            }
        }
        Err(e) => return Err(failed(e)),
    }
    if let Some(info) = &entry.info
        && let Err(e) = std::fs::remove_file(info)
        && e.kind() != ErrorKind::NotFound
    {
        log::warn!("removing the trash's note {}: {e}", info.display());
    }
    Ok(to)
}

/// `path` when nothing is there, else the first free form of it with " 2", " 3"… after its stem.
fn free_path(path: &Path) -> PathBuf {
    let free = |path: &Path| std::fs::symlink_metadata(path).is_err();
    if free(path) {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default();
    (2..u32::MAX)
        .map(|n| {
            let mut name = stem.to_os_string();
            name.push(format!(" {n}"));
            if let Some(extension) = path.extension() {
                name.push(".");
                name.push(extension);
            }
            path.with_file_name(name)
        })
        .find(|candidate| free(candidate))
        .unwrap_or_else(|| path.to_path_buf())
}

/// The files on their way to the trash, and the moves Undo can take back.
pub(super) struct State {
    trasher: Arc<dyn Trasher>,
    /// Files whose fonts are being deactivated before they move.
    waiting: Option<Plan>,
    /// The move under way, and the files that stayed before it started.
    moving: Option<(Receiver<Moved>, Stayed)>,
    record: Record,
    /// The notice of the last move: how many files moved, and how many of them Undo can put back.
    done: Option<(usize, usize)>,
}

impl State {
    pub(super) fn new(trasher: Arc<dyn Trasher>) -> State {
        State { trasher, waiting: None, moving: None, record: Record::default(), done: None }
    }

    /// Keeps the record of the moves in `file`, read from it now.
    pub(super) fn keep_record(&mut self, file: PathBuf) {
        self.record = Record::open(file);
    }

    /// Whether Undo has a move to take back.
    pub(super) fn undoable(&self) -> bool {
        !self.record.moves.is_empty()
    }
}

impl Library {
    /// Moves files to the trash with `trasher` in place of the system's.
    #[cfg(test)]
    pub(crate) fn set_trasher(&mut self, trasher: Arc<dyn Trasher>) {
        self.trash.trasher = trasher;
    }
}

/// Holds the families `keys` lose, from `snapshot`: their files in the library's folders, how
/// many families have one, whether they have installed copies that stay, and whether the files
/// hold fonts of other families.
fn plan(snapshot: &Snapshot, keys: &[FamilyKey]) -> (Plan, u64, bool, bool) {
    let mut files: BTreeSet<u32> = BTreeSet::new();
    let (mut families, mut installed) = (0, false);
    for family in keys.iter().filter_map(|key| snapshot.family(key)) {
        let mut any = false;
        for face in snapshot.faces_of(family) {
            for copy in snapshot.copies(face) {
                if snapshot.file_origin(copy.file).is_none() {
                    files.insert(copy.file);
                    any = true;
                } else {
                    installed = true;
                }
            }
        }
        families += u64::from(any);
    }
    let keys: HashSet<&FamilyKey> = keys.iter().collect();
    let mut others = false;
    let files = files
        .into_iter()
        .filter_map(|file| snapshot.files.get(file as usize))
        .map(|entry| {
            let faces: Vec<FaceId> = entry.faces.iter().map(|face| face.id).collect();
            let outside =
                |id: &FaceId| snapshot.face(*id).and_then(|face| snapshot.family_of(face)).is_some_and(|family| !keys.contains(&family.key));
            others |= faces.iter().any(outside);
            (entry.key.path.clone(), faces)
        })
        .collect();
    (Plan { files }, families, installed, others)
}

/// Whether a face in `state` is wanted, so it is deactivated before its file moves.
fn wanted(state: &FaceState) -> bool {
    matches!(state, FaceState::Active | FaceState::Pending | FaceState::Waiting(_) | FaceState::Blocked(_) | FaceState::Failed(_))
}

/// The wording of `other` on macOS and Linux, of `windows` on Windows, which calls its trash the
/// Recycle Bin.
fn per_os<'a, T>(other: &'a T, windows: &'a T) -> &'a T {
    if cfg!(windows) { windows } else { other }
}

/// Asks whether to move the files of the families `keys` to the trash. Says why instead when
/// none of them can move, or when active fonts among them can't be deactivated now.
pub(super) fn ask(library: &mut Library, dialogs: &mut DialogHost, words: &LibraryWords, cancel: &Label, format: &Format, keys: &[FamilyKey]) {
    let snapshot = Arc::clone(&library.snapshot);
    let (plan, families, installed, others) = plan(&snapshot, keys);
    let title = per_os(&words.trash_title, &words.trash_title_windows).clone();
    if plan.files.is_empty() {
        dialogs.open(StandardPrompt::custom(words.trash_unmovable.clone()).title(title));
        return;
    }
    let state = library.activation.state_arc();
    let active = plan.faces().filter(|&face| wanted(state.face(face))).count() as u64;
    if active > 0
        && let Some(why) = library.activation.refused(words)
    {
        dialogs.open(StandardPrompt::custom(Label::from(words.trash_refused.fill(&[("reason", why.as_str())]).to_string())).title(title));
        return;
    }
    let what = match keys.iter().filter_map(|key| snapshot.family(key)).find(|family| family.in_library()) {
        Some(family) if families == 1 => family.name.to_string(),
        _ => words.trash_families.text(families, &format.integer(families)).to_string(),
    };
    let count = plan.files.len() as u64;
    let files = words.trash_files.text(count, &format.integer(count)).to_string();
    let question = per_os(&words.trash_question, &words.trash_question_windows).fill(&[("what", what.as_str()), ("files", files.as_str())]);
    let mut prompt = StandardPrompt::custom(Label::from(question.to_string())).title(title.clone());
    if others {
        prompt = prompt.paragraph(words.trash_note.clone());
    }
    if active > 0 {
        prompt = prompt.paragraph(words.trash_deactivates.text(active, &format.integer(active)));
    }
    if installed {
        prompt = prompt.paragraph(words.trash_installed_stay.clone());
    }
    // Cancel is the default button, so the move is not the highlighted one.
    dialogs.open(
        prompt
            .button(PromptChoice::Proceed, title)
            .button(PromptChoice::Cancel, cancel.clone())
            .default_choice(PromptChoice::Cancel)
            .tag(TrashFiles(plan)),
    );
}

/// Starts the move the Move to Trash prompt asked about, once the user confirmed it: the wanted
/// fonts in its files are deactivated, and [`pump`] moves the files once they are.
pub(super) fn take_answer(library: &mut Library, answer: &mut PromptAnswer) {
    if answer.choice != PromptChoice::Proceed {
        return;
    }
    let Some(TrashFiles(plan)) = answer.take_tag::<TrashFiles>() else { return };
    let state = library.activation.state_arc();
    let faces: Vec<FaceId> = plan.faces().filter(|&face| wanted(state.face(face))).collect();
    if !faces.is_empty() {
        library.change_activation(&Target::Faces(faces), Change::Deactivate);
    }
    library.trash.waiting = Some(plan);
}

/// Moves the waiting files once none of their fonts is waiting for the activation worker, off the
/// window's thread, and reports the move once it is done: a polite announcement and a notice of
/// the files moved, which offers Undo, and a prompt listing each file that stayed and why.
pub(super) fn pump(library: &mut Library, dialogs: &mut DialogHost, words: &LibraryWords, format: &Format) {
    if let Some(plan) = library.trash.waiting.take() {
        let state = library.activation.state_arc();
        if plan.faces().any(|face| *state.face(face) == FaceState::Pending) {
            library.trash.waiting = Some(plan);
        } else {
            start(library, plan, &state, words);
        }
    }
    let Some((receiver, _)) = &library.trash.moving else { return };
    let Moved { moved, mut stayed, back } = match receiver.try_recv() {
        Err(TryRecvError::Empty) => return,
        Ok(done) => done,
        Err(TryRecvError::Disconnected) => Moved { moved: 0, stayed: Vec::new(), back: Vec::new() },
    };
    if let Some((_, before)) = library.trash.moving.take() {
        stayed.splice(0..0, before);
    }
    if moved > 0 {
        let done = per_os(&words.trash_done, &words.trash_done_windows).text(moved as u64, &format.integer(moved as u64));
        announce(&library.repaint, done.to_string(), Politeness::Polite);
        library.trash.done = Some((moved, back.len()));
    }
    library.trash.record.push(back);
    if !stayed.is_empty() {
        let count = stayed.len() as u64;
        let prompt = StandardPrompt::custom(words.trash_failed.text(count, &format.integer(count))).title(words.trash_failed_title.clone());
        dialogs.open(prompt.lines(file_lines(words, &stayed)));
    }
}

/// A line for each of `files` with the reason it is listed.
fn file_lines(words: &LibraryWords, files: &[(PathBuf, String)]) -> Vec<Label> {
    let line =
        |(path, why): &(PathBuf, String)| words.trash_failed_file.fill(&[("file", path.display().to_string().as_str()), ("reason", why.as_str())]);
    files.iter().map(|file| Label::from(line(file).to_string())).collect()
}

/// Puts the files of the last move Undo can take back into their folders, where the folder
/// watcher finds them, and says how it went: a polite announcement of the files put back, and a
/// prompt listing each file that was not and why. Files that failed for another reason than
/// leaving the trash stay on the record, so Undo can try them again.
pub(super) fn undo(library: &mut Library, dialogs: &mut DialogHost, words: &LibraryWords, format: &Format) {
    let Some(files) = library.trash.record.take_last() else { return };
    library.trash.done = None;
    let gone = per_os(&words.trash_gone, &words.trash_gone_windows).as_str().to_owned();
    let (mut back, mut failed, mut again) = (0_u64, Vec::new(), Vec::new());
    for entry in files {
        match put_back(&entry) {
            Ok(_) => back += 1,
            Err(NotBack::Gone) => failed.push((entry.from, gone.clone())),
            Err(NotBack::Failed(why)) => {
                failed.push((entry.from.clone(), why));
                again.push(entry);
            }
        }
    }
    library.trash.record.push(again);
    if back > 0 {
        announce(&library.repaint, words.trash_put_back.text(back, &format.integer(back)).to_string(), Politeness::Polite);
    }
    if !failed.is_empty() {
        let count = failed.len() as u64;
        let prompt = StandardPrompt::custom(words.trash_undo_failed.text(count, &format.integer(count))).title(words.trash_undo_title.clone());
        dialogs.open(prompt.lines(file_lines(words, &failed)));
    }
}

/// The notice of the last move to the trash, with Undo when it can put files back.
pub(super) fn notices(ui: &mut Ui, library: &mut Library, words: &LibraryWords) {
    let Some((moved, back)) = library.trash.done else { return };
    let env = Env::of(ui);
    let format = env.format();
    let count = |n: usize| (n as u64, format.integer(n as u64));
    let (n, text) = count(moved);
    let mut notice = Notice::new(Tone::Good, per_os(&words.trash_done, &words.trash_done_windows).text(n, &text)).layout(NoticeLayout::Bar);
    if back > 0 {
        notice = notice.action(NoticeAction::new(words.trash_undo.clone()));
    }
    if back > 0 && back < moved {
        let (n, text) = count(back);
        notice = notice.lines(vec![words.trash_undo_some.text(n, &text).to_string()]);
    }
    let out = notice.dismiss().show(ui);
    if out.action == Some(0) {
        library.ask(Action::UndoTrash);
    } else if out.dismissed {
        library.trash.done = None;
    }
}

/// Moves the files of `plan` whose fonts the system no longer holds, as `state` says, on a thread
/// of its own; the files with a font still active stay.
fn start(library: &mut Library, plan: Plan, state: &craft_font_activation::ActivationState, words: &LibraryWords) {
    let held = |faces: &[FaceId]| faces.iter().any(|&face| matches!(state.face(face), FaceState::Active | FaceState::Implied));
    let (busy, free): (Vec<_>, Vec<_>) = plan.files.into_iter().partition(|(_, faces)| held(faces));
    let still_active = words.trash_still_active.as_str().to_owned();
    let stayed: Stayed = busy.into_iter().map(|(path, _)| (path, still_active.clone())).collect();
    let (send, receive) = mpsc::channel();
    let trasher = Arc::clone(&library.trash.trasher);
    let wake = library.repaint.clone();
    let paths: Vec<PathBuf> = free.into_iter().map(|(path, _)| path).collect();
    let (on_thread, thread_send) = (paths.clone(), send.clone());
    let spawned = std::thread::Builder::new().name("font-trash".into()).spawn(move || {
        let _ = thread_send.send(move_all(trasher.as_ref(), on_thread));
        wake.request_repaint();
    });
    if let Err(e) = spawned {
        log::warn!("moving fonts to the trash on the window's thread: {e}");
        let _ = send.send(move_all(library.trash.trasher.as_ref(), paths));
    }
    library.trash.moving = Some((receive, stayed));
}

/// Moves each of `paths` to the trash with `trasher`: how many moved, each that stayed with the
/// reason, and the moved files Undo can reach in the trash.
fn move_all(trasher: &dyn Trasher, paths: Vec<PathBuf>) -> Moved {
    let mut done = Moved { moved: 0, stayed: Vec::new(), back: Vec::new() };
    let results = trasher.trash(&paths);
    for (path, result) in paths.into_iter().zip(results) {
        match result {
            Ok(trashed) => {
                done.moved += 1;
                done.back.extend(trashed.filter(Trashed::reachable));
            }
            Err(why) => done.stayed.push((path, why)),
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::flow_tests::temp_folder;

    #[test]
    fn the_record_outlasts_the_session_without_the_files_that_left_the_trash() {
        let (folder, bin) = (temp_folder("trash-record"), temp_folder("trash-record-bin"));
        let file = folder.0.join(RECORD_FILE);
        let entry = |name: &str| Trashed { from: folder.0.join(name), at: bin.0.join(name), info: None };
        std::fs::write(bin.0.join("kept.ttf"), "font").expect("a file is in the trash");
        let mut record = Record::open(file.clone());
        record.push(vec![entry("kept.ttf"), entry("emptied.ttf")]);
        record.push(vec![entry("also-emptied.ttf")]);

        let reopened = Record::open(file);
        assert_eq!(reopened.moves, [vec![entry("kept.ttf")]], "only the file still in the trash is kept");
    }
}
