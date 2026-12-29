//! Quiet-background behaviour: preferences, low-disk guard, suspicious-file
//! detection, completion/error notices and the optional update check.
//!
//! Everything here is plain logic so it can be tested without a window. The
//! tray icon and toast plumbing live in `tray.rs`.

use crate::engine::{Job, JobState};
use crate::peersession::ListedFile;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Settings for notifications, tray, disk guard and update check. Missing
/// fields in older settings files take the defaults below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuietPrefs {
    /// Desktop notice when a download finishes. Off until the user turns it on.
    pub notify_complete: bool,
    /// Set once the user has saved this form. Settings saved before the
    /// completion notice became opt-in read as "off" until then.
    pub notify_choice_made: bool,
    /// Desktop notice when a download fails.
    pub notify_errors: bool,
    /// Look at the clipboard and offer magnet links copied in other programs.
    pub offer_copied_magnets: bool,
    /// Closing the window hides it to the tray instead; minimizing stays on the taskbar.
    pub minimize_to_tray: bool,
    /// Launch with Windows, hidden in the tray.
    pub start_with_windows: bool,
    /// Pause downloads when free space on the save drive runs low.
    pub disk_guard: bool,
    /// Free space (MiB) below which downloads are held.
    pub disk_min_mb: u64,
    /// Hold off the system's idle sleep while something is downloading.
    pub keep_awake: bool,
    /// Minutes without data after which a download is shown as stalled (0 = never).
    pub stall_minutes: u32,
    /// Let a waiting torrent use the slot of a stalled one. Off until the
    /// user turns it on.
    pub smart_queue: bool,
    /// Un-tick risky file types in the picker and warn when they finish.
    pub warn_suspicious: bool,
    /// Ask GitHub once a day whether a newer release exists.
    pub update_check: bool,
    /// Unix time of the last update check.
    pub update_checked_at: u64,
    /// The newest release the last check found, so its notice is still there
    /// after a restart. Empty when this build was up to date.
    pub update_tag: String,
    /// The release page of `update_tag`.
    pub update_url: String,
    /// The release whose notice the user closed.
    pub update_dismissed: String,
    /// Refresh the blocklist in the background.
    pub blocklist_auto_update: bool,
    /// Days between blocklist refreshes.
    pub blocklist_update_days: u32,
    /// Unix time the blocklist was last refreshed successfully.
    pub blocklist_updated_at: u64,
}

impl QuietPrefs {
    /// Completion notices are opt-in: an old file that never recorded a
    /// choice must not keep the earlier default of "on".
    pub fn apply_opt_in(&mut self) {
        if !self.notify_choice_made {
            self.notify_complete = false;
        }
    }

    /// True while any desktop notice may be sent, low-disk and update ones too.
    pub fn notifications_enabled(&self) -> bool {
        self.notify_complete
            || self.notify_errors
            || self.disk_guard
            || self.update_check
            || self.offer_copied_magnets
    }

    pub fn stall_secs(&self) -> u64 {
        u64::from(self.stall_minutes) * 60
    }

    /// Free space (bytes) below which downloads are held, 0 when they never are.
    pub fn disk_reserve(&self) -> u64 {
        if self.disk_guard {
            self.disk_min_mb.saturating_mul(1024 * 1024)
        } else {
            0
        }
    }
}

impl Default for QuietPrefs {
    fn default() -> Self {
        Self {
            notify_complete: false,
            notify_choice_made: false,
            notify_errors: true,
            offer_copied_magnets: false,
            minimize_to_tray: false,
            start_with_windows: false,
            disk_guard: true,
            disk_min_mb: 2048,
            keep_awake: false,
            stall_minutes: 5,
            smart_queue: false,
            warn_suspicious: true,
            update_check: false,
            update_checked_at: 0,
            update_tag: String::new(),
            update_url: String::new(),
            update_dismissed: String::new(),
            blocklist_auto_update: false,
            blocklist_update_days: 7,
            blocklist_updated_at: 0,
        }
    }
}

// ---------------------------------------------------------------- disk guard

