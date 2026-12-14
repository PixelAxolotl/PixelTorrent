slint::include_modules!();

use pixeltorrent::commands::{self, CmdError};
use pixeltorrent::engine::{Engine, EngineCaps, Job, JobState};
use pixeltorrent::peersession::{ListedFile, PeerSession, Source};
use pixeltorrent::rss::{self, NewLink, RealHttp};
use std::collections::HashSet;
use pixeltorrent::store::{Feed, Settings, Store};
use slint::{ComponentHandle, ModelRc, VecModel};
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
}

enum FileDialogKind {
    NewFile {
        bytes: Vec<u8>,
        id: String,
        dir: String,
        paused: bool,
    },
    NewMagnet { id: String, paused: bool },
    Edit { id: String },
}

struct FileDialogState {
    kind: FileDialogKind,
    files: Vec<ListedFile>,
    checked: Vec<bool>,
    fetching: bool,
}

fn lock_engine(shared: &Shared) -> MutexGuard<'_, Engine<PeerSession>> {
    shared.engine.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_store(shared: &Shared) -> MutexGuard<'_, Store> {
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

fn push_files_to_ui(w: &Main, state: &FileDialogState) {
    let rows: Vec<FileRow> = state
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| FileRow {
            index: i as i32,
            path: f.path.clone().into(),
            size: fmt_size(f.len).into(),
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
    w.set_show_files_dialog(true);
}

fn lock_files(shared: &Shared) -> MutexGuard<'_, Option<FileDialogState>> {
    shared.files.lock().unwrap_or_else(|e| e.into_inner())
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
    w.set_show_add_dialog(false);
    w.set_status("".into());
}

