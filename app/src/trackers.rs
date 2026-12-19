pub const DEFAULT_TRACKER_LIST_URL: &str =
    "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt";

pub const UPDATE_INTERVAL_SECS: u64 = 86_400;

/// First retry delay after a failed tracker fetch, in seconds. Doubles with
/// each consecutive failure up to `MAX_RETRY_DELAY_SECS`.
pub const RETRY_BASE_SECS: u64 = 300;
pub const MAX_RETRY_DELAY_SECS: u64 = 3600;

pub fn needs_update(updated_at: u64, now: u64) -> bool {
    now.saturating_sub(updated_at) >= UPDATE_INTERVAL_SECS
}

/// Delay before the next attempt after `failures` consecutive failures.
pub fn retry_delay(failures: u32) -> u64 {
    if failures == 0 {
        return 0;
    }
    let shift = (failures - 1).min(20);
    RETRY_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_RETRY_DELAY_SECS)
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

/// URL to fetch now, or `None` when the list is fresh or still in failure
/// backoff. Read under the store lock; the fetch itself happens with no lock.
pub fn stale_url(store: &crate::store::Store, now: u64) -> Result<Option<String>, String> {
    let settings = store.load_settings().map_err(|e| e.to_string())?;
    if !needs_update(settings.trackers_updated_at, now) {
        return Ok(None);
    }
    if now < settings.trackers_retry_at {
        return Ok(None);
    }
    Ok(Some(settings.tracker_list_url))
}

/// Store a successfully fetched list: raw bytes, fetch time, and reset the
/// failure backoff. An empty parse is rejected so the old list stays.
pub fn apply_fetch(store: &crate::store::Store, raw: &[u8], now: u64) -> Result<usize, String> {
    let list = parse_tracker_list(raw);
    if list.is_empty() {
        return Err("tracker list parsed to nothing; keeping old list".to_owned());
    }
    store.save_trackers(raw).map_err(|e| e.to_string())?;
    let mut settings = store.load_settings().map_err(|e| e.to_string())?;
    settings.trackers_updated_at = now;
    settings.trackers_failures = 0;
    settings.trackers_retry_at = 0;
    store.save_settings(&settings).map_err(|e| e.to_string())?;
    Ok(list.len())
}

/// Record a failed fetch: bump the failure count and set the next allowed
/// attempt time. The previous list and timestamp stay untouched.
pub fn record_failure(store: &crate::store::Store, now: u64) -> Result<u64, String> {
    let mut settings = store.load_settings().map_err(|e| e.to_string())?;
    settings.trackers_failures = settings.trackers_failures.saturating_add(1);
    let delay = retry_delay(settings.trackers_failures);
    settings.trackers_retry_at = now.saturating_add(delay);
    store.save_settings(&settings).map_err(|e| e.to_string())?;
    Ok(delay)
}

/// Apply a fetch only if `expected_url` is still the configured list URL.
/// Returns `Ok(None)` when the setting changed during the network call.
pub fn apply_fetch_if_url(
    store: &crate::store::Store,
    expected_url: &str,
    raw: &[u8],
    now: u64,
) -> Result<Option<usize>, String> {
    let settings = store.load_settings().map_err(|e| e.to_string())?;
    if settings.tracker_list_url != expected_url {
        return Ok(None);
    }
    apply_fetch(store, raw, now).map(Some)
}

/// Record a fetch failure only if `expected_url` is still configured.
pub fn record_failure_if_url(
    store: &crate::store::Store,
    expected_url: &str,
    now: u64,
) -> Result<Option<u64>, String> {
    let settings = store.load_settings().map_err(|e| e.to_string())?;
    if settings.tracker_list_url != expected_url {
        return Ok(None);
    }
    record_failure(store, now).map(Some)
}

/// Fetch the tracker list when it is stale (24h), persist the raw bytes and
/// the fetch time, and return the parsed count. `Ok(None)` means still fresh
/// (or in failure backoff) and nothing was fetched. Any failure leaves the
/// previous list and timestamp untouched and backs off before the next try.
pub fn refresh_if_needed(
    store: &crate::store::Store,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    now: u64,
) -> Result<Option<usize>, String> {
    let settings = store.load_settings().map_err(|e| e.to_string())?;
    if !needs_update(settings.trackers_updated_at, now) || now < settings.trackers_retry_at {
        return Ok(None);
    }
    let raw = match fetch(&settings.tracker_list_url) {
        Ok(raw) => raw,
        Err(e) => {
            log::warn!("trackers: refresh failed, backing off: {e}");
            if let Err(se) = record_failure(store, now) {
                log::warn!("trackers: cannot record refresh failure: {se}");
            }
            return Err(e);
        }
    };
    match apply_fetch(store, &raw, now) {
        Ok(n) => Ok(Some(n)),
        Err(e) => {
            log::warn!("trackers: cannot apply fetched list: {e}");
            if let Err(se) = record_failure(store, now) {
                log::warn!("trackers: cannot record refresh failure: {se}");
            }
            Err(e)
        }
    }
}