pub fn fmt_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MB", b / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} kB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Decide whether downloads should be held. `free` is the free space on the
/// save drive (`None` when it could not be read: never block on a guess).
/// Once blocked, free space must climb 10% past the limit before release,
/// so a drive hovering at the limit does not flap.
pub fn disk_block_reason(
    free: Option<u64>,
    prefs: &QuietPrefs,
    was_blocked: bool,
    drive: &str,
) -> Option<String> {
    if !prefs.disk_guard || prefs.disk_min_mb == 0 {
        return None;
    }
    let free = free?;
    let min = prefs.disk_min_mb.saturating_mul(1024 * 1024);
    let release = min.saturating_add(min / 10);
    let blocked = if was_blocked {
        free < release
    } else {
        free < min
    };
    blocked.then(|| {
        format!(
            "Downloads are paused: only {} is free on {}. They will continue once at least {} is free.",
            fmt_bytes(free),
            drive,
            fmt_bytes(release)
        )
    })
}

/// Free bytes available to the current user on the drive holding `path`.
/// Walks up to the nearest existing folder so a not-yet-created save path
/// still resolves. `None` when the platform has no probe or the call fails.
#[cfg(windows)]
pub fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    // SAFETY: `wide` is NUL-terminated and the out-pointers are valid.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some(avail)
}

#[cfg(not(windows))]
pub fn free_bytes(path: &Path) -> Option<u64> {
    crate::stats::disk_space(path).map(|(free, _)| free)
}

/// Drive label for messages ("D:" for `D:\Downloads`), or the path itself.
pub fn drive_label(path: &str) -> String {
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        path[..2].to_ascii_uppercase()
    } else {
        "the save folder's drive".to_owned()
    }
}

// ---------------------------------------------------------- suspicious files

const RISKY_EXTENSIONS: &[&str] = &[
    "exe", "scr", "bat", "cmd", "com", "pif", "lnk", "msi", "vbs", "vbe", "ps1", "hta",
    // Script Host, control panel and console files, Java, app packages.
    "js", "jse", "wsf", "wsh", "cpl", "msc", "reg", "scf", "jar", "msix", "appx",
    // Linux and macOS.
    "desktop", "appimage", "command", "pkg",
];

/// True for file types that run code when opened. Only the final extension
/// counts, so `movie.mkv.exe` is flagged and `exe.txt` is not.
pub fn is_suspicious(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    // Windows drops dots and spaces at the end of a name.
    let name = name.trim_end_matches(['.', ' ']);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() || !ext.is_empty() => {
            let ext = ext.trim().to_ascii_lowercase();
            RISKY_EXTENSIONS.contains(&ext.as_str())
        }
        _ => false,
    }
}

/// Initial tick state for the file picker: everything on, except risky
/// types when the warning is enabled.
pub fn default_checked(files: &[ListedFile], warn: bool) -> Vec<bool> {
    files
        .iter()
        .map(|f| !(warn && is_suspicious(&f.path)))
        .collect()
}

/// Risky paths among `paths`, in order.
pub fn suspicious_among<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    paths
        .into_iter()
        .filter(|p| is_suspicious(p))
        .map(str::to_owned)
        .collect()
}

// ------------------------------------------------------------------- notices

/// One desktop notice to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// True when the notice warns about risky files or an error.
    pub warning: bool,
}

/// Watches job states between ticks and turns completions and failures into
/// notices. The first sighting of a job added before the watch began never
/// notifies, so reopening the app does not announce everything that finished
/// earlier.
#[derive(Debug, Default)]
pub struct NoticeTracker {
    seen: HashMap<String, JobState>,
    reseeds: Reseeds,
    /// What a torrent had received when its files were missing.
    before: HashMap<String, u64>,
    /// When the watch began, in Unix seconds.
    since: Option<u64>,
}

/// Paused finished jobs, so their next `Done` is not taken for a new completion.
#[derive(Debug, Default)]
pub(crate) struct Reseeds(std::collections::HashSet<String>);

impl Reseeds {
    /// True when this snapshot is such a job arriving back at `Done`.
    pub(crate) fn observe(&mut self, job: &Job) -> bool {
        match job.state {
            JobState::Paused if job.is_finished() => {
                self.0.insert(job.id.clone());
            }
            JobState::Paused => {
                self.0.remove(&job.id);
            }
            JobState::Done => return self.0.remove(&job.id),
            _ => {}
        }
        false
    }
}

