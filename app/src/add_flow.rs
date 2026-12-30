//! The Add window's staged state and its final confirmation, outside the
//! window code so tests can run the real locking.

use crate::commands::{self, CmdError, StagedAdd};
use crate::engine::{AddOptions, Backend, Engine, Priority, TorrentLimits};
use crate::instance::LaunchItem;
use crate::lockcheck::{self, Lock};
use crate::peersession::{
    is_padding_path, magnet_trackers, torrent_is_private, torrent_trackers, ListedFile,
    PeerSession, Source,
};
use crate::store::{ContentLayout, Store};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// What the Add window is adding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingSource {
    Magnet(String),
    File(String),
    Torrent { name: String, bytes: Vec<u8> },
}

impl PendingSource {
    /// A .torrent file can be gone by the time its turn comes.
    pub fn check(&self) -> Result<(), CmdError> {
        match self {
            Self::File(path) if !Path::new(path).is_file() => Err(refused(format!(
                "The .torrent file {path} is no longer there"
            ))),
            _ => Ok(()),
        }
    }
}

/// One thing for the Add window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddItem {
    pub source: PendingSource,
    /// Preset content layout of a feed or search download, whose file list is
    /// fetched only after the first Add.
    pub layout: Option<ContentLayout>,
}

/// How many items the queue takes, the open one included. They are saved, so
/// there has to be a limit; what was taken is never dropped again.
pub const MAX_WAITING: usize = 100;

pub fn refused_text(count: usize) -> String {
    let refused = match count {
        1 => "one more was".to_owned(),
        n => format!("{n} more were"),
    };
    format!("{MAX_WAITING} links wait to be added already, so {refused} not kept")
}

/// What waits, as it is saved for the next start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingAdds {
    pub items: Vec<AddItem>,
    /// For the first item.
    #[serde(default)]
    pub choices: Option<AddChoices>,
}

impl From<Vec<AddItem>> for WaitingAdds {
    fn from(items: Vec<AddItem>) -> Self {
        Self {
            items,
            choices: None,
        }
    }
}

/// The Add window shows one item at a time; the others wait here, in order.
#[derive(Default)]
pub struct AddQueue {
    open: Option<AddItem>,
    waiting: VecDeque<AddItem>,
    /// For the first waiting item, when locking closed its window.
    choices: Option<AddChoices>,
    unsaved: bool,
}

impl AddQueue {
    /// What still waited when the app was closed.
    pub fn restored(saved: impl Into<WaitingAdds>) -> Self {
        let WaitingAdds { items, choices } = saved.into();
        Self {
            choices: choices
                .filter(|_| !items.is_empty())
                .map(AddChoices::for_next_start),
            waiting: items.into(),
            ..Self::default()
        }
    }

    /// Take an item, unless it is open or waits already. False: too many wait.
    pub fn offer(&mut self, item: AddItem) -> bool {
        if self.open.as_ref() == Some(&item) || self.waiting.contains(&item) {
            return true;
        }
        if self.waiting.len() + usize::from(self.open.is_some()) >= MAX_WAITING {
            return false;
        }
        self.waiting.push_back(item);
        self.unsaved = true;
        true
    }

    /// The app closes before it could open these: they wait for the next start,
    /// after the item that is open now with its `choices`. Returns how many did
    /// not fit.
    pub fn keep(&mut self, launched: Vec<LaunchItem>, choices: Option<AddChoices>) -> usize {
        self.put_back(choices);
        let sources = launched.into_iter().map(|item| match item {
            LaunchItem::Magnet(link) => PendingSource::Magnet(link),
            LaunchItem::TorrentFile(path) => {
                PendingSource::File(path.to_string_lossy().into_owned())
            }
        });
        sources
            .filter(|source| {
                let source = source.clone();
                !self.offer(AddItem {
                    source,
                    layout: None,
                })
            })
            .count()
    }

    /// The items to save for the next start, if they changed since the last call.
    pub fn to_save(&mut self) -> Option<WaitingAdds> {
        std::mem::take(&mut self.unsaved).then(|| WaitingAdds {
            items: self.waiting.iter().cloned().collect(),
            choices: self.choices.clone().map(AddChoices::for_next_start),
        })
    }

    pub fn save_failed(&mut self) {
        self.unsaved = true;
    }

