use crate::store::{Feed, Store, StoreError};
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Http {
    fn fetch(&self, url: &str) -> Result<String, String>;
}

pub struct RealHttp {
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
}

const MAX_BODY: usize = 1_048_576;

impl RealHttp {
    pub fn new() -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { rt, client })
    }
    pub fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        debug_assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "RealHttp::fetch_bytes must not run inside a Tokio runtime"
        );
        self.rt.block_on(async {
            let mut resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?;
            if let Some(len) = resp.content_length() {
                if len > MAX_BODY as u64 {
                    return Err("download exceeds 1 MB".to_owned());
                }
            }
            let mut out = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                if out.len() + chunk.len() > MAX_BODY {
                    return Err("download exceeds 1 MB".to_owned());
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        })
    }
}

impl Http for RealHttp {
    fn fetch(&self, url: &str) -> Result<String, String> {
        let bytes = self.fetch_bytes(url)?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollReport {
    pub added: Vec<(String, String)>,
    pub errors: Vec<(String, String)>,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn entry_time(entry: &feed_rs::model::Entry) -> Option<u64> {
    entry
        .published
        .or(entry.updated)
        .map(|dt| dt.timestamp().max(0) as u64)
}

fn supported_link(link: &str) -> bool {
    if link.starts_with("magnet:?xt=") {
        return true;
    }
    let lower = link.to_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    (link.starts_with("http://") || link.starts_with("https://")) && path.ends_with(".torrent")
}

pub struct NewLink {
    pub feed_id: String,
    pub link: String,
    pub title: String,
    pub key: String,
}

pub struct FetchedFeed {
    pub seen: Option<u64>,
    pub fresh: Vec<NewLink>,
    pub baselining: bool,
}

fn poll_one<H: Http>(feed: &Feed, http: &H, now: u64) -> Result<FetchedFeed, String> {
    let xml = http.fetch(&feed.url)?;
    let parsed = feed_rs::parser::parse(xml.as_bytes()).map_err(|e| format!("parse: {e}"))?;
    let needle = feed.filter.trim().to_lowercase();
    let baselining = feed.last_seen.is_none() && feed.seen.is_empty();
    let mut seen = feed.last_seen;
    let mut fresh = Vec::new();
    if needle.is_empty() {
        return Ok(FetchedFeed {
            seen,
            fresh,
            baselining,
        });
    }
    for entry in &parsed.entries {
        let title = entry.title.clone().map(|t| t.content).unwrap_or_default();
        if !title.to_lowercase().contains(&needle) {
            continue;
        }
        let Some(link) = entry.links.first().map(|l| l.href.clone()) else {
            continue;
        };
        if !supported_link(&link) {
            continue;
        }
        let key = if entry.id.is_empty() {
            link.clone()
        } else {
            entry.id.clone()
        };
        if feed.seen.iter().any(|s| s == &key) {
            continue;
        }
        if let Some(t) = entry_time(entry).map(|t| t.min(now)) {
            seen = Some(seen.unwrap_or(0).max(t));
        }
        fresh.push(NewLink {
            feed_id: feed.id.clone(),
            link,
            title,
            key,
        });
    }
    Ok(FetchedFeed {
        seen,
        fresh,
        baselining,
    })
}

pub fn fetch_one<H: Http>(http: &H, feed: &Feed, now: u64) -> Result<FetchedFeed, String> {
    poll_one(feed, http, now)
}

pub fn commit_feed(
    store: &Store,
    feed_id: &str,
    seen: Option<u64>,
    keys: &[String],
) -> Result<bool, StoreError> {
    let list = store.load_feeds()?;
    let Some(mut current) = list.into_iter().find(|f| f.id == feed_id) else {
        return Ok(false);
    };
    current.last_seen = seen;
    for key in keys {
        if !current.seen.iter().any(|s| s == key) {
            current.seen.push(key.clone());
        }
    }
    if current.seen.len() > 500 {
        current.seen.drain(..current.seen.len() - 500);
    }
    store.add_feed(&current)?;
    Ok(true)
}

pub fn unstage_key(store: &Store, feed_id: &str, key: &str) -> Result<(), StoreError> {
    let list = store.load_feeds()?;
    let Some(mut current) = list.into_iter().find(|f| f.id == feed_id) else {
        return Ok(());
    };
    current.seen.retain(|s| s != key);
    store.add_feed(&current)
}

pub type CandidateSet = (Vec<NewLink>, Vec<(String, String)>);

pub fn fetch_candidates<H: Http>(
    store: &Store,
    http: &H,
    now: u64,
) -> Result<CandidateSet, StoreError> {
    let mut links = Vec::new();
    let mut errors = Vec::new();
    for feed in store.load_feeds()? {
        match fetch_one(http, &feed, now) {
            Ok(fetched) => {
                let keys: Vec<String> = fetched.fresh.iter().map(|item| item.key.clone()).collect();
                match commit_feed(store, &feed.id, fetched.seen, &keys) {
                    Ok(true) => {
                        if !fetched.baselining {
                            links.extend(fetched.fresh);
                        }
                    }
                    Ok(false) => {}
                    Err(e) => errors.push((feed.id.clone(), format!("save: {e}"))),
                }
            }
            Err(e) => errors.push((feed.id.clone(), e)),
        }
    }
    Ok((links, errors))
}

pub fn poll_feeds<H: Http>(
    store: &Store,
    http: &H,
    now: u64,
    add: &mut dyn FnMut(&str, &str) -> Result<(), String>,
) -> Result<PollReport, StoreError> {
    let (links, mut errors) = fetch_candidates(store, http, now)?;
    let mut report = PollReport {
        added: Vec::new(),
        errors: std::mem::take(&mut errors),
    };
    for item in &links {
        match add(&item.link, &item.title) {
            Ok(()) => report.added.push((item.feed_id.clone(), item.link.clone())),
            Err(e) => {
                if let Err(save_err) = unstage_key(store, &item.feed_id, &item.key) {
                    report
                        .errors
                        .push((item.feed_id.clone(), format!("save: {save_err}")));
                }
                report.errors.push((item.feed_id.clone(), e));
            }
        }
    }
    Ok(report)
}
