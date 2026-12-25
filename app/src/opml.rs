//! Exchange feed subscriptions with other readers as OPML. Only the feed name
//! and address travel; rules and followed shows stay here.

use crate::commands::{self, CmdError};
use crate::store::{Feed, Store};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::HashSet;
use std::fmt;

/// Larger files are not subscription lists.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpmlError {
    TooLarge,
    NotOpml,
    Malformed(String),
}

impl fmt::Display for OpmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the file is too large to be a feed list"),
            Self::NotOpml => write!(f, "this is not an OPML file"),
            Self::Malformed(e) => write!(f, "the file is damaged: {e}"),
        }
    }
}

impl std::error::Error for OpmlError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStatus {
    New,
    Subscribed,
    Repeated,
    Invalid,
}

impl ImportStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::New => "Will be added",
            Self::Subscribed => "Already added",
            Self::Repeated => "Listed twice",
            Self::Invalid => "Not a web address",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRow {
    pub name: String,
    pub url: String,
    pub status: ImportStatus,
}

fn attribute(tag: &BytesStart, wanted: &str) -> Result<Option<String>, OpmlError> {
    for attr in tag.attributes() {
        let attr = attr.map_err(|e| OpmlError::Malformed(e.to_string()))?;
        if attr.key.as_ref().eq_ignore_ascii_case(wanted.as_bytes()) {
            let value = attr
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| OpmlError::Malformed(e.to_string()))?;
            return Ok(Some(value.trim().to_owned()));
        }
    }
    Ok(None)
}

/// Every outline carrying a feed address, folders flattened.
fn outlines(text: &str) -> Result<Vec<(String, String)>, OpmlError> {
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut out = Vec::new();
    let mut is_opml = false;
    let mut depth = 0usize;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| OpmlError::Malformed(e.to_string()))?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.name();
                if depth == 0 {
                    is_opml = name.as_ref().eq_ignore_ascii_case(b"opml");
                    if !is_opml {
                        return Err(OpmlError::NotOpml);
                    }
                }
                if !empty {
                    depth += 1;
                }
                if name.as_ref().eq_ignore_ascii_case(b"outline") {
                    if let Some(url) = attribute(&tag, "xmlUrl")? {
                        let title = match attribute(&tag, "title")? {
                            Some(t) if !t.is_empty() => t,
                            _ => attribute(&tag, "text")?.unwrap_or_default(),
                        };
                        out.push((title, url));
                    }
                }
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof => break,
            _ => {}
        }
    }
    if !is_opml {
        return Err(OpmlError::NotOpml);
    }
    if depth != 0 {
        return Err(OpmlError::Malformed("the file ends too early".to_owned()));
    }
    Ok(out)
}

/// Read a file and say what importing each feed in it would do.
pub fn preview(text: &str, existing: &[Feed]) -> Result<Vec<ImportRow>, OpmlError> {
    if text.len() as u64 > MAX_BYTES {
        return Err(OpmlError::TooLarge);
    }
    let mut seen = HashSet::new();
    Ok(outlines(text)?
        .into_iter()
        .map(|(name, url)| {
            let status = if !commands::feed_url_ok(&url) {
                ImportStatus::Invalid
            } else if existing.iter().any(|f| f.url == url) {
                ImportStatus::Subscribed
            } else if !seen.insert(url.clone()) {
                ImportStatus::Repeated
            } else {
                ImportStatus::New
            };
            ImportRow { name, url, status }
        })
        .collect())
}

/// Add the feeds marked new, skipping any added since the preview. Returns how
/// many were added.
pub fn import(store: &Store, rows: &[ImportRow]) -> Result<usize, CmdError> {
    let mut added = 0;
    for row in rows.iter().filter(|r| r.status == ImportStatus::New) {
        if store.load_feeds()?.iter().any(|f| f.url == row.url) {
            continue;
        }
        commands::add_feed_subscription(store, &row.url, &row.name)?;
        added += 1;
    }
    Ok(added)
}

fn escape(text: &str) -> String {
    let printable: String = text.chars().filter(|c| !c.is_control()).collect();
    quick_xml::escape::escape(printable.as_str()).into_owned()
}

fn feed_name(feed: &Feed) -> String {
    if !feed.name.trim().is_empty() {
        return feed.name.trim().to_owned();
    }
    url::Url::parse(&feed.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "Feed".to_owned())
}

pub fn export(feeds: &[Feed]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  <head><title>PixelTorrent feeds</title></head>\n  <body>\n",
    );
    for feed in feeds {
        let name = escape(&feed_name(feed));
        out.push_str(&format!(
            "    <outline type=\"rss\" text=\"{name}\" title=\"{name}\" xmlUrl=\"{}\"/>\n",
            escape(&feed.url)
        ));
    }
    out.push_str("  </body>\n</opml>\n");
    out
}

/// A long run of letters mixed with digits, the usual shape of a passkey.
fn looks_like_key(text: &str) -> bool {
    text.len() >= 16
        && text.chars().all(|c| c.is_ascii_alphanumeric())
        && text.chars().any(|c| c.is_ascii_digit())
        && text.chars().any(|c| c.is_ascii_alphabetic())
}

/// True when an address may carry a password or personal token.
pub fn may_be_private(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else {
        return false;
    };
    const NAMES: [&str; 8] = [
        "key", "pass", "token", "auth", "secret", "user", "uid", "hash",
    ];
    !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(name, value)| {
            let name = name.to_ascii_lowercase();
            (NAMES.iter().any(|n| name.contains(n)) && !value.is_empty()) || looks_like_key(&value)
        })
        || url
            .path_segments()
            .is_some_and(|mut parts| parts.any(looks_like_key))
}
