slint::include_modules!();

use pixeltorrent::commands::{self, CmdError};
use pixeltorrent::engine::{Engine, EngineCaps, Job, JobState};
use pixeltorrent::peersession::{ListedFile, PeerSession, Source};
use pixeltorrent::rss::{self, NewLink, RealHttp};
use pixeltorrent::store::{CachedEntry, Feed, Settings, Store};
use pixeltorrent::trackers;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

// Lock order everywhere: engine, then store. The http client is only
// touched by the worker thread, so it needs no lock. The worker never
// holds a lock across a network fetch: snapshot feeds, fetch, commit,
// then intake under the engine lock alone.
struct Shared {
    engine: Mutex<Engine<PeerSession>>,
    store: Mutex<Store>,
    http: RealHttp,
    files: Mutex<Option<FileDialogState>>,
    files_window: Mutex<Option<slint::Weak<FilesWindow>>>,
    main_window: Mutex<Option<slint::Weak<Main>>>,
    add: Mutex<Option<(String, bool)>>,
    add_window: Mutex<Option<slint::Weak<AddWindow>>>,
    filter: Mutex<String>,
    selected: Mutex<Option<String>>,
}

enum FileDialogKind {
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
    },
    Edit {
        id: String,
    },
}

struct FileDialogState {
    kind: FileDialogKind,
    files: Vec<ListedFile>,
    checked: Vec<bool>,
    // Per-file download class: 2 = high (first), 1 = normal, 0 = low (last).
    priority: Vec<u8>,
    fetching: bool,
}

fn prio_label(p: u8) -> &'static str {
    match p {
        2 => "H",
        0 => "L",
        _ => "N",
    }
}

// Checked file ids, high priority first, filename order inside each class.
fn priority_order(state: &FileDialogState) -> Vec<usize> {
    let mut ids: Vec<usize> = state
        .checked
        .iter()
        .enumerate()
        .filter(|(_, c)| **c)
        .map(|(i, _)| i)
        .collect();
    ids.sort_by(|a, b| {
        let pa = state.priority.get(*a).copied().unwrap_or(1);
        let pb = state.priority.get(*b).copied().unwrap_or(1);
        pb.cmp(&pa)
            .then_with(|| state.files[*a].path.cmp(&state.files[*b].path))
    });
    ids
}

fn lock_engine(shared: &Arc<Shared>) -> MutexGuard<'_, Engine<PeerSession>> {
    shared.engine.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_store(shared: &Arc<Shared>) -> MutexGuard<'_, Store> {
    shared.store.lock().unwrap_or_else(|e| e.into_inner())
}

fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pixeltorrent")
}

fn fatal(msg: String) -> ! {
    eprintln!("pixeltorrent: {msg}");
    std::process::exit(1);
}

fn fmt_size(bytes: u64) -> String {
    const GB: u64 = 1_073_741_824;
    const MB: u64 = 1_048_576;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= 1024 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec >= 1_048_576 {
        format!("{:.1} MB/s", bytes_per_sec as f64 / 1_048_576.0)
    } else if bytes_per_sec >= 1024 {
        format!("{:.0} kB/s", bytes_per_sec as f64 / 1024.0)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

fn fmt_eta(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

fn state_text(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Active => "active",
        JobState::Paused => "paused",
        JobState::Done => "done",
        JobState::Error => "error",
    }
}

fn job_row(job: &Job) -> JobRow {
    let mut info = format!("{} · {:.1}%", state_text(&job.state), job.progress);
    if job.state == JobState::Active {
        info += &format!(
            " · {} down · {} up · {} peers",
            fmt_speed(job.down_speed),
            fmt_speed(job.up_speed),
            job.peers
        );
        if let Some(eta) = job.eta_secs {
            info += &format!(" · ETA {}", fmt_eta(eta));
        }
    }
    if let Some(e) = &job.error {
        info += &format!(" · {e}");
    }
    JobRow {
        id: job.id.clone().into(),
        name: job.name.clone().into(),
        progress: (job.progress / 100.0).clamp(0.0, 1.0),
        info: info.into(),
    }
}

fn jobs_model(jobs: &[Job]) -> ModelRc<JobRow> {
    ModelRc::new(Rc::new(VecModel::from(
        jobs.iter().map(job_row).collect::<Vec<_>>(),
    )))
}

fn remember_magnet(engine: &mut Engine<PeerSession>, link: &str) -> Result<String, String> {
    let magnet = librqbit::Magnet::parse(link).map_err(|e| e.to_string())?;
    let id = magnet
        .as_id20()
        .map(|id| id.as_string())
        .ok_or_else(|| "magnet has no v1 info hash".to_owned())?;
    engine.backend().remember_source(
        &id,
        Source::Magnet {
            link: link.to_owned(),
        },
    );
    Ok(id)
}

fn files_title_for(kind: &FileDialogKind) -> &'static str {
    match kind {
        FileDialogKind::Edit { .. } => "Choose files to keep",
        _ => "Choose files to download",
    }
}

fn push_files_to_add(w: &AddWindow, state: &FileDialogState) {
    let rows: Vec<FileRow> = state
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| FileRow {
            index: i as i32,
            path: f.path.clone().into(),
            size: fmt_size(f.len).into(),
            priority: prio_label(state.priority.get(i).copied().unwrap_or(1)).into(),
            checked: state.checked.get(i).copied().unwrap_or(false),
        })
        .collect();
    w.set_files(ModelRc::new(Rc::new(VecModel::from(rows))));
    let total: u64 = state
        .files
        .iter()
        .enumerate()
        .filter(|(i, _)| state.checked.get(*i).copied().unwrap_or(false))
        .map(|(_, f)| f.len)
        .sum();
    w.set_files_selected_size(format!("selected: {}", fmt_size(total)).into());
    w.set_files_fetching(state.fetching);
    w.set_files_visible(true);
}

