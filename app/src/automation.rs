//! Automation and transfer-behaviour settings: watch folder, move and script
//! on completion, speed schedule, named throttle groups, peer-profile
//! presets, and the transfer switches (sequential, encryption, super-seed,
//! web seeds).
//!
//! Everything here is pure data plus small helpers so it can be tested
//! without a session. Persisted by `Store` in `automation.json`; every field
//! has a serde default so older or newer files load.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Peer-wire encryption (message stream encryption) policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncryptionMode {
    /// Plain connections only.
    Disabled,
    /// Accept both, try plain first (the long-standing behaviour).
    #[default]
    Allow,
    /// Try encrypted first, fall back to plain.
    Prefer,
    /// Encrypted only; plain peers are refused.
    Require,
}

impl EncryptionMode {
    pub const ALL: [EncryptionMode; 4] = [
        EncryptionMode::Disabled,
        EncryptionMode::Allow,
        EncryptionMode::Prefer,
        EncryptionMode::Require,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Allow => "allow",
            Self::Prefer => "prefer",
            Self::Require => "require",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|m| m.key() == key.trim().to_lowercase())
            .unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Allow => "Allow",
            Self::Prefer => "Prefer",
            Self::Require => "Require",
        }
    }
}

/// One scheduled speed window. `days` is a bitmask, bit 0 = Monday ..
/// bit 6 = Sunday. Times are minutes since local midnight; a window whose
/// end is before its start runs overnight and belongs to its start day.
/// A cap of 0 means unlimited for that direction while the window is live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRule {
    pub days: u8,
    pub start_min: u16,
    pub end_min: u16,
    pub down_kbps: u32,
    pub up_kbps: u32,
}

pub const ALL_DAYS: u8 = 0b0111_1111;

impl ScheduleRule {
    /// True when `weekday` (0 = Monday) at `minute` falls inside the window.
    pub fn is_active(&self, weekday: u8, minute: u16) -> bool {
        let day_on = |d: u8| self.days & (1 << (d % 7)) != 0;
        if self.start_min == self.end_min {
            return false;
        }
        if self.start_min < self.end_min {
            day_on(weekday) && minute >= self.start_min && minute < self.end_min
        } else {
            // Overnight: evening part on the start day, morning part on the
            // day after it.
            (day_on(weekday) && minute >= self.start_min)
                || (day_on((weekday + 6) % 7) && minute < self.end_min)
        }
    }
}

/// First live rule's caps for the given local time, if any.
pub fn schedule_caps(rules: &[ScheduleRule], weekday: u8, minute: u16) -> Option<(u32, u32)> {
    rules
        .iter()
        .find(|r| r.is_active(weekday, minute))
        .map(|r| (r.down_kbps, r.up_kbps))
}

/// A named shared speed budget. Torrents assigned to the group split its
/// caps evenly; 0 means unlimited in that direction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleGroup {
    pub name: String,
    pub down_kbps: u32,
    pub up_kbps: u32,
}

/// Peer-profile presets: bundles of peer and discovery limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerProfile {
    pub key: &'static str,
    pub label: &'static str,
    pub blurb: &'static str,
    pub per_torrent_cap: u32,
    pub total_cap: u32,
    pub max_active: u32,
    pub dht: bool,
    pub lsd: bool,
}

pub const PEER_PROFILES: [PeerProfile; 4] = [
    PeerProfile {
        key: "balanced",
        label: "Balanced",
        blurb: "Good defaults for most connections",
        per_torrent_cap: 50,
        total_cap: 200,
        max_active: 5,
        dht: true,
        lsd: true,
    },
    PeerProfile {
        key: "light",
        label: "Light",
        blurb: "Few connections for slow routers and laptops",
        per_torrent_cap: 20,
        total_cap: 60,
        max_active: 3,
        dht: true,
        lsd: true,
    },
    PeerProfile {
        key: "fast",
        label: "Fast",
        blurb: "Many connections for fast lines and big swarms",
        per_torrent_cap: 120,
        total_cap: 600,
        max_active: 8,
        dht: true,
        lsd: true,
    },
    PeerProfile {
        key: "private",
        label: "Private",
        blurb: "Trackers only: no DHT or local discovery",
        per_torrent_cap: 40,
        total_cap: 160,
        max_active: 4,
        dht: false,
        lsd: false,
    },
];