fn refresh(window: &Main, engine: &Engine<PeerSession>, store: &Store) {
    window.set_jobs(jobs_model(&engine.jobs()));
    let mut problems = Vec::new();
    match store.load_feeds() {
        Ok(feeds) => {
            let rows: Vec<FeedRow> = feeds
                .iter()
                .map(|f| FeedRow {
                    id: f.id.clone().into(),
                    text: format!("{} [{}]", f.url, f.filter).into(),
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
    let tmp = std::env::temp_dir().join(format!("pixeltorrent-{id}.torrent"));
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    let out = commands::add_file(engine, &tmp.to_string_lossy(), save_dir)
        .map(|_| ())
        .map_err(|e| e.message);
    let _ = std::fs::remove_file(&tmp);
    out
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
    let mut engine = Engine::new(backend, store, EngineCaps::from(&settings));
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
    });

    let window = Main::new().expect("slint window failed");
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

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_magnet(move |link| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let dir = store
                .load_settings()
                .map(|s| commands::resolve_save_dir(&s, None))
                .unwrap_or_default();
            w.set_dialog_source(link);
            w.set_dialog_is_file(false);
            w.set_dialog_dir(dir.into());
            w.set_dialog_paused(false);
            w.set_show_add_dialog(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_file(move || {
            let Some(w) = weak.upgrade() else { return };
            let picked = rfd::FileDialog::new()
                .add_filter("Torrent", &["torrent"])
                .pick_file();
            let Some(path) = picked else { return };
            let store = lock_store(&shared);
            let dir = store
                .load_settings()
                .map(|s| commands::resolve_save_dir(&s, None))
                .unwrap_or_default();
            w.set_dialog_source(path.to_string_lossy().into_owned().into());
            w.set_dialog_is_file(true);
            w.set_dialog_dir(dir.into());
            w.set_dialog_paused(false);
            w.set_show_add_dialog(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_dialog_dir(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_dialog_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let source = w.get_dialog_source().to_string();
            let is_file = w.get_dialog_is_file();
            let dir = w.get_dialog_dir().to_string();
            let paused = w.get_dialog_paused();
            if source.trim().is_empty() || dir.trim().is_empty() {
                w.set_status("source and folder must be non-empty".into());
                return;
            }
            if let Err(e) = std::fs::create_dir_all(&dir) {
                w.set_status(format!("cannot create folder: {e}").into());
                return;
            }
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            if is_file {
                let bytes = match std::fs::read(&source) {
                    Ok(b) => b,
                    Err(_) => {
                        w.set_status("unreadable .torrent file".into());
                        return;
                    }
                };
                let meta = match librqbit::torrent_from_bytes(&bytes) {
                    Ok(m) => m,
                    Err(_) => {
                        w.set_status("invalid .torrent data".into());
                        return;
                    }
                };
                let id = meta.info_hash.as_string();
                if engine.jobs().iter().any(|j| j.id == id) {
                    w.set_status("already in list".into());
                    return;
                }
                let files = match pixeltorrent::peersession::list_files_from_bytes(&bytes) {
                    Ok(f) => f,
                    Err(e) => {
                        w.set_status(e.into());
                        return;
                    }
                };
                if files.len() > 1 {
                    *lock_files(&shared) = Some(FileDialogState {
                        kind: FileDialogKind::NewFile {
                            bytes,
                            id,
                            dir: dir.clone(),
                            paused,
                        },
                        checked: vec![true; files.len()],
                        files,
                        fetching: false,
                    });
                    if let Some(state) = lock_files(&shared).as_ref() {
                        push_files_to_ui(&w, state);
                    }
                    w.set_show_add_dialog(false);
                    w.set_status("".into());
                    refresh(&w, &engine, &store);
                    return;
                }
                engine
                    .backend()
                    .remember_source(&id, Source::TorrentBytes { bytes: bytes.clone() });
                match commands::add_torrent_bytes(&mut engine, &bytes, &dir) {
                    Ok(_) => {
                        finish_add(&w, &mut engine, &store, &dir, &id, paused);
                        refresh(&w, &engine, &store);
                    }
                    Err(e) => w.set_status(e.message.into()),
                }
                return;
            }
            let id = match remember_magnet(&mut engine, &source) {
                Ok(id) => id,
                Err(message) => {
                    w.set_status(message.into());
                    return;
                }
            };
            if engine.jobs().iter().any(|j| j.id == id) {
                w.set_status("already in list".into());
                return;
            }
            match commands::add_magnet(&mut engine, &source, &dir) {
                Ok(_) => {
                    *lock_files(&shared) = Some(FileDialogState {
                        kind: FileDialogKind::NewMagnet { id, paused },
                        files: Vec::new(),
                        checked: Vec::new(),
                        fetching: true,
                    });
                    if let Some(state) = lock_files(&shared).as_ref() {
                        push_files_to_ui(&w, state);
                    }
                    if let Ok(mut settings) = store.load_settings() {
                        settings.last_used_dir = dir;
                        if let Err(e) = store.save_settings(&settings) {
                            w.set_status(format!("added, but settings not saved: {e}").into());
                        }
                    }
                    w.set_magnet_link("".into());
                    w.set_show_add_dialog(false);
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
        window.on_toggle_file(move |index| {
            let Some(w) = weak.upgrade() else { return };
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
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_all_files(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(true);
            push_files_to_ui(&w, state);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_none_files(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(false);
            push_files_to_ui(&w, state);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_files_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            let state = lock_files(&shared).take();
            let Some(state) = state else { return };
            if let FileDialogKind::NewMagnet { id, paused } = &state.kind {
                if *paused {
                    let mut engine = lock_engine(&shared);
                    let store = lock_store(&shared);
                    if let Err(e) = commands::pause_job(&mut engine, id) {
                        w.set_status(e.message.into());
                    }
                    refresh(&w, &engine, &store);
                }
            }
            w.set_show_files_dialog(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_files_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let state = lock_files(&shared).take();
            let Some(state) = state else { return };
            let only: HashSet<usize> = state
                .checked
                .iter()
                .enumerate()
                .filter(|(_, c)| **c)
                .map(|(i, _)| i)
                .collect();
            let select_all = only.len() == state.files.len();
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match state.kind {
                FileDialogKind::NewFile { bytes, id, dir, paused } => {
                    engine
                        .backend()
                        .remember_source(&id, Source::TorrentBytes { bytes: bytes.clone() });
                    match commands::add_torrent_bytes(&mut engine, &bytes, &dir) {
                        Ok(_) => {
                            if !select_all {
                                if let Err(e) =
                                    commands::set_only_files(&mut engine, &id, only.into_iter().collect())
                                {
                                    w.set_status(e.message.into());
                                }
                            }
                            finish_add(&w, &mut engine, &store, &dir, &id, paused);
                        }
                        Err(e) => w.set_status(e.message.into()),
                    }
                }
                FileDialogKind::NewMagnet { id, paused } => {
                    if !select_all {
                        if let Err(e) =
                            commands::set_only_files(&mut engine, &id, only.into_iter().collect())
                        {
                            w.set_status(e.message.into());
                        }
                    }
                    if paused {
                        if let Err(e) = commands::pause_job(&mut engine, &id) {
                            w.set_status(e.message.into());
                        }
                    }
                    w.set_status("".into());
                }
                FileDialogKind::Edit { id } => {
                    if let Err(e) =
                        commands::set_only_files(&mut engine, &id, only.into_iter().collect())
                    {
                        w.set_status(e.message.into());
                    } else {
                        w.set_status("".into());
                    }
                }
            }
            w.set_show_files_dialog(false);
            refresh(&w, &engine, &store);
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
                        files,
                        fetching: false,
                    });
                    if let Some(state) = lock_files(&shared).as_ref() {
                        push_files_to_ui(&w, state);
                    }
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
        window.on_add_feed(move |url, filter| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::add_feed(&store, url.as_ref(), filter.as_ref()) {
                Ok(_) => {
                    w.set_feed_url("".into());
                    w.set_feed_filter("".into());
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
        window.on_save_settings(move |poll_secs, save_path| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let outcome = (|| -> Result<(), CmdError> {
                let secs: u64 = poll_secs.to_string().trim().parse().map_err(|_| CmdError {
                    code: "bad_settings".into(),
                    message: "poll-secs: must be a number".to_owned(),
                })?;
                let mut settings: Settings = store.load_settings().map_err(CmdError::from)?;
                settings.poll_secs = secs;
                settings.save_path = save_path.to_string();
                commands::save_settings(&store, &settings)
            })();
            match outcome {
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
        std::thread::spawn(move || {
            let mut tick: u64 = 0;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                let rows = {
                    let mut engine = lock_engine(&shared);
                    engine.tick();
                    engine.jobs().iter().map(job_row).collect::<Vec<_>>()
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
                }
                let files_ready = {
                    let mut dlg = lock_files(&shared);
                    let want = match dlg.as_mut() {
                        Some(state) if state.fetching => match &state.kind {
                            FileDialogKind::NewMagnet { id, .. } => Some(id.clone()),
                            _ => None,
                        },
                        _ => None,
                    };
                    match want {
                        Some(id) => {
                            let engine = lock_engine(&shared);
                            match engine.file_list(&id) {
                                Ok(Some(files)) if !files.is_empty() => {
                                    let state = dlg.as_mut().expect("checked above");
                                    state.files = files;
                                    state.checked = vec![true; state.files.len()];
                                    state.fetching = false;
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
                        let dir = store
                            .load_settings()
                            .map(|s| commands::resolve_save_dir(&s, None))
                            .unwrap_or_default();
                        for (item, bytes) in &ready {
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
                        if files_ready {
                            if let Some(state) = lock_files(&shared).as_ref() {
                                push_files_to_ui(&w, state);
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
