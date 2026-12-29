//! Lifetime statistics: byte totals, torrent counts and run time that survive
//! restarts. The engine already keeps a per-torrent upload total on disk; this
//! module turns the live job snapshots into monotonic deltas so the totals
//! also include torrents that were removed later.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::{Job, JobState};

/// Persisted totals (`stats.json`). Every field defaults so older files load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LifetimeStats {
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub torrents_added: u64,
    pub torrents_completed: u64,
    pub run_secs: u64,
    pub launches: u64,
    /// Unix seconds of the first launch that recorded stats; 0 = unknown.
    pub first_run_at: u64,
    pub peak_down_speed: u64,
    pub peak_up_speed: u64,
}

impl LifetimeStats {
    /// Uploaded / downloaded; `None` until something was downloaded.
    pub fn ratio(&self) -> Option<f64> {
        (self.downloaded_bytes > 0)
            .then(|| self.uploaded_bytes as f64 / self.downloaded_bytes as f64)
    }
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    fetched: u64,
    uploaded: u64,
    state: JobState,
    /// True once a job has received data from peers this session.
    network: bool,
}

/// Folds successive job snapshots into [`LifetimeStats`]. Downloaded bytes
/// come from the backend's per-session fetched counter, which excludes data
/// already on disk; a job's first snapshot only sets its baseline. Imports and
/// rechecks fetch nothing, so their on-disk bytes never enter the totals.
#[derive(Debug)]
pub struct StatsTracker {
    stats: LifetimeStats,
    seen: HashMap<String, Seen>,
    baselined: bool,
    reseeds: crate::quiet::Reseeds,
    session_down: u64,
    session_up: u64,
    session_secs: u64,
    dirty: bool,
}

impl StatsTracker {
    /// Start a new run: counts one launch and stamps the first-run time.
    pub fn new(mut stats: LifetimeStats, now_unix: u64) -> Self {
        stats.launches += 1;
        if stats.first_run_at == 0 {
            stats.first_run_at = now_unix;
        }
        Self {
            stats,
            seen: HashMap::new(),
            baselined: false,
            reseeds: Default::default(),
            session_down: 0,
            session_up: 0,
            session_secs: 0,
            dirty: true,
        }
    }

    pub fn stats(&self) -> &LifetimeStats {
        &self.stats
    }

    pub fn session_bytes(&self) -> (u64, u64) {
        (self.session_down, self.session_up)
    }

    pub fn session_secs(&self) -> u64 {
        self.session_secs
    }

    /// True when totals changed since the last [`mark_saved`](Self::mark_saved).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_unsaved(&mut self) {
        self.dirty = true;
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    /// Record one snapshot taken `elapsed_secs` after the previous one.
    pub fn observe(&mut self, jobs: &[Job], elapsed_secs: u64) {
        self.stats.run_secs += elapsed_secs;
        self.session_secs += elapsed_secs;
        let baseline = !self.baselined;
        self.baselined = true;
        let mut live_ids: HashSet<&str> = HashSet::with_capacity(jobs.len());
        let mut down_speed = 0;
        let mut up_speed = 0;
        for job in jobs {
            live_ids.insert(job.id.as_str());
            down_speed += job.down_speed;
            up_speed += job.up_speed;
            let now = Seen {
                fetched: job.fetched_bytes,
                uploaded: job.uploaded_total,
                state: job.state,
                network: job.fetched_bytes > 0,
            };
            let reseed = self.reseeds.observe(job);
            let network = match self.seen.get(&job.id).copied() {
                Some(prev) => {
                    let d = now.fetched.saturating_sub(prev.fetched);
                    let network = prev.network || now.network;
                    let prev_live = matches!(prev.state, JobState::Active | JobState::Done);
                    // Without any fetched data the job may be an on-disk import
                    // or restored seed; its first upload total is a baseline.
                    let u = if network || prev_live {
                        now.uploaded.saturating_sub(prev.uploaded)
                    } else {
                        0
                    };
                    self.stats.downloaded_bytes += d;
                    self.stats.uploaded_bytes += u;
                    self.session_down += d;
                    self.session_up += u;
                    if now.state == JobState::Done
                        && prev.state != JobState::Done
                        && network
                        && !reseed
                    {
                        self.stats.torrents_completed += 1;
                    }
                    network
                }
                // The first snapshot of the session is only a baseline:
                // restored jobs may already hold uploaded totals and disk data.
                None if baseline => now.network,
                None => {
                    self.stats.torrents_added += 1;
                    if now.network {
                        self.stats.downloaded_bytes += now.fetched;
                        self.stats.uploaded_bytes += now.uploaded;
                        self.session_down += now.fetched;
                        self.session_up += now.uploaded;
                        if now.state == JobState::Done {
                            self.stats.torrents_completed += 1;
                        }
                    }
                    now.network
                }
            };
            self.seen.insert(job.id.clone(), Seen { network, ..now });
        }
        self.seen.retain(|id, _| live_ids.contains(id.as_str()));
        self.stats.peak_down_speed = self.stats.peak_down_speed.max(down_speed);
        self.stats.peak_up_speed = self.stats.peak_up_speed.max(up_speed);
        self.dirty = true;
    }
}