pub fn peer_profile(key: &str) -> Option<&'static PeerProfile> {
    PEER_PROFILES.iter().find(|p| p.key == key)
}

/// Key of the profile whose numbers match `settings`, if any.
pub fn matching_profile(settings: &crate::store::Settings) -> Option<&'static PeerProfile> {
    PEER_PROFILES.iter().find(|p| {
        p.per_torrent_cap == settings.per_torrent_cap
            && p.total_cap == settings.total_cap
            && p.max_active == settings.max_active
            && p.dht == settings.dht_enabled
            && p.lsd == settings.lsd_enabled
    })
}

/// Apply a profile's numbers to `settings`.
pub fn apply_profile(settings: &mut crate::store::Settings, profile: &PeerProfile) {
    settings.per_torrent_cap = profile.per_torrent_cap;
    settings.total_cap = profile.total_cap;
    settings.max_active = profile.max_active;
    settings.dht_enabled = profile.dht;
    settings.lsd_enabled = profile.lsd;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    /// Add every `.torrent` dropped into `watch_dir`.
    pub watch_enabled: bool,
    pub watch_dir: String,
    /// Move finished downloads to `move_dir` (the torrent keeps seeding).
    pub move_enabled: bool,
    pub move_dir: String,
    /// Run `script_cmd` when a download finishes.
    pub script_enabled: bool,
    pub script_cmd: String,
    /// Fetch pieces in order. Off requests them in a shuffled order.
    pub sequential: bool,
    pub encryption: EncryptionMode,
    /// Offer new pieces to peers one at a time while seeding.
    pub super_seed: bool,
    /// Use HTTP web seeds (BEP 19) listed in a torrent.
    pub web_seeds: bool,
    pub schedule_enabled: bool,
    pub schedule: Vec<ScheduleRule>,
    pub groups: Vec<ThrottleGroup>,
    /// Infohash to group name.
    pub group_of: BTreeMap<String, String>,
}

impl Default for Automation {
    fn default() -> Self {
        Self {
            watch_enabled: false,
            watch_dir: String::new(),
            move_enabled: false,
            move_dir: String::new(),
            script_enabled: false,
            script_cmd: String::new(),
            sequential: true,
            encryption: EncryptionMode::Allow,
            super_seed: false,
            web_seeds: true,
            schedule_enabled: false,
            schedule: Vec::new(),
            groups: Vec::new(),
            group_of: BTreeMap::new(),
        }
    }
}

/// Typed failure for automation validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationError {
    pub field: &'static str,
    pub message: String,
}

impl std::fmt::Display for AutomationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for AutomationError {}

fn bad(field: &'static str, message: &str) -> AutomationError {
    AutomationError {
        field,
        message: message.to_owned(),
    }
}