impl NoticeTracker {
    /// `risky_files` returns the risky file names of a just-finished job
    /// (only called when the warning is enabled).
    pub fn observe(
        &mut self,
        jobs: &[Job],
        prefs: &QuietPrefs,
        risky_files: &dyn Fn(&str) -> Vec<String>,
    ) -> Vec<Notice> {
        let mut out = Vec::new();
        let since = *self.since.get_or_insert_with(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(u64::MAX, |d| d.as_secs())
        });
        for job in jobs {
            let prev = self.seen.insert(job.id.clone(), job.state);
            let reseed = self.reseeds.observe(job);
            if matches!(job.state, JobState::Missing | JobState::PartlyMissing) {
                self.before.insert(job.id.clone(), job.fetched_bytes);
            }
            // Files that were already there (an import, Locate) are not news.
            let received = job.fetched_bytes > self.before.get(&job.id).copied().unwrap_or(0);
            // One added since can finish before it is first seen.
            let prev = prev.or_else(|| (job.added_at >= since).then_some(JobState::Queued));
            let Some(prev) = prev else { continue };
            if prev == job.state {
                continue;
            }
            match job.state {
                JobState::Done if !reseed && received && prefs.notify_complete => {
                    let risky = if prefs.warn_suspicious {
                        risky_files(&job.id)
                    } else {
                        Vec::new()
                    };
                    if risky.is_empty() {
                        out.push(Notice {
                            title: "Download complete".to_owned(),
                            body: job.name.clone(),
                            warning: false,
                        });
                    } else {
                        out.push(Notice {
                            title: "Download complete: check these files".to_owned(),
                            body: format!(
                                "{} contains {}. Don't open programs you didn't expect.",
                                job.name,
                                risky_summary(&risky)
                            ),
                            warning: true,
                        });
                    }
                }
                JobState::Error if prefs.notify_errors => {
                    out.push(Notice {
                        title: "Download failed".to_owned(),
                        body: match &job.error {
                            Some(e) if !e.is_empty() => format!("{}: {e}", job.name),
                            _ => job.name.clone(),
                        },
                        warning: true,
                    });
                }
                _ => {}
            }
        }
        let live: std::collections::HashSet<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
        self.seen.retain(|id, _| live.contains(id.as_str()));
        self.before.retain(|id, _| live.contains(id.as_str()));
        out
    }
}

fn risky_summary(risky: &[String]) -> String {
    let name = |p: &String| p.rsplit(['/', '\\']).next().unwrap_or(p).to_owned();
    match risky {
        [one] => format!("a program file ({})", name(one)),
        [first, rest @ ..] => format!(
            "{} program files (including {})",
            rest.len() + 1,
            name(first)
        ),
        [] => String::new(),
    }
}

// -------------------------------------------------------------- update check

/// A release found by the update check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub url: String,
}

/// GitHub's "latest release" endpoint for this project.
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/PixelAxolotl/PixelTorrent/releases/latest";

/// Only pages under this are opened from a release answer.
const PROJECT_PAGE: &str = "https://github.com/PixelAxolotl/PixelTorrent/";
const RELEASES_PAGE: &str = "https://github.com/PixelAxolotl/PixelTorrent/releases";

/// Pull the tag and page URL out of a GitHub release JSON document.
pub fn parse_release(json: &str) -> Option<ReleaseInfo> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = v.get("tag_name")?.as_str()?.trim().to_owned();
    if tag.is_empty() {
        return None;
    }
    let url = v
        .get("html_url")
        .and_then(|u| u.as_str())
        .filter(|u| u.starts_with(PROJECT_PAGE))
        .unwrap_or(RELEASES_PAGE)
        .to_owned();
    Some(ReleaseInfo { tag, url })
}

fn version_parts(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// True when `candidate` (a release tag) is newer than `current`.
/// Unparseable versions are never "newer".
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (version_parts(current), version_parts(candidate)) else {
        return false;
    };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    b > a
}

/// What one look at GitHub found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Nothing has been released yet.
    NoReleases,
    UpToDate,
    Newer(ReleaseInfo),
}