fn push_files_to_ui(w: &FilesWindow, state: &FileDialogState) {
    let rows: Vec<FileRow> = state
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| FileRow {
            index: i as i32,
            path: f.path.clone().into(),
            size: fmt_size(f.len).into(),
            priority: prio_label(state.priority.get(i).copied().unwrap_or(1)).into(),
            checked: state.checked.get(i).copied().unwrap_or(false),
        })
        .collect();
    w.set_files(ModelRc::new(Rc::new(VecModel::from(rows))));
    let total: u64 = state
        .files
        .iter()
        .enumerate()
        .filter(|(i, _)| state.checked.get(*i).copied().unwrap_or(false))
        .map(|(_, f)| f.len)
        .sum();
    w.set_files_selected_size(format!("selected: {}", fmt_size(total)).into());
    w.set_files_fetching(state.fetching);
    w.set_files_title(files_title_for(&state.kind).into());
}

fn lock_files(shared: &Arc<Shared>) -> MutexGuard<'_, Option<FileDialogState>> {
    shared.files.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_files_window(shared: &Arc<Shared>) -> MutexGuard<'_, Option<slint::Weak<FilesWindow>>> {
    shared
        .files_window
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn lock_main(shared: &Arc<Shared>) -> MutexGuard<'_, Option<slint::Weak<Main>>> {
    shared.main_window.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_add(shared: &Arc<Shared>) -> MutexGuard<'_, Option<(String, bool)>> {
    shared.add.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_filter(shared: &Arc<Shared>) -> MutexGuard<'_, String> {
    shared.filter.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_selected(shared: &Arc<Shared>) -> MutexGuard<'_, Option<String>> {
    shared.selected.lock().unwrap_or_else(|e| e.into_inner())
}

// Worker-to-UI details payload for the selected torrent only.
enum DetailUpdate {
    None,
    Gone,
    Show(String, DetailView),
}

// Plain-data details for the selected torrent. None when the id is gone.
struct DetailView {
    general: String,
    peers: Vec<DetailPeerRow>,
    files: Vec<DetailFileRow>,
}

fn detail_view(engine: &Engine<PeerSession>, id: &str) -> Option<DetailView> {
    let d = commands::details_job(engine, id).ok()?;
    let j = &d.job;
    let mut general = format!(
        "{} [{}]\nsize {} · {:.1}%",
        j.name,
        state_text(&j.state),
        fmt_size(j.size_bytes),
        j.progress
    );
    if j.state == JobState::Active {
        general += &format!(
            "\n{} down · {} up · {} peers",
            fmt_speed(j.down_speed),
            fmt_speed(j.up_speed),
            j.peers
        );
        if let Some(eta) = j.eta_secs {
            general += &format!(" · ETA {}", fmt_eta(eta));
        }
    }
    general += &format!(
        "\nuploaded {} · save dir: {}",
        fmt_size(d.uploaded_total),
        d.save_dir
    );
    let peers = d
        .peers
        .iter()
        .map(|p| DetailPeerRow {
            addr: p.addr.clone().into(),
            client: p.client.clone().into(),
            info: format!(
                "{} down · {} up",
                fmt_size(p.downloaded_bytes),
                fmt_size(p.uploaded_bytes)
            )
            .into(),
        })
        .collect();
    let files = d
        .files
        .iter()
        .map(|f| DetailFileRow {
            index: f.index as i32,
            name: f.name.clone().into(),
            info: format!(
                "{} · {:.0}% · {}",
                fmt_size(f.size),
                f.progress * 100.0,
                if f.included { "included" } else { "excluded" }
            )
            .into(),
            included: f.included,
        })
        .collect();
    Some(DetailView {
        general,
        peers,
        files,
    })
}

fn clear_details(w: &Main) {
    w.set_selected_id("".into());
    w.set_detail_general("".into());
    w.set_detail_peers(ModelRc::new(Rc::new(VecModel::from(
        Vec::<DetailPeerRow>::new(),
    ))));
    w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(
        Vec::<DetailFileRow>::new(),
    ))));
}

fn push_details(w: &Main, shared: &Arc<Shared>, engine: &Engine<PeerSession>, id: &str) {
    match detail_view(engine, id) {
        Some(v) => {
            w.set_selected_id(id.into());
            w.set_detail_general(v.general.into());
            w.set_detail_peers(ModelRc::new(Rc::new(VecModel::from(v.peers))));
            w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(v.files))));
            *lock_selected(shared) = Some(id.to_owned());
        }
        None => {
            clear_details(w);
            *lock_selected(shared) = None;
        }
    }
}

fn lock_add_window(shared: &Arc<Shared>) -> MutexGuard<'_, Option<slint::Weak<AddWindow>>> {
    shared.add_window.lock().unwrap_or_else(|e| e.into_inner())
}