impl Automation {
    /// Reject settings that could never work, so a typo is caught at save
    /// time and not when a torrent finishes.
    pub fn validate(&self) -> Result<(), AutomationError> {
        if self.watch_enabled {
            let dir = self.watch_dir.trim();
            if dir.is_empty() {
                return Err(bad("watch_dir", "choose a folder to watch"));
            }
            if !Path::new(dir).is_dir() {
                return Err(bad("watch_dir", "folder not found"));
            }
        }
        if self.move_enabled && self.move_dir.trim().is_empty() {
            return Err(bad("move_dir", "choose a folder to move finished files to"));
        }
        if self.script_enabled && self.script_cmd.trim().is_empty() {
            return Err(bad("script_cmd", "enter a command to run"));
        }
        for rule in &self.schedule {
            if rule.days & ALL_DAYS == 0 {
                return Err(bad("schedule", "each window needs at least one day"));
            }
            if rule.start_min >= 1440 || rule.end_min >= 1440 {
                return Err(bad("schedule", "times must be within one day"));
            }
            if rule.start_min == rule.end_min {
                return Err(bad("schedule", "start and end must differ"));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for group in &self.groups {
            let name = group.name.trim();
            if name.is_empty() {
                return Err(bad("groups", "a group needs a name"));
            }
            if !seen.insert(name.to_lowercase()) {
                return Err(bad("groups", "group names must be unique"));
            }
        }
        Ok(())
    }

    pub fn group(&self, name: &str) -> Option<&ThrottleGroup> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// Put `id` in an existing group; an unknown group is ignored.
    pub fn assign_group(&mut self, id: &str, group: &str) -> bool {
        if self.group(group).is_none() {
            return false;
        }
        self.group_of.insert(id.to_owned(), group.to_owned());
        true
    }

    /// Drop assignments pointing at a group that no longer exists.
    pub fn prune_assignments(&mut self) {
        let names: std::collections::HashSet<String> =
            self.groups.iter().map(|g| g.name.clone()).collect();
        self.group_of.retain(|_, g| names.contains(g));
    }

    /// Per-torrent caps `(down_kbps, up_kbps)` for each assigned torrent in
    /// `active` (infohashes that are currently running). A group's cap is
    /// split evenly across its running members and never rounds to 0, which
    /// would read as unlimited.
    pub fn group_limits(&self, active: &[String]) -> BTreeMap<String, (u32, u32)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for id in active {
            if let Some(group) = self.group_of.get(id) {
                *counts.entry(group.as_str()).or_default() += 1;
            }
        }
        let split = |total: u32, n: usize| -> u32 {
            if total == 0 {
                0
            } else {
                (total / n.max(1) as u32).max(1)
            }
        };
        let mut out = BTreeMap::new();
        for id in active {
            let Some(name) = self.group_of.get(id) else {
                continue;
            };
            let Some(group) = self.group(name) else {
                continue;
            };
            let n = counts.get(name.as_str()).copied().unwrap_or(1);
            out.insert(
                id.clone(),
                (split(group.down_kbps, n), split(group.up_kbps, n)),
            );
        }
        out
    }
}

/// Pause between attempts to save speed groups while saving fails.
pub const GROUP_RETRY: Duration = Duration::from_secs(30);

/// Speed-group choices waiting to be saved; an empty name means no group.
#[derive(Debug, Default)]
pub struct GroupQueue {
    choices: HashMap<String, String>,
    retry_at: Option<Instant>,
}

impl GroupQueue {
    /// A new choice is tried at once, so a failure of it is reported too.
    pub fn push(&mut self, id: &str, group: &str) {
        self.choices.insert(id.to_owned(), group.to_owned());
        self.retry_at = None;
    }

    /// A newer choice for `id` was saved another way. Saving works again, so
    /// the other choices need not wait either.
    pub fn superseded(&mut self, id: &str) {
        self.choices.remove(id);
        self.retry_at = None;
    }

    /// Make every waiting choice due now.
    pub fn retry_now(&mut self) {
        self.retry_at = None;
    }

    /// The choices to apply now, if any; none while a failed save waits.
    pub fn due(&self, now: Instant) -> Option<HashMap<String, String>> {
        let waiting = self.retry_at.is_some_and(|at| now < at);
        (!self.choices.is_empty() && !waiting).then(|| self.choices.clone())
    }

    /// Drop the `applied` choices, except those changed meanwhile.
    pub fn saved(&mut self, applied: &HashMap<String, String>) {
        self.retry_at = None;
        self.choices
            .retain(|id, group| applied.get(id) != Some(group));
    }