    /// The item to open now, if any, with what was already chosen for it: only
    /// one is open, and none while locked.
    pub fn open_next(&mut self, locked: bool) -> Option<(AddItem, Option<AddChoices>)> {
        if locked || self.open.is_some() {
            return None;
        }
        let item = self.waiting.pop_front()?;
        self.unsaved = true;
        self.open = Some(item.clone());
        Some((item, self.choices.take()))
    }

    pub fn open(&self) -> Option<&AddItem> {
        self.open.as_ref()
    }

    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// The open item was added or cancelled.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// The app gets locked: the open item comes first again after unlocking.
    pub fn put_back(&mut self, choices: Option<AddChoices>) {
        if let Some(item) = self.open.take() {
            self.waiting.push_front(item);
            self.choices = choices;
            self.unsaved = true;
        }
    }
}

/// What the user had already chosen in the Add window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddChoices {
    pub dest: AddDestination,
    pub group: String,
    /// The file list with its ticks, once there is one.
    pub files: Option<FileDialogState>,
}

impl AddChoices {
    /// Nobody goes on fetching a file list after a restart: it starts again.
    fn for_next_start(mut self) -> Self {
        self.files = self.files.filter(|state| {
            let count = state.files.len();
            !state.fetching
                && !matches!(state.kind, FileDialogKind::Edit { .. })
                && (state.checked.len(), state.priority.len()) == (count, count)
        });
        self
    }
}

/// Destination and start choices read from the Add window at confirm time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddDestination {
    pub dir: String,
    pub paused: bool,
    pub layout: ContentLayout,
    #[serde(default)]
    pub extras: AddExtras,
}

/// The optional settings of the Add window, as typed. All default to "leave it".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddExtras {
    pub priority: Priority,
    pub tags: Vec<String>,
    /// Name typed for a tag that does not exist yet; several go with commas.
    pub new_tag: String,
    /// Stop seeding at this ratio; empty follows the global goal.
    pub ratio: String,
    /// Stop seeding after this many minutes; empty follows the global goal.
    pub seed_minutes: String,
    /// Download pieces in order; `None` follows the global setting.
    pub sequential: Option<bool>,
}

impl AddExtras {
    /// The ticked tags and the typed ones.
    pub fn tag_names(&self) -> Vec<String> {
        let typed = self.new_tag.split(',');
        let mut names: Vec<String> = Vec::new();
        for name in self.tags.iter().map(String::as_str).chain(typed) {
            let name = name.trim();
            if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                names.push(name.to_owned());
            }
        }
        names
    }

    /// This torrent's seeding goals, refused when not a usable number.
    pub fn limits(&self) -> Result<TorrentLimits, CmdError> {
        let ratio = match self.ratio.trim() {
            "" => 0.0,
            text => text
                .parse::<f32>()
                .ok()
                .filter(|r| (0.0..=1000.0).contains(r))
                .ok_or_else(|| refused("seeding ratio must be a number from 0 to 1000"))?,
        };
        let seed_minutes = match self.seed_minutes.trim() {
            "" => 0,
            text => text
                .parse::<u32>()
                .ok()
                .filter(|m| *m <= 525_600)
                .ok_or_else(|| refused("seeding time must be whole minutes, up to 525600"))?,
        };
        Ok(TorrentLimits {
            ratio,
            seed_minutes,
            ..Default::default()
        })
    }
}

