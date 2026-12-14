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