    /// Keep everything for a later attempt. True for the first failure in a
    /// row, the only one to report.
    pub fn failed(&mut self, now: Instant) -> bool {
        self.retry_at.replace(now + GROUP_RETRY).is_none()
    }
}

/// Result of applying choices queued from the Add window.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GroupSync {
    pub updated: Option<Automation>,
    pub rejected: Vec<String>,
}

/// Apply pending group choices for torrents that now exist. `save` persists
/// the updated settings; choices are removed only after it succeeds. An empty
/// choice clears the group, also of a torrent that is gone. A torrent missing
/// from `job_ids` keeps its group: the saved list may have failed to load.
pub fn apply_group_choices(
    current: &Automation,
    pending: &mut HashMap<String, String>,
    job_ids: &HashSet<String>,
    save: impl FnOnce(&Automation) -> Result<(), String>,
) -> Result<GroupSync, String> {
    let mut next = current.clone();
    pending.retain(|id, group| group.is_empty() || job_ids.contains(id));
    let choices: Vec<(String, String)> = pending
        .iter()
        .map(|(id, group)| (id.clone(), group.clone()))
        .collect();
    let mut consumed = Vec::new();
    let mut rejected = Vec::new();
    for (id, group) in choices {
        if group.is_empty() {
            next.group_of.remove(&id);
            consumed.push(id);
        } else if next.assign_group(&id, &group) {
            consumed.push(id);
        } else {
            rejected.push(format!("speed group \"{group}\" no longer exists"));
            consumed.push(id);
        }
    }
    let changed = next != *current;
    if changed {
        save(&next)?;
    }
    for id in consumed {
        pending.remove(&id);
    }
    Ok(GroupSync {
        updated: changed.then_some(next),
        rejected,
    })
}

/// Scheduled-speed state for one second: the caps to use given the manual
/// speed mode, the schedule, and the base caps. Reduced mode, also a temporary
/// one, always wins; a live schedule window beats the normal caps. A metered
/// network can lower all of them.
pub fn effective_caps_at(
    settings: &crate::store::Settings,
    auto: &Automation,
    weekday: u8,
    minute: u16,
) -> (u32, u32) {
    let caps = scheduled_caps(settings, auto, weekday, minute);
    crate::commands::for_network(settings, caps)
}

fn scheduled_caps(
    settings: &crate::store::Settings,
    auto: &Automation,
    weekday: u8,
    minute: u16,
) -> (u32, u32) {
    if settings.is_reduced() {
        return (settings.alt_down_cap_kbps, settings.alt_up_cap_kbps);
    }
    if auto.schedule_enabled {
        if let Some(caps) = schedule_caps(&auto.schedule, weekday, minute) {
            return caps;
        }
    }
    (settings.down_cap_kbps, settings.up_cap_kbps)
}

/// `ts` moved to the local clock, so formatting it as UTC shows the local day.
/// Stays UTC when the system cannot say.
pub fn local_unix(ts: u64) -> u64 {
    shift_to_local(ts).unwrap_or(ts)
}

/// The next moment after `now` when local clocks show `minute` of the day.
pub fn next_local_time(now: u64, minute: u16) -> u64 {
    const DAY: i64 = 86_400;
    let offset = local_offset_secs(now);
    let local = now as i64 + offset;
    let mut target = local - local.rem_euclid(DAY) + i64::from(minute) * 60;
    if target <= local {
        target += DAY;
    }
    let guess = (target - offset) as u64;
    // The clocks may change in between.
    let at_target = target - local_offset_secs(guess);
    (at_target as u64).max(now + 1)
}

/// Seconds east of UTC for the local zone at `ts` (0 when unknown).
pub fn local_offset_secs(ts: u64) -> i64 {
    local_unix(ts) as i64 - ts as i64
}

