//! Download settings a followed show hands to its new downloads. An unset value
//! uses the global setting.

use crate::catch_up;
use crate::commands::CmdError;
use crate::engine::{Backend, Engine, EngineError, Priority};
use crate::series::{title_matches_series, Series};
use crate::store::Store;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShowDownload {
    /// Speed group name; empty is none.
    #[serde(default)]
    pub speed_group: String,
    /// Seed-to-ratio goal; 0 uses the global goal.
    #[serde(default)]
    pub ratio: f32,
    /// Seeding time goal; 0 uses the global goal.
    #[serde(default)]
    pub seed_minutes: u32,
    #[serde(default)]
    pub priority: Option<Priority>,
}

// The ratio is never NaN: it is range checked before it is stored.
impl Eq for ShowDownload {}

/// Give a job just added for a show its seeding goals and priority. The speed
/// group is queued by the caller, which owns the group file.
pub fn apply<B: Backend>(
    engine: &mut Engine<B>,
    job_id: &str,
    show: &ShowDownload,
) -> Result<(), EngineError> {
    if show.ratio > 0.0 || show.seed_minutes > 0 {
        let mut limits = engine.torrent_limits(job_id);
        limits.ratio = show.ratio;
        limits.seed_minutes = show.seed_minutes;
        engine.set_torrent_limits(job_id, limits)?;
    }
    if let Some(priority) = show.priority {
        engine.set_priority(job_id, priority)?;
    }
    Ok(())
}

/// The panel's fields for one show, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadForm {
    pub speed_group: String,
    /// Empty uses the global goal.
    pub ratio: String,
    pub seed_minutes: String,
    pub priority: Option<Priority>,
    /// Release groups, comma separated, best first.
    pub groups: String,
    pub ranked: bool,
    pub wait_hours: String,
    /// Older episodes a day; empty is no limit.
    pub per_day: String,
}

fn number<T: std::str::FromStr + Default>(text: &str, what: &str) -> Result<T, CmdError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(T::default());
    }
    text.parse()
        .map_err(|_| CmdError::new("bad_series", format!("{what} must be a whole number")))
}

fn blank_zero(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        n.to_string()
    }
}

fn load(store: &Store, series_id: &str) -> Result<Series, CmdError> {
    store
        .load_series()?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or_else(|| CmdError::new("not_found", "series not found"))
}

pub fn form(store: &Store, series_id: &str) -> Result<DownloadForm, CmdError> {
    let series = load(store, series_id)?;
    let d = &series.download;
    Ok(DownloadForm {
        speed_group: d.speed_group.clone(),
        ratio: if d.ratio > 0.0 {
            d.ratio.to_string()
        } else {
            String::new()
        },
        seed_minutes: blank_zero(d.seed_minutes.into()),
        priority: d.priority,
        groups: series.profile.preferred_groups.join(", "),
        ranked: series.profile.ranked_groups,
        wait_hours: blank_zero(series.profile.wait_hours),
        per_day: blank_zero(series.catch_up.as_ref().map_or(0, |c| c.per_day.into())),
    })
}

/// Save the panel. Downloads already in the list are left as they are.
pub fn save(store: &Store, series_id: &str, form: &DownloadForm) -> Result<(), CmdError> {
    let mut series = load(store, series_id)?;
    let ratio = match form.ratio.trim() {
        "" => 0.0,
        text => text
            .parse::<f32>()
            .ok()
            .filter(|r| (0.0..=1000.0).contains(r))
            .ok_or_else(|| CmdError::new("bad_series", "ratio must be between 0 and 1000"))?,
    };
    series.download = ShowDownload {
        speed_group: form.speed_group.clone(),
        ratio,
        seed_minutes: number(&form.seed_minutes, "seeding minutes")?,
        priority: form.priority,
    };

    let before = series.profile.clone();
    series.profile.preferred_groups = form
        .groups
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_owned)
        .collect();
    series.profile.ranked_groups = form.ranked;
    series.profile.wait_hours = number(&form.wait_hours, "wait hours")?;
    // A direct quality edit unlinks the preset, as in the other editor.
    if series.profile != before {
        series.preset_id = None;
    }

    set_per_day(store, &mut series, number(&form.per_day, "episodes a day")?)?;
    store.upsert_series(&series)?;
    Ok(())
}

/// Change the daily limit; 0 removes it and lets everything queued start.
fn set_per_day(store: &Store, series: &mut Series, per_day: u32) -> Result<(), CmdError> {
    if per_day == 0 {
        series.catch_up = None;
        return Ok(());
    }
    if let Some(catch_up) = series.catch_up.as_mut() {
        catch_up.per_day = per_day;
        return Ok(());
    }
    let caches = store.load_all_entry_caches()?;
    let titles: Vec<&str> = caches
        .iter()
        .flat_map(|(_, list)| list)
        .map(|e| e.title.as_str())
        .chain(series.follow_queue.iter().map(|p| p.title.as_str()))
        .filter(|t| title_matches_series(series, t))
        .collect();
    series.catch_up = Some(catch_up::starting(series, per_day, titles));
    Ok(())
}

/// Drop the older episodes still waiting their turn.
pub fn stop_catch_up(store: &Store, series_id: &str) -> Result<(), CmdError> {
    let mut series = load(store, series_id)?;
    catch_up::stop(&mut series);
    store.upsert_series(&series)?;
    Ok(())
}

/// Releases waiting for a better group: (episode, release title, when it
/// downloads anyway), soonest first.
pub fn holds(series: &Series) -> Vec<(String, String, u64)> {
    let mut out: Vec<(String, String, u64)> = series
        .episodes
        .iter()
        .filter(|(_, st)| st.job_id.is_empty())
        .filter_map(|(key, st)| {
            Some((
                key.clone(),
                st.held_title.clone()?,
                st.pending_upgrade_until?,
            ))
        })
        .collect();
    out.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    out
}

/// "2026-12-25 18:30" in local time.
pub fn when(ts: u64) -> String {
    let local = crate::automation::local_unix(ts);
    format!(
        "{} {:02}:{:02}",
        crate::stats::fmt_date(local),
        local % 86_400 / 3_600,
        local % 3_600 / 60
    )
}