fn hide_add_window(shared: &Arc<Shared>) {
    let win = lock_add_window(shared).clone().and_then(|w| w.upgrade());
    if let Some(win) = win {
        let _ = win.hide();
    }
    *lock_add_window(shared) = None;
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() + 1 {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One-line display name for the add window: file name, magnet dn=, or truncated hash.
fn add_summary(source: &str, is_file: bool) -> String {
    if is_file {
        std::path::Path::new(source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| source.to_owned())
    } else {
        let dn = source.split('&').find_map(|p| p.strip_prefix("dn="));
        let base = dn.unwrap_or(source);
        let decoded = percent_decode(&base.replace('+', " "));
        if decoded.chars().count() > 80 {
            format!("{}…", decoded.chars().take(80).collect::<String>())
        } else {
            decoded
        }
    }
    .chars()
    .take(120)
    .collect()
}

fn confirm_add(shared: &Arc<Shared>, source: String, is_file: bool, dir: String, paused: bool) {
    let Some(w) = lock_main(shared).clone().and_then(|m| m.upgrade()) else {
        return;
    };
    if source.trim().is_empty() || dir.trim().is_empty() {
        w.set_status("source and folder must be non-empty".into());
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        w.set_status(format!("cannot create folder: {e}").into());
        return;
    }
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    if is_file {
        let bytes = match std::fs::read(&source) {
            Ok(b) => b,
            Err(_) => {
                w.set_status("unreadable .torrent file".into());
                return;
            }
        };
        match commands::stage_torrent_bytes(&engine, &bytes) {
            Ok(commands::StagedAdd::PickFiles { id, files }) => {
                *lock_files(shared) = Some(FileDialogState {
                    kind: FileDialogKind::NewFile {
                        bytes,
                        id,
                        dir: dir.clone(),
                        paused,
                    },
                    checked: vec![true; files.len()],
                    priority: vec![1; files.len()],
                    files,
                    fetching: false,
                });
                if let Some(a) = lock_add_window(shared).clone().and_then(|a| a.upgrade()) {
                    if let Some(state) = lock_files(shared).as_ref() {
                        push_files_to_add(&a, state);
                    }
                }
                w.set_status("".into());
                refresh(&w, &engine, &store);
            }
            Ok(commands::StagedAdd::Single { id }) => {
                engine.backend().remember_source(
                    &id,
                    Source::TorrentBytes {
                        bytes: bytes.clone(),
                    },
                );
                match commands::commit_torrent_bytes(&mut engine, &bytes, &dir, None) {
                    Ok(_) => {
                        finish_add(&w, &mut engine, &store, &dir, &id, paused);
                        hide_add_window(shared);
                        *lock_add(shared) = None;
                        refresh(&w, &engine, &store);
                    }
                    Err(e) => w.set_status(e.message.into()),
                }
            }
            Err(e) => w.set_status(e.message.into()),
        }
        return;
    }
    let id = match commands::check_magnet_new(&engine, &source) {
        Ok(id) => id,
        Err(e) => {
            w.set_status(e.message.into());
            return;
        }
    };
    if !stage_magnet(shared, &w, &store, &id, &source) {
        return;
    }
    refresh(&w, &engine, &store);
}

// Validates nothing: the caller checked the magnet already. Creates the
// fetching file-selection state and pushes it to the open Add window.
fn stage_magnet(shared: &Arc<Shared>, w: &Main, store: &Store, id: &str, source: &str) -> bool {
    // Stage only: the job is added on commit, so the file list, dir and
    // priorities are all chosen on this one page first.
    let dir = store
        .load_settings()
        .map(|s| commands::resolve_save_dir(&s, None))
        .unwrap_or_default();
    *lock_files(shared) = Some(FileDialogState {
        kind: FileDialogKind::NewMagnet {
            id: id.to_owned(),
            link: source.to_owned(),
            dir: dir.clone(),
            paused: false,
            tries: 0,
        },
        files: Vec::new(),
        checked: Vec::new(),
        priority: Vec::new(),
        fetching: true,
    });
    if let Some(a) = lock_add_window(shared).clone().and_then(|a| a.upgrade()) {
        if let Some(state) = lock_files(shared).as_ref() {
            push_files_to_add(&a, state);
        }
    }
    if let Ok(mut settings) = store.load_settings() {
        settings.last_used_dir = dir;
        if let Err(e) = store.save_settings(&settings) {
            w.set_status(format!("settings not saved: {e}").into());
            return false;
        }
    }
    w.set_magnet_link("".into());
    w.set_status("fetching file list…".into());
    true
}

fn commit_new_files(shared: &Arc<Shared>) {
    let Some(w) = lock_main(shared).clone().and_then(|m| m.upgrade()) else {
        return;
    };
    let waiting = matches!(
        lock_files(shared).as_ref(),
        Some(state) if state.fetching
    );
    if waiting {
        w.set_status("still fetching file list…".into());
        return;
    }
    let state = lock_files(shared).take();
    let Some(state) = state else { return };
    if matches!(state.kind, FileDialogKind::Edit { .. }) {
        *lock_files(shared) = Some(state);
        return;
    }
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    let prio: Option<Vec<usize>> = if state.priority.iter().any(|p| *p != 1) {
        Some(priority_order(&state))
    } else {
        None
    };
    let ok = match state {
        FileDialogState {
            kind:
                FileDialogKind::NewFile {
                    bytes,
                    id,
                    dir,
                    paused,
                },
            files,
            checked,
            ..
        } => {
            engine.backend().remember_source(
                &id,
                Source::TorrentBytes {
                    bytes: bytes.clone(),
                },
            );
            let only: HashSet<usize> = checked
                .iter()
                .enumerate()
                .filter(|(_, c)| **c)
                .map(|(i, _)| i)
                .collect();
            let select_all = only.len() == files.len();
            let only = (!select_all).then_some(only);
            match commands::commit_torrent_bytes(&mut engine, &bytes, &dir, only) {
                Ok(_) => {
                    finish_add(&w, &mut engine, &store, &dir, &id, paused);
                    if let Some(order) = prio {
                        if let Err(e) = commands::set_file_priorities(&mut engine, &id, order) {
                            w.set_status(e.message.into());
                            return;
                        }
                    }
                    true
                }
                Err(e) => {
                    w.set_status(e.message.into());
                    false
                }
            }
        }
        FileDialogState {
            kind:
                FileDialogKind::NewMagnet {
                    id,
                    link,
                    dir,
                    paused,
                    ..
                },
            files,
            checked,
            ..
        } => {
            if engine.jobs().iter().any(|j| j.id == id) {
                w.set_status("already in list".into());
                return;
            }
            // Dir and paused are live from the page when it is still open.
            let (dir, paused) = lock_add_window(shared)
                .clone()
                .and_then(|a| a.upgrade())
                .map(|a| (a.get_save_dir().to_string(), a.get_paused()))
                .unwrap_or((dir, paused));
            if dir.trim().is_empty() {
                w.set_status("download folder must be non-empty".into());
                return;
            }
            if let Err(e) = std::fs::create_dir_all(&dir) {
                w.set_status(format!("cannot create folder: {e}").into());
                return;
            }
            engine
                .backend()
                .remember_source(&id, Source::Magnet { link: link.clone() });
            match commands::add_magnet(&mut engine, &link, &dir) {
                Ok(_) => {
                    let only: HashSet<usize> = checked
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| **c)
                        .map(|(i, _)| i)
                        .collect();
                    let select_all = only.len() == files.len();
                    if !select_all {
                        if let Err(e) =
                            commands::set_only_files(&mut engine, &id, only.into_iter().collect())
                        {
                            w.set_status(e.message.into());
                            return;
                        }
                    }
                    if let Some(order) = prio {
                        if let Err(e) = commands::set_file_priorities(&mut engine, &id, order) {
                            w.set_status(e.message.into());
                            return;
                        }
                    }
                    finish_add(&w, &mut engine, &store, &dir, &id, paused);
                    true
                }
                Err(e) => {
                    w.set_status(e.message.into());
                    false
                }
            }
        }
        FileDialogState {
            kind: FileDialogKind::Edit { .. },
            ..
        } => false,
    };
    drop(engine);
    drop(store);
    if ok {
        hide_add_window(shared);
        *lock_add(shared) = None;
    }
    refresh_main(shared);
}

fn open_add_window(shared: &Arc<Shared>) {
    hide_add_window(shared);
    let stale = !matches!(
        lock_files(shared).as_ref(),
        Some(state) if matches!(state.kind, FileDialogKind::Edit { .. })
    );
    if stale {
        *lock_files(shared) = None;
    }
    let (source, is_file) = match lock_add(shared).clone() {
        Some(v) => v,
        None => return,
    };
    let store = lock_store(shared);
    let dir = store
        .load_settings()
        .map(|s| commands::resolve_save_dir(&s, None))
        .unwrap_or_default();
    drop(store);
    let win = AddWindow::new().expect("add window failed");
    win.set_source_summary(add_summary(&source, is_file).into());
    win.set_save_dir(dir.into());
    win.set_paused(false);
    win.set_files_visible(false);
    win.set_files_fetching(false);
    {
        let itself = win.as_weak();
        win.on_browse(move || {
            let Some(w) = itself.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_save_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_toggle_file(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            if !matches!(
                state.kind,
                FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
            ) {
                return;
            }
            let i = index as usize;
            if i < state.checked.len() {
                state.checked[i] = !state.checked[i];
                push_files_to_add(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cycle_priority(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            if !matches!(
                state.kind,
                FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
            ) {
                return;
            }
            let i = index as usize;
            if i < state.priority.len() {
                state.priority[i] = (state.priority[i] + 1) % 3;
                push_files_to_add(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_all_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(true);
            push_files_to_add(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_none_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(false);
            push_files_to_add(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cancel(move || {
            let Some(w) = itself.upgrade() else { return };
            let _ = lock_files(&shared).take();
            let _ = w.hide();
            *lock_add(&shared) = None;
            *lock_add_window(&shared) = None;
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_confirm(move || {
            let Some(w) = itself.upgrade() else { return };
            let staged = matches!(
                lock_files(&shared).as_ref(),
                Some(state) if matches!(
                    state.kind,
                    FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
                )
            );
            if staged {
                commit_new_files(&shared);
                return;
            }
            let dir = w.get_save_dir().to_string();
            let paused = w.get_paused();
            let (source, is_file) = match lock_add(&shared).clone() {
                Some(v) => v,
                None => return,
            };
            confirm_add(&shared, source, is_file, dir, paused);
        });
    }
    win.show().expect("add window show failed");
    *lock_add_window(shared) = Some(win.as_weak());
}

fn hide_files_window(shared: &Arc<Shared>) {
    let win = lock_files_window(shared).clone().and_then(|w| w.upgrade());
    if let Some(win) = win {
        let _ = win.hide();
    }
    *lock_files_window(shared) = None;
}

fn refresh_main(shared: &Arc<Shared>) {
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    let engine = lock_engine(shared);
    let store = lock_store(shared);
    refresh(&w, &engine, &store);
}

fn open_files_window(shared: &Arc<Shared>) {
    hide_files_window(shared);
    let win = FilesWindow::new().expect("files window failed");
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_toggle_file(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            let i = index as usize;
            if i < state.checked.len() {
                state.checked[i] = !state.checked[i];
                push_files_to_ui(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cycle_priority(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            let i = index as usize;
            if i < state.priority.len() {
                state.priority[i] = (state.priority[i] + 1) % 3;
                push_files_to_ui(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_all_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(true);
            push_files_to_ui(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_none_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(false);
            push_files_to_ui(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_files_cancel(move || {
            let Some(w) = itself.upgrade() else { return };
            let _ = lock_files(&shared).take();
            let _ = w.hide();
            *lock_files_window(&shared) = None;
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_files_confirm(move || {
            let Some(w) = itself.upgrade() else { return };
            let state = lock_files(&shared).take();
            let Some(state) = state else {
                let _ = w.hide();
                return;
            };
            let only: HashSet<usize> = state
                .checked
                .iter()
                .enumerate()
                .filter(|(_, c)| **c)
                .map(|(i, _)| i)
                .collect();
            let only = (only.len() != state.files.len()).then_some(only);
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let main = lock_main(&shared).clone().and_then(|m| m.upgrade());
            // This window only edits existing jobs now; always reapply the
            // order to clear a stale one.
            let order = priority_order(&state);
            let FileDialogKind::Edit { id } = state.kind else {
                let _ = w.hide();
                *lock_files_window(&shared) = None;
                return;
            };
            if let Err(e) = commands::set_only_files(
                &mut engine,
                &id,
                only.map(|o| o.into_iter().collect()).unwrap_or_default(),
            ) {
                if let Some(ref m) = main {
                    m.set_status(e.message.into());
                }
            } else {
                if let Err(e) = commands::set_file_priorities(&mut engine, &id, order) {
                    if let Some(ref m) = main {
                        m.set_status(e.message.into());
                    }
                }
                if let Some(ref m) = main {
                    m.set_status("".into());
                }
            }
            let _ = w.hide();
            *lock_files_window(&shared) = None;
            drop(engine);
            drop(store);
            refresh_main(&shared);
        });
    }
    if let Some(state) = lock_files(shared).as_ref() {
        push_files_to_ui(&win, state);
    }
    win.show().expect("files window show failed");
    *lock_files_window(shared) = Some(win.as_weak());
}

fn finish_add(
    w: &Main,
    engine: &mut Engine<PeerSession>,
    store: &Store,
    dir: &str,
    id: &str,
    paused: bool,
) {
    if paused {
        if let Err(e) = commands::pause_job(engine, id) {
            w.set_status(e.message.into());
            return;
        }
    }
    if let Ok(mut settings) = store.load_settings() {
        settings.last_used_dir = dir.to_owned();
        if let Err(e) = store.save_settings(&settings) {
            w.set_status(format!("added, but settings not saved: {e}").into());
            return;
        }
    }
    w.set_magnet_link("".into());
    w.set_status("".into());
}

fn refresh(window: &Main, engine: &Engine<PeerSession>, store: &Store) {
    window.set_jobs(jobs_model(&engine.jobs()));
    let mut problems = Vec::new();
    match store.load_feeds() {
        Ok(feeds) => {
            let rows: Vec<FeedRow> = feeds
                .iter()
                .map(|f| {
                    let mut spec = f.filter.clone();
                    for (label, value) in
                        [("ep", &f.episodes), ("must", &f.must), ("not", &f.must_not)]
                    {
                        if !value.trim().is_empty() {
                            if !spec.is_empty() {
                                spec.push(' ');
                            }
                            spec.push_str(&format!("{label}:{value}"));
                        }
                    }
                    if !f.rule_dir.trim().is_empty() {
                        if !spec.is_empty() {
                            spec.push(' ');
                        }
                        spec.push_str(&format!("dir:{}", f.rule_dir));
                    }
                    FeedRow {
                        id: f.id.clone().into(),
                        text: format!("{} [{}]", f.url, spec).into(),
                    }
                })
                .collect();
            window.set_feeds(ModelRc::new(Rc::new(VecModel::from(rows))));
        }
        Err(e) => problems.push(format!("feeds unreadable: {e}")),
    }
    match store.load_settings() {
        Ok(settings) => {
            window.set_save_path(settings.save_path.clone().into());
            window.set_poll_secs(settings.poll_secs.to_string().into());
            window.set_down_cap(settings.down_cap_kbps.to_string().into());
            window.set_up_cap(settings.up_cap_kbps.to_string().into());
            window.set_share_ratio(settings.share_ratio.to_string().into());
            window.set_tracker_url(settings.tracker_list_url.clone().into());
            window.set_caps_text(
                format!(
                    "per-torrent {} · total {} · max active {}",
                    settings.per_torrent_cap, settings.total_cap, settings.max_active
                )
                .into(),
            );
        }
        Err(e) => problems.push(format!("settings unreadable: {e}")),
    }
    if !problems.is_empty() {
        window.set_status(problems.join(" | ").into());
    }
}

fn apply_magnet(
    engine: &mut Engine<PeerSession>,
    link: &str,
    save_dir: &str,
) -> Result<(), String> {
    remember_magnet(engine, link)?;
    commands::add_magnet(engine, link, save_dir)
        .map(|_| ())
        .map_err(|e| e.message)
}

fn apply_torrent_bytes(
    engine: &mut Engine<PeerSession>,
    bytes: &[u8],
    save_dir: &str,
) -> Result<(), String> {
    let id = librqbit::torrent_from_bytes(bytes)
        .map(|m| m.info_hash.as_string())
        .map_err(|e| e.to_string())?;
    engine.backend().remember_source(
        &id,
        Source::TorrentBytes {
            bytes: bytes.to_vec(),
        },
    );
    commands::commit_torrent_bytes(engine, bytes, save_dir, None)
        .map(|_| ())
        .map_err(|e| e.message)
}

fn main() {
    let dir = data_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fatal(format!("cannot create data dir {}: {e}", dir.display()));
    }
    let store = match Store::open(&dir) {
        Ok(s) => s,
        Err(e) => fatal(format!("cannot open store: {e}")),
    };
    let mut settings = match store.load_settings() {
        Ok(s) => s,
        Err(e) => fatal(format!("cannot load settings: {e}")),
    };
    if settings.save_path.trim().is_empty() {
        settings.save_path = dir.join("downloads").to_string_lossy().into_owned();
        if let Err(e) = store.save_settings(&settings) {
            fatal(format!("cannot save settings: {e}"));
        }
    }
    if let Err(e) = std::fs::create_dir_all(&settings.save_path) {
        fatal(format!(
            "cannot create save path {}: {e}",
            settings.save_path
        ));
    }
    let backend = match PeerSession::new(settings.save_path.clone().into()) {
        Ok(b) => b,
        Err(e) => fatal(format!("cannot start torrent session: {e}")),
    };
    if let Ok(Some(raw)) = store.load_trackers() {
        backend.set_trackers(trackers::parse_tracker_list(&raw));
    }
    backend.apply_caps(settings.down_cap_kbps, settings.up_cap_kbps);
    let mut engine = Engine::new(backend, store, EngineCaps::from(&settings));
    engine.set_share_ratio(settings.share_ratio);
    if let Err(e) = engine.load_resumes() {
        eprintln!("pixeltorrent: skipping resume state: {e}");
    }
    let http = match RealHttp::new() {
        Ok(h) => h,
        Err(e) => fatal(format!("cannot start http client: {e}")),
    };
    let shared = Arc::new(Shared {
        engine: Mutex::new(engine),
        store: Mutex::new(
            Store::open(&dir).unwrap_or_else(|e| fatal(format!("cannot open store: {e}"))),
        ),
        http,
        files: Mutex::new(None),
        files_window: Mutex::new(None),
        main_window: Mutex::new(None),
        add: Mutex::new(None),
        add_window: Mutex::new(None),
        filter: Mutex::new(String::new()),
        selected: Mutex::new(None),
    });

    let window = Main::new().expect("slint window failed");
    *lock_main(&shared) = Some(window.as_weak());
    {
        let engine = lock_engine(&shared);
        let store = lock_store(&shared);
        refresh(&window, &engine, &store);
    }

    macro_rules! action {
        ($register:ident, $run:expr) => {{
            let weak = window.as_weak();
            let shared = shared.clone();
            window.$register(move |id| {
                let Some(w) = weak.upgrade() else { return };
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let id = id.to_string();
                match $run(&mut engine, &store, &id) {
                    Ok(()) => {
                        w.set_status("".into());
                        refresh(&w, &engine, &store);
                    }
                    Err(e) => w.set_status(e.message.into()),
                }
            });
        }};
    }
    action!(on_pause_job, |engine: &mut Engine<PeerSession>,
                           _: &Store,
                           id: &str| {
        commands::pause_job(engine, id)
    });
    action!(on_resume_job, |engine: &mut Engine<PeerSession>,
                            _: &Store,
                            id: &str| {
        commands::resume_job(engine, id)
    });
    action!(on_remove_job, |engine: &mut Engine<PeerSession>,
                            _: &Store,
                            id: &str| {
        commands::remove_job(engine, id, false)
    });
    action!(
        on_remove_job_data,
        |engine: &mut Engine<PeerSession>, _: &Store, id: &str| {
            commands::remove_job(engine, id, true)
        }
    );
    action!(on_move_job_up, |engine: &mut Engine<PeerSession>,
                             _: &Store,
                             id: &str| {
        commands::move_job_up(engine, id)
    });
    action!(on_move_job_down, |engine: &mut Engine<PeerSession>,
                               _: &Store,
                               id: &str| {
        commands::move_job_down(engine, id)
    });

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_magnet(move |link| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            if link.trim().is_empty() {
                w.set_status("magnet link is empty".into());
                return;
            }
            let id = {
                let engine = lock_engine(&shared);
                match commands::check_magnet_new(&engine, &link) {
                    Ok(id) => id,
                    Err(e) => {
                        w.set_status(e.message.into());
                        return;
                    }
                }
            };
            *lock_add(&shared) = Some((link.clone(), false));
            open_add_window(&shared);
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            if stage_magnet(&shared, &w, &store, &id, &link) {
                refresh(&w, &engine, &store);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_file(move || {
            let Some(_) = weak.upgrade() else { return };
            let picked = rfd::FileDialog::new()
                .add_filter("Torrent", &["torrent"])
                .pick_file();
            let Some(path) = picked else { return };
            *lock_add(&shared) = Some((path.to_string_lossy().into_owned(), true));
            open_add_window(&shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_files(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let id = id.to_string();
            let engine = lock_engine(&shared);
            match engine.file_list(&id) {
                Err(e) => {
                    let msg: CmdError = e.into();
                    w.set_status(msg.message.into());
                }
                Ok(None) => w.set_status("file list not available yet".into()),
                Ok(Some(files)) => {
                    if files.len() <= 1 {
                        w.set_status("single-file torrent: nothing to choose".into());
                        return;
                    }
                    let checked: Vec<bool> = match engine.selected_files(&id) {
                        Ok(Some(only)) => (0..files.len()).map(|i| only.contains(&i)).collect(),
                        _ => vec![true; files.len()],
                    };
                    *lock_files(&shared) = Some(FileDialogState {
                        kind: FileDialogKind::Edit { id },
                        checked,
                        priority: vec![1; files.len()],
                        files,
                        fetching: false,
                    });
                    open_files_window(&shared);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_save_dir(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_save_path(dir.to_string_lossy().into_owned().into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_feed(move |url, filter, episodes, must, must_not, rule_dir| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::add_feed(
                &store,
                url.as_ref(),
                filter.as_ref(),
                episodes.as_ref(),
                must.as_ref(),
                must_not.as_ref(),
                rule_dir.as_ref(),
            ) {
                Ok(_) => {
                    w.set_feed_url("".into());
                    w.set_feed_filter("".into());
                    w.set_feed_episodes("".into());
                    w.set_feed_must("".into());
                    w.set_feed_must_not("".into());
                    w.set_feed_rule_dir("".into());
                    w.set_status("".into());
                    refresh(&w, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_remove_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::remove_feed(&store, id.as_ref()) {
                Ok(_) => {
                    w.set_status("".into());
                    refresh(&w, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_job(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            push_details(&w, &shared, &engine, id.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_file(move |id, index, enabled| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            match commands::set_file_enabled(&mut engine, id.as_ref(), index as usize, enabled) {
                Ok(()) => {
                    w.set_status("".into());
                    push_details(&w, &shared, &engine, id.as_ref());
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_filter_changed(move |text| {
            *lock_filter(&shared) = text.to_string().to_lowercase();
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_settings(
            move |poll_secs, save_path, down_cap, up_cap, share_ratio, tracker_url| {
                let Some(w) = weak.upgrade() else { return };
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let outcome = (|| -> Result<(), CmdError> {
                    let parse_u64 = |field: &str, v: &str| -> Result<u64, CmdError> {
                        v.to_string().trim().parse().map_err(|_| CmdError {
                            code: "bad_settings".into(),
                            message: format!("{field}: must be a number"),
                        })
                    };
                    let parse_u32 = |field: &str, v: &str| -> Result<u32, CmdError> {
                        v.to_string().trim().parse().map_err(|_| CmdError {
                            code: "bad_settings".into(),
                            message: format!("{field}: must be a number"),
                        })
                    };
                    let parse_f32 = |field: &str, v: &str| -> Result<f32, CmdError> {
                        v.to_string().trim().parse().map_err(|_| CmdError {
                            code: "bad_settings".into(),
                            message: format!("{field}: must be a number"),
                        })
                    };
                    let mut settings: Settings = store.load_settings().map_err(CmdError::from)?;
                    settings.poll_secs = parse_u64("poll-secs", poll_secs.as_ref())?;
                    settings.save_path = save_path.to_string();
                    settings.down_cap_kbps = parse_u32("down-cap", down_cap.as_ref())?;
                    settings.up_cap_kbps = parse_u32("up-cap", up_cap.as_ref())?;
                    settings.share_ratio = parse_f32("share-ratio", share_ratio.as_ref())?;
                    settings.tracker_list_url = tracker_url.to_string();
                    commands::save_settings(&store, &settings)?;
                    engine
                        .backend()
                        .apply_caps(settings.down_cap_kbps, settings.up_cap_kbps);
                    engine.set_share_ratio(settings.share_ratio);
                    Ok(())
                })();
                match outcome {
                    Ok(_) => {
                        w.set_status("".into());
                        refresh(&w, &engine, &store);
                    }
                    Err(e) => w.set_status(e.message.into()),
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_search(move |query| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match commands::search_entries(&store, query.as_ref()) {
                Ok(hits) => {
                    let rows: Vec<SearchRow> = hits
                        .iter()
                        .map(|h| SearchRow {
                            title: h.title.clone().into(),
                            info: h.link.clone().into(),
                            link: h.link.clone().into(),
                        })
                        .collect();
                    w.set_search_hits(ModelRc::new(Rc::new(VecModel::from(rows))));
                    w.set_status("".into());
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_download_hit(move |link| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            if link.starts_with("magnet:") {
                *lock_add(&shared) = Some((link, false));
                open_add_window(&shared);
                return;
            }
            if !(link.starts_with("http://") || link.starts_with("https://")) {
                w.set_status("search hit is not a magnet or http(s) link".into());
                return;
            }
            let bytes = match shared.http.fetch_bytes(&link) {
                Ok(b) => b,
                Err(e) => {
                    w.set_status(format!("hit download failed: {e}").into());
                    return;
                }
            };
            let path = std::env::temp_dir().join(format!(
                "pt-hit-{}-{}.torrent",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            if let Err(e) = std::fs::write(&path, &bytes) {
                w.set_status(format!("hit download failed: {e}").into());
                return;
            }
            *lock_add(&shared) = Some((path.to_string_lossy().into_owned(), true));
            open_add_window(&shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        std::thread::spawn(move || {
            let mut tick: u64 = 0;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                let rows = {
                    let mut engine = lock_engine(&shared);
                    engine.tick();
                    let needle = lock_filter(&shared).clone();
                    engine
                        .jobs()
                        .iter()
                        .filter(|j| needle.is_empty() || j.name.to_lowercase().contains(&needle))
                        .map(job_row)
                        .collect::<Vec<_>>()
                };
                // Details for the selected id only: peer snapshots stay bounded.
                let detail = {
                    let engine = lock_engine(&shared);
                    let sel = lock_selected(&shared).clone();
                    match sel {
                        Some(id) => match detail_view(&engine, &id) {
                            Some(v) => DetailUpdate::Show(id, v),
                            None => DetailUpdate::Gone,
                        },
                        None => DetailUpdate::None,
                    }
                };
                let poll_secs = lock_store(&shared)
                    .load_settings()
                    .map(|s| s.poll_secs)
                    .unwrap_or(300)
                    .max(1);
                let mut problems = Vec::new();
                if tick.is_multiple_of(60) {
                    let mut engine = lock_engine(&shared);
                    if let Err(e) = engine.save_all() {
                        problems.push(format!("periodic save: {e}"));
                    }
                    let store = lock_store(&shared);
                    match trackers::refresh_if_needed(
                        &store,
                        &|url| shared.http.fetch_bytes(url),
                        rss::now_unix(),
                    ) {
                        Ok(Some(n)) => {
                            if let Ok(Some(raw)) = store.load_trackers() {
                                engine
                                    .backend()
                                    .set_trackers(trackers::parse_tracker_list(&raw));
                            }
                            problems.push(format!("trackers: refreshed {n}"));
                        }
                        Ok(None) => {}
                        Err(e) => problems.push(format!("trackers: {e}")),
                    }
                }
                // Magnet metadata resolves without a job. First try is immediate,
                // then every 15s, up to 8 tries (~2min); then give up and let
                // the commit download everything.
                let files_ready = {
                    let mut dlg = lock_files(&shared);
                    let want = match dlg.as_mut() {
                        Some(state) if state.fetching => match &mut state.kind {
                            FileDialogKind::NewMagnet { link, tries, .. }
                                if *tries == 0 || tick.is_multiple_of(15) =>
                            {
                                *tries += 1;
                                Some((link.clone(), *tries))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    match want {
                        Some((link, tries)) => {
                            let engine = lock_engine(&shared);
                            match engine.resolve_files(&link) {
                                Ok(files) if !files.is_empty() => {
                                    let state = dlg.as_mut().expect("checked above");
                                    state.files = files;
                                    state.checked = vec![true; state.files.len()];
                                    state.priority = vec![1; state.files.len()];
                                    state.fetching = false;
                                    true
                                }
                                _ if tries >= 8 => {
                                    let state = dlg.as_mut().expect("checked above");
                                    state.fetching = false;
                                    problems.push(format!(
                                        "could not fetch file list for {link:.60}… — Add will download everything"
                                    ));
                                    true
                                }
                                _ => false,
                            }
                        }
                        None => false,
                    }
                };
                if tick.is_multiple_of(poll_secs) {
                    let feeds: Vec<Feed> = lock_store(&shared).load_feeds().unwrap_or_default();
                    let mut pending: Vec<NewLink> = Vec::new();
                    for feed in &feeds {
                        match rss::fetch_one(&shared.http, feed, rss::now_unix()) {
                            Ok(fetched) => {
                                let keys: Vec<String> =
                                    fetched.fresh.iter().map(|item| item.key.clone()).collect();
                                let store = lock_store(&shared);
                                match rss::commit_feed(&store, &feed.id, fetched.seen, &keys) {
                                    Ok(true) => {
                                        let entries: Vec<CachedEntry> = fetched
                                            .all
                                            .iter()
                                            .map(|item| CachedEntry {
                                                title: item.title.clone(),
                                                link: item.link.clone(),
                                                time: item.time,
                                                key: item.key.clone(),
                                            })
                                            .collect();
                                        if let Err(e) = store.save_entry_cache(&feed.id, &entries) {
                                            problems.push(format!("feed {}: cache: {e}", feed.id));
                                        }
                                        if !fetched.baselining {
                                            pending.extend(fetched.fresh);
                                        }
                                    }
                                    Ok(false) => {}
                                    Err(e) => problems.push(format!("feed {}: save: {e}", feed.id)),
                                }
                            }
                            Err(e) => problems.push(format!("feed {}: {e}", feed.id)),
                        }
                    }
                    let mut ready: Vec<(&NewLink, Option<Vec<u8>>)> = Vec::new();
                    let mut failed: Vec<(String, String)> = Vec::new();
                    for item in &pending {
                        if item.link.starts_with("magnet:") {
                            ready.push((item, None));
                        } else {
                            match shared.http.fetch_bytes(&item.link) {
                                Ok(bytes) => ready.push((item, Some(bytes))),
                                Err(e) => {
                                    problems.push(format!("feed {}: {}", item.feed_id, e));
                                    failed.push((item.feed_id.clone(), item.key.clone()));
                                }
                            }
                        }
                    }
                    {
                        let mut engine = lock_engine(&shared);
                        let store = lock_store(&shared);
                        let settings = store.load_settings().unwrap_or_default();
                        let rule_of = |feed_id: &str| -> Option<String> {
                            feeds
                                .iter()
                                .find(|f| f.id == feed_id)
                                .map(|f| f.rule_dir.clone())
                                .filter(|d| !d.trim().is_empty())
                        };
                        for (item, bytes) in &ready {
                            // Rule dir (RSS intake only) wins over last-used/global.
                            let dir = commands::resolve_save_dir(
                                &settings,
                                rule_of(&item.feed_id).as_deref(),
                            );
                            let out = match bytes {
                                None => apply_magnet(&mut engine, &item.link, &dir),
                                Some(b) => apply_torrent_bytes(&mut engine, b, &dir),
                            };
                            if let Err(e) = out {
                                problems.push(format!("feed {}: {}", item.feed_id, e));
                                failed.push((item.feed_id.clone(), item.key.clone()));
                            }
                        }
                    }
                    if !failed.is_empty() {
                        let store = lock_store(&shared);
                        for (feed_id, key) in &failed {
                            if let Err(e) = rss::unstage_key(&store, feed_id, key) {
                                problems.push(format!("feed {feed_id}: save: {e}"));
                            }
                        }
                    }
                }
                let weak = weak.clone();
                let shared = shared.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_jobs(ModelRc::new(Rc::new(VecModel::from(rows))));
                        match detail {
                            DetailUpdate::Show(id, v) => {
                                w.set_selected_id(id.into());
                                w.set_detail_general(v.general.into());
                                w.set_detail_peers(ModelRc::new(Rc::new(VecModel::from(v.peers))));
                                w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(v.files))));
                            }
                            DetailUpdate::Gone => {
                                clear_details(&w);
                                *lock_selected(&shared) = None;
                            }
                            DetailUpdate::None => {}
                        }
                        if files_ready {
                            let aw = lock_add_window(&shared).clone().and_then(|aw| aw.upgrade());
                            if let Some(aw) = aw {
                                if let Some(state) = lock_files(&shared).as_ref() {
                                    if matches!(
                                        state.kind,
                                        FileDialogKind::NewFile { .. }
                                            | FileDialogKind::NewMagnet { .. }
                                    ) {
                                        push_files_to_add(&aw, state);
                                    }
                                }
                            }
                            let fw = lock_files_window(&shared)
                                .clone()
                                .and_then(|fw| fw.upgrade());
                            if let Some(fw) = fw {
                                if let Some(state) = lock_files(&shared).as_ref() {
                                    if matches!(state.kind, FileDialogKind::Edit { .. }) {
                                        push_files_to_ui(&fw, state);
                                    }
                                }
                            }
                        }
                        if !problems.is_empty() {
                            w.set_status(problems.join(" | ").into());
                        }
                    }
                });
            }
        });
    }

    {
        let shared = shared.clone();
        window.window().on_close_requested(move || {
            match shared.engine.lock() {
                Ok(mut engine) => {
                    if let Err(e) = engine.save_all() {
                        eprintln!("pixeltorrent: save on close failed: {e}");
                    }
                }
                Err(poisoned) => {
                    eprintln!("pixeltorrent: engine lock poisoned on close; saving anyway");
                    if let Err(e) = poisoned.into_inner().save_all() {
                        eprintln!("pixeltorrent: save on close failed: {e}");
                    }
                }
            }
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }

    window.run().expect("slint event loop failed");
}