#[cfg(windows)]
fn shift_to_local(ts: u64) -> Option<u64> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };
    // FILETIME counts 100 ns ticks since 1601-01-01.
    const UNIX_EPOCH_SECS: u64 = 11_644_473_600;
    let ticks = ts.checked_add(UNIX_EPOCH_SECS)?.checked_mul(10_000_000)?;
    let mut file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: both are plain C structs, and every pointer outlives its call.
    let ok = unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&file, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut file) != 0
    };
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    ok.then(|| (ticks / 10_000_000).saturating_sub(UNIX_EPOCH_SECS))
}

#[cfg(unix)]
fn shift_to_local(ts: u64) -> Option<u64> {
    let time = libc::time_t::try_from(ts).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `tm` is a valid out-pointer; localtime_r fills it.
    let ok = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    ok.then(|| ts.saturating_add_signed(tm.tm_gmtoff as i64))
}

#[cfg(not(any(windows, unix)))]
fn shift_to_local(_ts: u64) -> Option<u64> {
    None
}

/// Local `(weekday 0 = Monday, minute of day)` right now.
#[cfg(windows)]
pub fn local_time_now() -> (u8, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: `st` is a valid out-pointer for the duration of the call.
    unsafe { GetLocalTime(&mut st) };
    // Windows counts Sunday as 0.
    let weekday = ((st.wDayOfWeek + 6) % 7) as u8;
    (weekday, st.wHour * 60 + st.wMinute)
}

/// Local `(weekday 0 = Monday, minute of day)` right now (Unix).
#[cfg(unix)]
pub fn local_time_now() -> (u8, u16) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let time = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `tm` is a valid out-pointer; localtime_r fills it.
    let ok = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    if ok {
        // tm_wday counts Sunday as 0.
        let weekday = (tm.tm_wday + 6).rem_euclid(7) as u8;
        return (weekday, (tm.tm_hour * 60 + tm.tm_min) as u16);
    }
    utc_time(secs)
}

/// UTC fallback for platforms without a local-time call.
#[cfg(not(any(windows, unix)))]
pub fn local_time_now() -> (u8, u16) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    utc_time(secs)
}

#[cfg(not(windows))]
fn utc_time(secs: u64) -> (u8, u16) {
    // 1970-01-01 was a Thursday (weekday 3 with Monday = 0).
    let days = secs / 86_400;
    (((days + 3) % 7) as u8, ((secs % 86_400) / 60) as u16)
}

/// `.torrent` files waiting in a watch folder, oldest name first. Files
/// already renamed to `.added` or `.failed` are not listed.
pub fn scan_watch_dir(dir: &Path) -> Vec<PathBuf> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "automation: cannot read watch folder {}: {e}",
                    dir.display()
                );
            }
            return Vec::new();
        }
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry.path()),
            Err(e) => {
                log::warn!("automation: cannot read entry in {}: {e}", dir.display());
                None
            }
        })
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
        })
        .collect();
    out.sort();
    out
}

/// Mark a watch-folder file as handled by appending `.added` (or `.failed`)
/// so it is not picked up again. Returns the new path.
pub fn mark_watch_file(path: &Path, ok: bool) -> std::io::Result<PathBuf> {
    let suffix = if ok { "added" } else { "failed" };
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    let target = path.with_file_name(name);
    std::fs::rename(path, &target)?;
    Ok(target)
}

/// Values a completion script can use.
#[derive(Debug, Clone)]
pub struct ScriptVars<'a> {
    pub name: &'a str,
    pub path: &'a str,
    pub infohash: &'a str,
    pub size_bytes: u64,
}