/// Read the answer of [`LATEST_RELEASE_API`]: the body, or the HTTP status and
/// message of a failed request. GitHub answers 404 while there is no release.
pub fn update_status(
    current: &str,
    answer: Result<&[u8], (Option<u16>, String)>,
) -> Result<UpdateStatus, String> {
    let body = match answer {
        Ok(body) => body,
        Err((Some(404), _)) => return Ok(UpdateStatus::NoReleases),
        Err((_, message)) => return Err(message),
    };
    let release = parse_release(&String::from_utf8_lossy(body))
        .ok_or("the release answer was not understood")?;
    Ok(if is_newer(current, &release.tag) {
        UpdateStatus::Newer(release)
    } else {
        UpdateStatus::UpToDate
    })
}

impl QuietPrefs {
    /// Remember what a check found. True when it is a release not seen before,
    /// which is worth a desktop notice.
    pub fn record_update(&mut self, status: &UpdateStatus) -> bool {
        let (tag, url) = match status {
            UpdateStatus::Newer(r) => (r.tag.as_str(), r.url.as_str()),
            _ => ("", ""),
        };
        let is_new = !tag.is_empty() && self.update_tag != tag;
        self.update_tag = tag.to_owned();
        self.update_url = url.to_owned();
        is_new
    }

    /// The release to show a notice for: newer than this build (it may have
    /// been installed since the check) and not closed by the user.
    pub fn pending_update(&self, current: &str) -> Option<ReleaseInfo> {
        (self.update_tag != self.update_dismissed && is_newer(current, &self.update_tag)).then(
            || ReleaseInfo {
                tag: self.update_tag.clone(),
                url: self.update_url.clone(),
            },
        )
    }
}

/// True when a periodic task last run at `last` is due again.
pub fn is_due(last: u64, now: u64, interval_secs: u64) -> bool {
    last == 0 || now.saturating_sub(last) >= interval_secs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_checks_use_the_last_extension() {
        assert!(is_suspicious("setup.EXE"));
        assert!(is_suspicious("dir\\crack.scr"));
        assert!(is_suspicious("movie.mkv.exe"));
        assert!(!is_suspicious("exe.txt"));
        assert!(!is_suspicious("movie.mkv"));
        assert!(!is_suspicious("noextension"));
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.1.0", "v0.2.0"));
        assert!(is_newer("0.9.0", "0.10.0"));
        assert!(!is_newer("0.2.0", "v0.2"));
        assert!(!is_newer("1.0.0", "garbage"));
    }

    #[test]
    fn missing_releases_are_not_an_error() {
        let failed = |status| update_status("0.1.0", Err((status, "boom".to_owned())));
        assert_eq!(failed(Some(404)), Ok(UpdateStatus::NoReleases));
        assert_eq!(failed(Some(500)), Err("boom".to_owned()));
        assert_eq!(failed(None), Err("boom".to_owned()));
        assert!(update_status("0.1.0", Ok(b"<html>")).is_err());
    }

    #[test]
    fn a_newer_release_is_announced_once_and_can_be_closed() {
        let body = br#"{"tag_name":"v0.2.0","html_url":"https://example.com/x"}"#;
        let found = update_status("0.1.0", Ok(body)).unwrap();
        let mut q = QuietPrefs::default();
        assert!(q.record_update(&found));
        assert!(!q.record_update(&found));
        let shown = q.pending_update("0.1.0").unwrap();
        assert_eq!(shown.tag, "v0.2.0");
        // A page outside the project is never opened.
        assert_eq!(shown.url, RELEASES_PAGE);
        assert_eq!(q.pending_update("0.2.0"), None);
        q.update_dismissed = shown.tag;
        assert_eq!(q.pending_update("0.1.0"), None);
        assert!(!q.record_update(&UpdateStatus::UpToDate));
        assert_eq!(q.update_tag, "");
    }

    #[test]
    fn every_kind_of_notice_enables_notifications() {
        assert!(QuietPrefs::default().notifications_enabled());
        let off = QuietPrefs {
            notify_complete: false,
            notify_errors: false,
            disk_guard: false,
            update_check: false,
            ..Default::default()
        };
        assert!(!off.notifications_enabled());
        for turn_on in [
            (|q| q.notify_complete = true) as fn(&mut QuietPrefs),
            |q| q.notify_errors = true,
            |q| q.disk_guard = true,
            |q| q.update_check = true,
        ] {
            let mut q = off.clone();
            turn_on(&mut q);
            assert!(q.notifications_enabled(), "{q:?}");
        }
    }
}