impl AddDestination {
    /// `opts` with everything chosen for this add.
    fn apply(&self, mut opts: AddOptions) -> Result<AddOptions, CmdError> {
        opts.paused = self.paused;
        opts.layout = self.layout;
        opts.priority = self.extras.priority;
        opts.limits = self.extras.limits()?;
        opts.sequential = self.extras.sequential;
        Ok(opts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileDialogKind {
    NewFile {
        bytes: Vec<u8>,
        id: String,
        dir: String,
        paused: bool,
    },
    NewMagnet {
        id: String,
        link: String,
        dir: String,
        paused: bool,
        tries: u8,
        /// Which staging this is, from `next_generation`: file lists asked
        /// for by another one are dropped. Counted anew in every run.
        #[serde(skip, default = "next_generation")]
        generation: u64,
    },
    Edit {
        id: String,
        /// `Engine::generation` when the window opened.
        generation: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDialogState {
    pub kind: FileDialogKind,
    pub files: Vec<ListedFile>,
    pub checked: Vec<bool>,
    // Per-file download class: 2 = high (first), 1 = normal, 0 = low (last).
    pub priority: Vec<u8>,
    pub fetching: bool,
}

pub const FETCHING_FILE_LIST: &str = "fetching file list…";

/// The "Choose files" window of a listed torrent, as its files are chosen now.
/// `None` while its files are not known.
pub fn edit_files<B: Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<Option<FileDialogState>, CmdError> {
    let details = engine.file_details(id)?;
    if details.is_empty() {
        return Ok(None);
    }
    let checked: Vec<bool> = details.iter().map(|f| f.included).collect();
    let files: Vec<ListedFile> = details
        .into_iter()
        .map(|f| ListedFile {
            index: f.index,
            path: f.name,
            len: f.size,
        })
        .collect();
    let order = engine.file_priorities(id)?.unwrap_or_default();
    Ok(Some(FileDialogState {
        kind: FileDialogKind::Edit {
            id: id.to_owned(),
            generation: engine.generation(id).unwrap_or_default(),
        },
        priority: commands::priority_levels(&files, &checked, &order),
        checked,
        files,
        fetching: false,
    }))
}

/// Save what was chosen in the "Choose files" window.
pub fn apply_files<B: Backend>(
    engine: &mut Engine<B>,
    state: &FileDialogState,
) -> Result<(), CmdError> {
    let FileDialogKind::Edit { id, generation } = &state.kind else {
        return Ok(());
    };
    engine.ensure_same(id, *generation)?;
    refuse_no_files(state)?;
    let ticked = state.checked.iter().enumerate().filter(|(_, on)| **on);
    commands::set_only_files(engine, id, ticked.map(|(i, _)| i).collect())?;
    // Without levels an order is only set to replace an earlier one.
    if state.priority.iter().any(|p| *p != 1) || engine.file_priorities(id)?.is_some() {
        let order = commands::priority_order(&state.files, &state.checked, &state.priority);
        commands::set_file_priorities(engine, id, order)?;
    }
    Ok(())
}

/// Status line after the file list finishes, unless another message replaced it.
pub fn cleared_fetch_status(current: &str) -> Option<&'static str> {
    (current == FETCHING_FILE_LIST).then_some("")
}

pub fn next_generation() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// What a resolved file list did to the Add window.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    Ignored,
    Listed,
    /// The last try failed for this link; Add downloads everything.
    GaveUp(String),
}

/// Hand a resolve result to the staged magnet that asked for it.
pub fn apply_resolved(
    staged: Option<&mut FileDialogState>,
    generation: u64,
    result: Result<Vec<ListedFile>, String>,
    warn_risky: bool,
) -> Resolved {
    let Some(state) = staged.filter(|s| s.fetching) else {
        return Resolved::Ignored;
    };
    let FileDialogKind::NewMagnet {
        link,
        tries,
        generation: current,
        ..
    } = &state.kind
    else {
        return Resolved::Ignored;
    };
    if *current != generation {
        return Resolved::Ignored;
    }
    match result {
        Ok(files) if !files.is_empty() => {
            state.checked = crate::quiet::default_checked(&files, warn_risky);
            state.priority = vec![1; files.len()];
            state.files = files;
            state.fetching = false;
            Resolved::Listed
        }
        _ if *tries >= 8 => {
            let link = link.clone();
            state.fetching = false;
            Resolved::GaveUp(link)
        }
        _ => Resolved::Ignored,
    }
}

/// A second copy of a listed torrent that knows trackers the first does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerOffer {
    pub id: String,
    pub name: String,
    pub trackers: Vec<String>,
}

/// What to offer when `source` is already listed. `None` when it is new, has
/// nothing to add, or either copy is private.
pub fn tracker_offer<B: crate::engine::Backend>(
    engine: &Engine<B>,
    source: &PendingSource,
) -> Option<TrackerOffer> {
    let (ids, offered) = match source {
        PendingSource::Magnet(link) => {
            let (id, _) = commands::decode_magnet(link).ok()?;
            (vec![id], magnet_trackers(link))
        }
        PendingSource::File(path) => torrent_offer(&std::fs::read(path).ok()?)?,
        PendingSource::Torrent { bytes, .. } => torrent_offer(bytes)?,
    };
    let jobs = engine.jobs();
    let job = jobs.into_iter().find(|j| ids.contains(&j.id))?;
    let trackers = engine.new_trackers(&job.id, &offered);
    if trackers.is_empty() {
        return None;
    }
    Some(TrackerOffer {
        id: job.id,
        name: job.name,
        trackers,
    })
}

/// The hashes a .torrent may be listed under, and its trackers.
fn torrent_offer(bytes: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    if torrent_is_private(bytes) {
        return None;
    }
    let meta = librqbit::torrent_from_bytes(bytes).ok()?;
    let mut ids = vec![meta.info_hash.as_string()];
    ids.extend(
        meta.info_hash_v2
            .map(|v2| v2.truncate_for_dht().as_string()),
    );
    Some((ids, torrent_trackers(bytes)))
}

/// What adding several links did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BatchAdded {
    pub added: Vec<String>,
    /// Link and reason.
    pub failed: Vec<(String, String)>,
}

impl BatchAdded {
    pub fn summary(&self) -> String {
        let added = match self.added.len() {
            1 => "Added 1 torrent".to_owned(),
            n => format!("Added {n} torrents"),
        };
        match self.failed.as_slice() {
            [] => added,
            [(link, why)] => format!(
                "{added}; {} was not added: {why}",
                commands::add_summary(link, false)
            ),
            [(_, why), ..] => {
                format!("{added}; {} were not added: {why}", self.failed.len())
            }
        }
    }
}

/// Check the download folder and create it.
pub fn prepare_folder(dest: &AddDestination) -> Result<(), CmdError> {
    if dest.dir.trim().is_empty() {
        return Err(refused("download folder must be non-empty"));
    }
    std::fs::create_dir_all(&dest.dir).map_err(|e| refused(format!("cannot create folder: {e}")))
}

/// Add reviewed magnet links with every file. One that cannot be added does
/// not stop the others. The engine is free between two links.
pub fn add_batch(
    engine: &Mutex<Engine<PeerSession>>,
    links: &[String],
    dest: &AddDestination,
) -> BatchAdded {
    let mut done = BatchAdded::default();
    for link in links {
        let mut engine = lockcheck::lock(Lock::Engine, engine);
        let added = commands::check_magnet_new(&engine, link).and_then(|id| {
            let source = Source::Magnet { link: link.clone() };
            engine.backend().remember_source(&id, source);
            let opts = dest.apply(AddOptions::default())?;
            commands::add_magnet_with(&mut engine, link, &dest.dir, opts)
        });
        match added {
            Ok(id) => done.added.push(id),
            Err(e) => done.failed.push((link.clone(), e.message)),
        }
    }
    done
}

fn refused(message: impl Into<String>) -> CmdError {
    CmdError::new("add", message)
}

/// Without any file the torrent would sit in the list and never download.
/// Padding is not shown, so it does not count. A list that is not known is fine.
fn refuse_no_files(state: &FileDialogState) -> Result<(), CmdError> {
    let mut files = state.files.iter().zip(&state.checked);
    if state.files.is_empty() || files.any(|(f, on)| *on && !is_padding_path(&f.path)) {
        return Ok(());
    }
    Err(refused("tick at least one file"))
}

/// Something else, such as a feed, may have added it since it was staged.
/// Said before its remembered source is replaced.
fn refuse_listed(engine: &Engine<PeerSession>, id: &str) -> Result<(), CmdError> {
    if engine.has_job(id) {
        return Err(refused("already in list"));
    }
    Ok(())
}

/// Add a single-file .torrent that `stage_torrent` let through.
pub fn add_single(
    engine: &Mutex<Engine<PeerSession>>,
    id: &str,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<(), CmdError> {
    let mut engine = lockcheck::lock(Lock::Engine, engine);
    refuse_listed(&engine, id)?;
    let source = Source::TorrentBytes {
        bytes: bytes.to_vec(),
    };
    engine.backend().remember_source(id, source);
    let opts = dest.apply(AddOptions::default())?;
    commands::commit_torrent_bytes_with(&mut engine, bytes, &dest.dir, opts)?;
    Ok(())
}

/// What confirming a .torrent did.
#[derive(Debug, PartialEq, Eq)]
pub enum Confirmed {
    /// Staged until its files are chosen.
    PickFiles,
    Added(String),
}

/// First confirmation of a .torrent. It takes every lock it needs itself, so the
/// caller holds none: a guard held around this call froze the app.
pub fn confirm_torrent(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<Confirmed, CmdError> {
    match stage_torrent(engine, store, files, bytes, dest)? {
        StagedAdd::PickFiles { .. } => Ok(Confirmed::PickFiles),
        StagedAdd::Single { id } => {
            add_single(engine, &id, bytes, dest)?;
            Ok(Confirmed::Added(id))
        }
    }
}

/// List a .torrent's files as soon as the Add window opens, one file or many,
/// so they are seen before anything is added. `false`: it cannot be listed, and
/// Add says why.
pub fn stage_on_open(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    bytes: &[u8],
    dest: &AddDestination,
) -> bool {
    match stage_torrent(engine, store, files, bytes, dest) {
        Ok(StagedAdd::PickFiles { .. }) => true,
        Ok(StagedAdd::Single { id }) => {
            let Ok(listed) = crate::peersession::list_files_from_bytes(bytes) else {
                return false;
            };
            *lockcheck::lock(Lock::Files, files) = Some(FileDialogState {
                kind: FileDialogKind::NewFile {
                    bytes: bytes.to_vec(),
                    id,
                    dir: dest.dir.clone(),
                    paused: dest.paused,
                },
                // The only file is what was asked for.
                checked: vec![true; listed.len()],
                priority: vec![1; listed.len()],
                files: listed,
                fetching: false,
            });
            true
        }
        Err(_) => false,
    }
}

/// A multi-file .torrent is staged; a single-file one comes back to be added.
fn stage_torrent(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<StagedAdd, CmdError> {
    let engine = lockcheck::lock(Lock::Engine, engine);
    let store = lockcheck::lock(Lock::Store, store);
    let staged = commands::stage_torrent_bytes(&engine, bytes)?;
    if let StagedAdd::PickFiles { id, files: listed } = &staged {
        let settings = store.load_settings().ok();
        let warn = settings.as_ref().is_none_or(|s| s.quiet.warn_suspicious);
        let mut checked = crate::quiet::default_checked(listed, warn);
        if let Some(settings) = &settings {
            settings.file_skip.untick(listed, &mut checked);
        }
        *lockcheck::lock(Lock::Files, files) = Some(FileDialogState {
            kind: FileDialogKind::NewFile {
                bytes: bytes.to_vec(),
                id: id.clone(),
                dir: dest.dir.clone(),
                paused: dest.paused,
            },
            checked,
            priority: vec![1; listed.len()],
            files: listed.clone(),
            fetching: false,
        });
    }
    Ok(staged)
}

/// Add what is staged. `page` is the open Add window as it reads now; without it
/// the choices made at staging apply. `Some(folder)` once the job is added; on
/// an error everything stays staged for another try.
pub fn commit_staged(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    page: Option<AddDestination>,
) -> Result<Option<String>, CmdError> {
    let mut engine = lockcheck::lock(Lock::Engine, engine);
    let store = lockcheck::lock(Lock::Store, store);
    let mut staged = lockcheck::lock(Lock::Files, files);
    let Some(state) = staged.as_ref() else {
        return Ok(None);
    };
    let (id, source, dir, paused) = match &state.kind {
        FileDialogKind::NewFile {
            bytes,
            id,
            dir,
            paused,
        } => {
            let bytes = bytes.clone();
            (id, Source::TorrentBytes { bytes }, dir, *paused)
        }
        FileDialogKind::NewMagnet {
            id,
            link,
            dir,
            paused,
            ..
        } => {
            let link = link.clone();
            (id, Source::Magnet { link }, dir, *paused)
        }
        FileDialogKind::Edit { .. } => return Ok(None),
    };
    if state.fetching {
        return Err(refused("still fetching file list…"));
    }
    let dest = page.unwrap_or_else(|| AddDestination {
        dir: dir.clone(),
        paused,
        layout: commands::default_layout(&store),
        extras: AddExtras::default(),
    });
    refuse_listed(&engine, id)?;
    refuse_no_files(state)?;
    prepare_folder(&dest)?;
    let opts = dest.apply(commands::staged_add_options(
        &state.files,
        &state.checked,
        &state.priority,
        dest.paused,
    ))?;
    engine.backend().remember_source(id, source.clone());
    // A list that was never fetched is not a choice.
    if !state.files.is_empty() {
        engine.files_chosen(id);
    }
    match source {
        Source::TorrentBytes { bytes } => {
            commands::commit_torrent_bytes_with(&mut engine, &bytes, &dest.dir, opts)?
        }
        Source::Magnet { link } => commands::add_magnet_with(&mut engine, &link, &dest.dir, opts)?,
    };
    *staged = None;
    Ok(Some(dest.dir))
}