/// Expand `%N` (name), `%F` (path), `%I` (infohash) and `%Z` (size in bytes)
/// in a command template. `%%` is a literal percent sign. Substituted values
/// stay one argument. On Unix only reference the environment variables:
/// torrent metadata must never become shell source.
pub fn expand_script(template: &str, vars: &ScriptVars) -> String {
    #[cfg(unix)]
    let (name, path, hash) = ("$PT_NAME", "$PT_PATH", "$PT_INFOHASH");
    #[cfg(not(unix))]
    let (name, path, hash) = (
        cmd_argument(vars.name, "PT_NAME"),
        cmd_argument(vars.path, "PT_PATH"),
        cmd_argument(vars.infohash, "PT_INFOHASH"),
    );
    #[cfg(not(unix))]
    let (name, path, hash) = (name.as_str(), path.as_str(), hash.as_str());
    let mut out = String::with_capacity(template.len() + 32);
    // A value inside quotes of the template gets none of its own: they would
    // end the quotes there and leave the value outside.
    let mut quoted = false;
    let add = |out: &mut String, quoted: bool, value: &str| {
        let quote = if quoted { "" } else { "\"" };
        out.extend([quote, value, quote]);
    };
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            if c == '"' {
                quoted = !quoted;
            } else if cfg!(unix) && c == '\\' {
                // `sh` takes the next character as it is.
                out.extend(chars.next());
            }
            continue;
        }
        match chars.next() {
            Some('N') => add(&mut out, quoted, name),
            Some('F') => add(&mut out, quoted, path),
            Some('I') => add(&mut out, quoted, hash),
            Some('Z') => out.push_str(&vars.size_bytes.to_string()),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// `value` without what could end its quotes or the line in `cmd`. A Windows
/// file name holds none of it, but the name in a torrent can hold anything.
#[cfg_attr(unix, allow(dead_code))]
fn cmd_safe(value: &str) -> String {
    let unsafe_char = |c: char| c == '"' || c.is_control();
    value.chars().filter(|c| !unsafe_char(*c)).collect()
}

/// `value` as it can stand between quotes for `cmd`. That expands `%NAME%` there
/// too, so a value holding a percent sign is passed through `variable` (set by
/// [`spawn_script`]): what a variable expands to is not expanded again.
#[cfg_attr(unix, allow(dead_code))]
fn cmd_argument(value: &str, variable: &str) -> String {
    if value.contains('%') {
        format!("%{variable}%")
    } else {
        cmd_safe(value)
    }
}

/// Run the completion script through the platform shell without a console
/// window. Returns once the process has started; its exit is not awaited so
/// a slow script never stalls the worker.
pub fn spawn_script(
    template: &str,
    vars: &ScriptVars,
    working_dir: Option<&Path>,
) -> std::io::Result<()> {
    let command = expand_script(template, vars);
    #[cfg(windows)]
    let mut cmd = std::process::Command::new("cmd");
    // `raw_arg` hands the line to cmd untouched so the quotes added by
    // `expand_script` survive.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.arg("/C").raw_arg(format!("\"{command}\""));
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    let mut cmd = {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c").arg(&command);
        cmd
    };
    if let Some(dir) = working_dir.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    // `cmd` pastes a variable into the line before it reads the line, so there
    // the values must be harmless as well. `sh` never does that.
    #[cfg(windows)]
    let value = cmd_safe;
    #[cfg(not(windows))]
    let value = str::to_owned;
    cmd.env("PT_NAME", value(vars.name))
        .env("PT_PATH", value(vars.path))
        .env("PT_INFOHASH", value(vars.infohash))
        .env("PT_SIZE", vars.size_bytes.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    // Reap the child off-thread so it never lingers as a zombie handle.
    std::thread::spawn(move || {
        if let Err(e) = child.wait() {
            log::warn!("automation: cannot wait for completion script: {e}");
        }
    });
    Ok(())
}

/// Move one finished download's files into `new_base`, keeping the layout.
/// `files` are paths relative to `old_base`. Missing sources are skipped
/// (partial or deselected files); an existing destination is an error so
/// nothing is overwritten. Falls back to copy + delete across volumes.
pub fn move_files(old_base: &Path, new_base: &Path, files: &[String]) -> std::io::Result<usize> {
    let mut moved = 0;
    for rel in files {
        if rel.split(['/', '\\']).any(|part| part == "..") || Path::new(rel).is_absolute() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unsafe path in torrent: {rel}"),
            ));
        }
        let from = old_base.join(rel);
        if !from.is_file() {
            continue;
        }
        let to = new_base.join(rel);
        if to.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("destination exists: {}", to.display()),
            ));
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::rename(&from, &to).is_err() {
            std::fs::copy(&from, &to)?;
            std::fs::remove_file(&from)?;
        }
        moved += 1;
    }
    // Tidy up directories the move emptied, deepest first, stopping at the
    // base itself only if it is empty too.
    let mut dirs: Vec<PathBuf> = files
        .iter()
        .filter_map(|rel| old_base.join(rel).parent().map(Path::to_path_buf))
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for dir in dirs {
        if dir.starts_with(old_base) {
            if let Err(e) = std::fs::remove_dir(&dir) {
                log::warn!(
                    "automation: cannot remove emptied folder {}: {e}",
                    dir.display()
                );
            }
        }
    }
    Ok(moved)
}

