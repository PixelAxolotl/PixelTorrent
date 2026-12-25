//! Screenshots of every screen in the app.
//!
//! The list of screens is read from `ui/main.slint` itself, so a tab, a
//! settings section or a feed view added there is captured without touching
//! this file. `plan` stays pure so it can be tested; the window glue (setting
//! tabs, taking the snapshot) lives in `main.rs`.

use std::collections::BTreeSet;

/// One screen to capture: the tab state to set before taking the picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    /// File name without extension, e.g. `02-feeds-all-items`.
    pub file: String,
    pub active_tab: i32,
    pub detail_tab: Option<i32>,
    pub feed_view: Option<i32>,
    pub settings_section: Option<i32>,
    /// Open the RSS Downloader window on top.
    pub downloader: bool,
    /// Show the Add window (with an example source) instead of the main one.
    pub add_window: bool,
}

/// `settings-jump` value that scrolls the settings page to its Backup and
/// Restore buttons, which sit far down in the Background section.
pub const BACKUP_JUMP: i32 = 100;

/// Properties that hold a tab, section or view index. A new one in the UI
/// must be added to `plan`, and the test below fails until it is.
pub const KNOWN_INDEX_PROPERTIES: &[&str] =
    &["active-tab", "detail-tab", "feed-view", "settings-section"];

/// Every integer `<prop> == N` (or `!= N`) is compared against in the UI source.
fn values(src: &str, prop: &str) -> BTreeSet<i32> {
    let mut out = BTreeSet::new();
    for op in ["== ", "!= "] {
        let needle = format!("{prop} {op}");
        let mut rest = src;
        while let Some(at) = rest.find(&needle) {
            // A longer property name ending in `prop` (e.g. `x-active-tab`) is not ours.
            let before = rest[..at].chars().next_back();
            let tail = &rest[at + needle.len()..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-') {
                if let Ok(n) = digits.parse() {
                    out.insert(n);
                }
            }
            rest = tail;
        }
    }
    out
}

/// Feed views are compared as `root.feed-view` in the window and as `view` inside the tab strip.
fn feed_views(src: &str) -> BTreeSet<i32> {
    let mut out = values(src, "feed-view");
    out.extend(values(src, "view"));
    out
}

/// The label written next to `... == N` in the source, when it has one.
fn label(src: &str, prop: &str, n: i32) -> Option<String> {
    let needle = format!("{prop} == {n};");
    let at = src.find(&needle)?;
    let before = &src[..at];
    let key = before.rfind("label: \"")?;
    // The label must belong to the same element, a few lines above.
    if before[key..].lines().count() > 4 {
        return None;
    }
    let text = &before[key + "label: \"".len()..];
    Some(text[..text.find('"')?].to_owned())
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Screens to capture, in order, from the UI source text.
pub fn plan(src: &str) -> Vec<Screen> {
    let tab_names = [
        (0, "torrents"),
        (1, "feeds"),
        (2, "search"),
        (3, "settings"),
        (4, "calendar"),
    ];
    let mut screens: Vec<Screen> = Vec::new();
    let mut push = |name: String, s: Screen| {
        let mut s = s;
        s.file = format!("{:02}-{}", screens.len() + 1, name);
        screens.push(s);
    };
    let base = |tab: i32| Screen {
        file: String::new(),
        active_tab: tab,
        detail_tab: None,
        feed_view: None,
        settings_section: None,
        downloader: false,
        add_window: false,
    };
    for tab in values(src, "active-tab") {
        let name = tab_names
            .iter()
            .find(|(n, _)| *n == tab)
            .map(|(_, n)| (*n).to_owned())
            .or_else(|| label(src, "active-tab", tab).map(|l| slug(&l)))
            .unwrap_or_else(|| format!("tab{tab}"));
        match tab {
            0 => {
                push(name.clone(), base(tab));
                for d in values(src, "detail-tab") {
                    let mut s = base(tab);
                    s.detail_tab = Some(d);
                    push(format!("{name}-details-{d}"), s);
                }
            }
            1 => {
                for v in feed_views(src) {
                    let mut s = base(tab);
                    s.feed_view = Some(v);
                    push(format!("{name}-view-{v}"), s);
                }
                let mut s = base(tab);
                s.downloader = true;
                push(format!("{name}-rss-downloader"), s);
            }
            3 => {
                for sec in values(src, "settings-section") {
                    let mut s = base(tab);
                    s.settings_section = Some(sec);
                    let l = label(src, "settings-section", sec)
                        .map(|l| slug(&l))
                        .unwrap_or_else(|| format!("section-{sec}"));
                    push(format!("{name}-{l}"), s);
                }
                let mut s = base(tab);
                s.settings_section = Some(BACKUP_JUMP);
                push(format!("{name}-backup-and-restore"), s);
            }
            _ => push(name, base(tab)),
        }
    }
    let mut add = base(0);
    add.add_window = true;
    push("add-window".to_owned(), add);
    screens
}

/// Drop the details shots when no torrent can be shown in them.
pub fn plan_for(plan: &[Screen], has_torrent: bool) -> (Vec<Screen>, usize) {
    if has_torrent {
        return (plan.to_vec(), 0);
    }
    let kept: Vec<Screen> = plan
        .iter()
        .filter(|s| s.detail_tab.is_none())
        .cloned()
        .collect();
    let skipped = plan.len() - kept.len();
    (kept, skipped)
}

/// Names of every `property <int> ...-tab|-section|-view` the UI declares.
pub fn declared_index_properties(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in src.lines() {
        let line = line.trim();
        let Some(at) = line.find("property <int> ") else {
            continue;
        };
        let rest = &line[at + "property <int> ".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if name.ends_with("-tab") || name.ends_with("-section") || name.ends_with("-view") {
            out.insert(name);
        }
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// Encode RGBA8 pixels as a PNG (width * height * 4 bytes).
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in rgba.chunks(stride).take(height as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = z.write_all(&raw);
    let compressed = z.finish().unwrap_or_default();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &compressed);
    chunk(&mut png, b"IEND", &[]);
    png
}