/// Free and total bytes on the volume holding `path` (nearest existing parent).
#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and the out pointers are valid u64s.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    (ok != 0).then_some((free, total))
}

#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let c_path = CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `vfs` is a valid out-pointer.
    let ok = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
    if ok != 0 {
        return None;
    }
    let block = if vfs.f_frsize > 0 {
        vfs.f_frsize
    } else {
        vfs.f_bsize
    };
    let block = block as u64;
    let free = (vfs.f_bavail as u64).saturating_mul(block);
    let total = (vfs.f_blocks as u64).saturating_mul(block);
    Some((free, total))
}

#[cfg(not(any(windows, unix)))]
pub fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

pub fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn fmt_duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{secs}s")
    }
}

pub fn fmt_ratio(ratio: Option<f64>) -> String {
    ratio.map_or_else(|| "-".to_string(), |r| format!("{r:.2}"))
}

/// Civil date (UTC) from unix seconds, as `YYYY-MM-DD`.
pub fn fmt_date(unix: u64) -> String {
    if unix == 0 {
        return "-".into();
    }
    // Howard Hinnant's days-to-civil conversion.
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// One label/value line for the Stats tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatLine {
    pub label: String,
    pub value: String,
}

fn line(label: &str, value: String) -> StatLine {
    StatLine {
        label: label.into(),
        value,
    }
}

/// Headline tiles: downloaded, uploaded, ratio, free disk.
pub fn headline_lines(stats: &LifetimeStats, free: Option<u64>) -> Vec<StatLine> {
    vec![
        line("Downloaded", fmt_bytes(stats.downloaded_bytes)),
        line("Uploaded", fmt_bytes(stats.uploaded_bytes)),
        line("Seed ratio", fmt_ratio(stats.ratio())),
        line("Free disk", free.map_or_else(|| "-".into(), fmt_bytes)),
    ]
}

/// Detail rows under the tiles.
pub fn detail_lines(
    tracker: &StatsTracker,
    jobs: &[Job],
    disk: Option<(u64, u64)>,
) -> Vec<StatLine> {
    let s = tracker.stats();
    let on_disk: u64 = jobs.iter().map(|j| j.downloaded_bytes).sum();
    let status = |want: crate::commands::StatusFilter| {
        jobs.iter()
            .filter(|j| crate::commands::StatusFilter::of(j) == want)
            .count()
    };
    let (sd, su) = tracker.session_bytes();
    let session_ratio = (sd > 0).then(|| su as f64 / sd as f64);
    let mut lines = vec![
        line("Torrents in list", jobs.len().to_string()),
        line(
            "Downloading",
            status(crate::commands::StatusFilter::Downloading).to_string(),
        ),
        line(
            "Paused",
            status(crate::commands::StatusFilter::Paused).to_string(),
        ),
        line(
            "Seeding",
            status(crate::commands::StatusFilter::Seeding).to_string(),
        ),
        line(
            "Finished",
            status(crate::commands::StatusFilter::Finished).to_string(),
        ),
        line("Torrents added (lifetime)", s.torrents_added.to_string()),
        line(
            "Torrents completed (lifetime)",
            s.torrents_completed.to_string(),
        ),
        line("Data held by listed torrents", fmt_bytes(on_disk)),
    ];
    if let Some((free, total)) = disk {
        lines.push(line("Disk total", fmt_bytes(total)));
        let used = total.saturating_sub(free);
        let pct = if total > 0 {
            used as f64 * 100.0 / total as f64
        } else {
            0.0
        };
        lines.push(line(
            "Disk used",
            format!("{} ({pct:.0}%)", fmt_bytes(used)),
        ));
    }
    lines.extend([
        line("This session downloaded", fmt_bytes(sd)),
        line("This session uploaded", fmt_bytes(su)),
        line("This session ratio", fmt_ratio(session_ratio)),
        line(
            "Uptime (this session)",
            fmt_duration(tracker.session_secs()),
        ),
        line("Uptime (lifetime)", fmt_duration(s.run_secs)),
        line("Launches", s.launches.to_string()),
        line(
            "Peak download speed",
            format!("{}/s", fmt_bytes(s.peak_down_speed)),
        ),
        line(
            "Peak upload speed",
            format!("{}/s", fmt_bytes(s.peak_up_speed)),
        ),
        line(
            "Tracking since",
            fmt_date(match s.first_run_at {
                0 => 0,
                at => crate::automation::local_unix(at),
            }),
        ),
    ]);
    lines
}

#[cfg(test)]
mod fmt_bytes_tests {
    use super::fmt_bytes;

    #[test]
    fn fmt_bytes_uses_binary_units() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(1024), "1.0 KiB");
        assert_eq!(fmt_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(fmt_bytes(1024 * 1024 * 1024), "1.0 GiB");
    }
}