const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Bitmask from seven day flags, Monday first.
pub fn days_mask(flags: &[bool]) -> u8 {
    flags
        .iter()
        .take(7)
        .enumerate()
        .filter(|(_, on)| **on)
        .fold(0u8, |m, (i, _)| m | (1 << i))
}

/// Short label for a day mask: "Every day", "Mon-Fri", "Sat, Sun", ...
pub fn days_label(mask: u8) -> String {
    let mask = mask & ALL_DAYS;
    if mask == ALL_DAYS {
        return "Every day".to_owned();
    }
    if mask == 0 {
        return "No days".to_owned();
    }
    let on: Vec<usize> = (0..7).filter(|i| mask & (1 << i) != 0).collect();
    let contiguous = on.windows(2).all(|w| w[1] == w[0] + 1);
    if on.len() >= 3 && contiguous {
        return format!("{}-{}", DAY_NAMES[on[0]], DAY_NAMES[on[on.len() - 1]]);
    }
    on.iter()
        .map(|i| DAY_NAMES[*i])
        .collect::<Vec<_>>()
        .join(", ")
}

/// Minutes since midnight from "H:MM" or "HH:MM"; `None` when malformed.
pub fn parse_hhmm(text: &str) -> Option<u16> {
    let (h, m) = text.trim().split_once(':')?;
    if m.len() != 2 || h.is_empty() || h.len() > 2 {
        return None;
    }
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

pub fn fmt_hhmm(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn fmt_cap(kbps: u32) -> String {
    if kbps == 0 {
        "unlimited".to_owned()
    } else {
        format!("{kbps} KiB/s")
    }
}

/// One line describing a rule's window, for the schedule list.
pub fn describe_window(rule: &ScheduleRule) -> String {
    format!(
        "{} {}-{}",
        days_label(rule.days),
        fmt_hhmm(rule.start_min),
        fmt_hhmm(rule.end_min)
    )
}

/// "Down 500 KiB/s · Up unlimited".
pub fn describe_caps(down_kbps: u32, up_kbps: u32) -> String {
    format!("Down {} · Up {}", fmt_cap(down_kbps), fmt_cap(up_kbps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_inside_its_quotes_on_the_cmd_line() {
        let argument = |value: &str| cmd_argument(value, "PT_NAME");
        assert_eq!(argument("Show & more"), "Show & more");
        assert_eq!(argument("a\" & calc & \"b\r\nc"), "a & calc & bc");
        // `cmd` would fill in the variable here, and read the result again.
        assert_eq!(argument("%PT_NAME%\" & calc"), "%PT_NAME%");
        assert_eq!(cmd_safe("%PT_NAME%\" & calc\n"), "%PT_NAME% & calc");
    }
}
