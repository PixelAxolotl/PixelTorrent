pub const DEFAULT_TRACKER_LIST_URL: &str =
    "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt";

pub const UPDATE_INTERVAL_SECS: u64 = 86_400;

pub fn needs_update(updated_at: u64, now: u64) -> bool {
    now.saturating_sub(updated_at) >= UPDATE_INTERVAL_SECS
}

pub fn parse_tracker_list(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if url::Url::parse(line).is_err() {
            continue;
        }
        if !out.iter().any(|seen| seen == line) {
            out.push(line.to_owned());
        }
    }
    out
}

/// Fetch the tracker list when it is stale (24h), persist the raw bytes and
/// the fetch time, and return the parsed count. `Ok(None)` means still fresh
/// and nothing was fetched. Any failure leaves the previous list and
/// timestamp untouched so the next tick retries.
pub fn refresh_if_needed(
    store: &crate::store::Store,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    now: u64,
) -> Result<Option<usize>, String> {
    let mut settings = store.load_settings().map_err(|e| e.to_string())?;
    if !needs_update(settings.trackers_updated_at, now) {
        return Ok(None);
    }
    let raw = fetch(&settings.tracker_list_url)?;
    let list = parse_tracker_list(&raw);
    if list.is_empty() {
        return Err("tracker list parsed to nothing; keeping old list".to_owned());
    }
    store.save_trackers(&raw).map_err(|e| e.to_string())?;
    settings.trackers_updated_at = now;
    store.save_settings(&settings).map_err(|e| e.to_string())?;
    Ok(Some(list.len()))
}
