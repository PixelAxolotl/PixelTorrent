use crate::store::{Feed, Store, StoreError};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub trait Http {
    fn fetch(&self, url: &str) -> Result<String, String>;

    /// Fetch several addresses; the answers are in the same order.
    fn fetch_many(&self, urls: &[&str]) -> Vec<Result<String, String>> {
        urls.iter().map(|url| self.fetch(url)).collect()
    }
}

pub struct RealHttp {
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
    /// `true` = fetches allowed. Closed while the VPN is down.
    gate: Arc<AtomicBool>,
}

/// Most bytes of a feed or tracker list.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// Most bytes of a .torrent file. One of a large collection has several MiB of
/// piece hashes.
const MAX_TORRENT: usize = 32 * 1024 * 1024;
/// Servers asked for feeds at the same time.
const FEED_HOSTS_AT_ONCE: usize = 8;

/// Message for a failed feed fetch. A 403 means the host refused the
/// request (bot protection): say so with the URL instead of a bare status.
pub fn fetch_error_message(url: &str, status: Option<u16>, fallback: &str) -> String {
    if status == Some(403) {
        format!("feed refused the request (HTTP 403) for {url}")
    } else {
        fallback.to_owned()
    }
}

/// A failed download, with the HTTP status when the server gave one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub status: Option<u16>,
    pub message: String,
}

impl FetchError {
    fn other(message: impl ToString) -> Self {
        Self {
            status: None,
            message: message.to_string(),
        }
    }

    /// The server says the file is gone, so asking again is no use.
    pub fn is_permanent(&self) -> bool {
        matches!(self.status, Some(404 | 410))
    }
}

/// What ties an HTTP client to the VPN adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpBinding {
    /// Adapter name; used on Linux and macOS.
    pub interface: String,
    /// The adapter's address; used elsewhere (Windows).
    pub addr: std::net::IpAddr,
}

/// Message of a fetch refused because the gate is closed.
pub const WAITING_FOR_VPN: &str = "waiting for VPN";

/// Proxy, VPN binding and gate for downloads of .torrent files.
type AppNetwork = (Option<String>, Option<HttpBinding>, Arc<AtomicBool>);
static APP_NETWORK: std::sync::OnceLock<AppNetwork> = std::sync::OnceLock::new();

/// Set once at startup for [`RealHttp::for_app`].
pub fn set_app_network(
    proxy_url: Option<&str>,
    binding: Option<HttpBinding>,
    gate: Arc<AtomicBool>,
) {
    let _ = APP_NETWORK.set((proxy_url.map(str::to_owned), binding, gate));
}

/// The app's two HTTP clients. They are one client unless "Only download
/// while my VPN is connected" is on with "Pause feed checks too" off.
#[derive(Clone)]
pub struct AppHttp {
    /// Feeds, tracker list, blocklist and update checks.
    pub general: Arc<RealHttp>,
    /// .torrent files: held to the VPN whenever the kill switch is on.
    pub torrents: Arc<RealHttp>,
}

impl AppHttp {
    /// `vpn` is set when the kill switch is on: the adapter binding (None
    /// when it cannot be bound) and the gate. `hold_general` is "Pause feed
    /// checks too".
    pub fn new(
        proxy_url: Option<&str>,
        vpn: Option<(Option<&HttpBinding>, Arc<AtomicBool>)>,
        hold_general: bool,
    ) -> Result<Self, String> {
        // One cookie jar, so a bot-protection cookie serves both.
        let jar = Arc::new(reqwest::cookie::Jar::default());
        let Some((binding, gate)) = vpn else {
            let http = Arc::new(RealHttp::build(proxy_url, Bind::None, jar)?);
            return Ok(Self {
                general: http.clone(),
                torrents: http,
            });
        };
        let bind = binding.map_or(Bind::None, Bind::Adapter);
        let mut torrents = RealHttp::build(proxy_url, bind, jar.clone())?;
        torrents.set_network_gate(gate);
        let torrents = Arc::new(torrents);
        let general = if hold_general {
            torrents.clone()
        } else {
            Arc::new(RealHttp::build(proxy_url, Bind::None, jar)?)
        };
        Ok(Self { general, torrents })
    }
}

pub(crate) enum Bind<'a> {
    None,
    Address(std::net::IpAddr),
    Adapter(&'a HttpBinding),
}

/// Send what `builder` builds through the proxy, and hold it to `bind`. The one
/// place that decides this, for every HTTP client of the app.
pub(crate) fn route(
    mut builder: reqwest::ClientBuilder,
    proxy_url: Option<&str>,
    bind: Bind,
) -> Result<reqwest::ClientBuilder, String> {
    if let Some(url) = proxy_url.map(str::trim).filter(|u| !u.is_empty()) {
        let proxy = reqwest::Proxy::all(url).map_err(|e| format!("invalid proxy URL: {e}"))?;
        builder = builder.proxy(proxy);
    }
    // A proxy from the environment or the OS settings could take the
    // traffic around the adapter.
    if matches!(bind, Bind::Adapter(_)) && proxy_url.is_none_or(|u| u.trim().is_empty()) {
        builder = builder.no_proxy();
    }
    Ok(match bind {
        Bind::None => builder,
        Bind::Address(addr) => builder.local_address(addr),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Bind::Adapter(to) => builder.interface(&to.interface),
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Bind::Adapter(to) => builder.local_address(to.addr),
    })
}

impl RealHttp {
    pub fn new() -> Result<Self, String> {
        Self::with_proxy(None)
    }

    /// For one-off downloads inside the library: the app's proxy, and held to
    /// the VPN like the app's client.
    pub fn for_app() -> Result<Self, String> {
        match APP_NETWORK.get() {
            Some((proxy, binding, gate)) => {
                let mut http = Self::with_binding(proxy.as_deref(), binding.as_ref())?;
                http.set_network_gate(gate.clone());
                Ok(http)
            }
            None => Self::new(),
        }
    }

    /// False while the gate is closed: every fetch would fail.
    pub fn is_open(&self) -> bool {
        self.gate.load(Ordering::SeqCst)
    }

    /// Build the client with an optional `socks5://` or `http://` proxy.
    /// Empty/None disables proxying.
    pub fn with_proxy(proxy_url: Option<&str>) -> Result<Self, String> {
        Self::with_options(proxy_url, None)
    }

    /// Like `with_proxy`, and bind outgoing connections to `local_addr`.
    pub fn with_options(
        proxy_url: Option<&str>,
        local_addr: Option<std::net::IpAddr>,
    ) -> Result<Self, String> {
        let bind = local_addr.map_or(Bind::None, Bind::Address);
        Self::build(proxy_url, bind, Arc::default())
    }

    /// Like `with_proxy`, and hold outgoing connections to the VPN adapter:
    /// by interface on Linux and macOS (an address does not choose the route
    /// there), by local address on Windows. It is fixed when the client is
    /// built, so after a reconnect on a new address the app must restart.
    /// Known gap: name lookups go through the system resolver and cannot be
    /// bound to the adapter.
    pub fn with_binding(
        proxy_url: Option<&str>,
        binding: Option<&HttpBinding>,
    ) -> Result<Self, String> {
        let bind = binding.map_or(Bind::None, Bind::Adapter);
        Self::build(proxy_url, bind, Arc::default())
    }

    fn build(
        proxy_url: Option<&str>,
        bind: Bind,
        jar: Arc<reqwest::cookie::Jar>,
    ) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        // Bot protection (nyaa.si sits behind ddos-guard) refuses bare
        // `*/*` clients: ask for feeds like a browser would.
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static(
                "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.8",
            ),
        );
        let builder = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .default_headers(headers)
            // DDoS-Guard (nyaa.si) sets __ddg* challenge cookies on its 403 and
            // expects them back: keep one jar for the app session.
            .cookie_provider(jar)
            .timeout(std::time::Duration::from_secs(15));
        let builder = route(builder, proxy_url, bind)?;
        let client = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            rt,
            client,
            gate: Arc::new(AtomicBool::new(true)),
        })
    }

    /// Share a gate (`true` = open). While it is closed every fetch fails
    /// with "waiting for VPN" without touching the network.
    pub fn set_network_gate(&mut self, gate: Arc<AtomicBool>) {
        self.gate = gate;
    }

    pub fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        self.fetch_bytes_limit(url, MAX_BODY)
    }

    /// Fetch one .torrent, keeping the HTTP status of a failure.
    pub fn fetch_torrent(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.fetch_with_status(url, MAX_TORRENT)
    }

    /// [`Self::fetch_torrent`] for background loops: `None` when the gate is
    /// closed, which is not a failed attempt.
    pub fn fetch_torrent_unless_gated(&self, url: &str) -> Option<Result<Vec<u8>, FetchError>> {
        match self.fetch_torrent(url) {
            Err(e) if e.message == WAITING_FOR_VPN => None,
            result => Some(result),
        }
    }

    /// Fetch with an explicit body cap (used for blocklists, which are much
    /// larger than RSS feeds).
    pub fn fetch_bytes_limit(&self, url: &str, max: usize) -> Result<Vec<u8>, String> {
        self.fetch_with_status(url, max).map_err(|e| e.message)
    }

    /// [`Self::fetch_bytes_limit`], keeping the HTTP status of a failure.
    pub fn fetch_with_status(&self, url: &str, max: usize) -> Result<Vec<u8>, FetchError> {
        debug_assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "RealHttp::fetch_bytes must not run inside a Tokio runtime"
        );
        self.rt.block_on(self.getter().get(url, max))
    }

    /// Run `fetch` for every address: hosts side by side, the addresses of one
    /// host one after another. `None` where a task died.
    fn per_host<T, F, Fut>(&self, urls: &[&str], fetch: F) -> Vec<Option<T>>
    where
        T: Send + 'static,
        F: Fn(Getter, String) -> Fut + Copy + Send + 'static,
        Fut: std::future::Future<Output = T> + Send,
    {
        let mut hosts: HashMap<String, Vec<(usize, String)>> = HashMap::new();
        for (at, url) in urls.iter().enumerate() {
            let list = hosts.entry(host_of(url)).or_default();
            list.push((at, (*url).to_owned()));
        }
        let mut answers: Vec<Option<T>> = urls.iter().map(|_| None).collect();
        self.rt.block_on(async {
            let slots = Arc::new(tokio::sync::Semaphore::new(FEED_HOSTS_AT_ONCE));
            let mut running = tokio::task::JoinSet::new();
            for list in hosts.into_values() {
                let (getter, slots) = (self.getter(), slots.clone());
                running.spawn(async move {
                    let _slot = slots.acquire_owned().await;
                    let mut fetched = Vec::new();
                    for (at, url) in list {
                        fetched.push((at, fetch(getter.clone(), url).await));
                    }
                    fetched
                });
            }
            while let Some(done) = running.join_next().await {
                for (at, answer) in done.unwrap_or_default() {
                    answers[at] = Some(answer);
                }
            }
        });
        answers
    }

    /// [`Self::fetch_torrent_unless_gated`] for many .torrent files at once.
    /// An address with no entry was not asked.
    pub fn fetch_torrents(&self, urls: &[&str]) -> HashMap<String, Result<Vec<u8>, FetchError>> {
        let answers = self.per_host(urls, |getter, url| async move {
            getter.get(&url, MAX_TORRENT).await
        });
        urls.iter()
            .zip(answers)
            .filter_map(|(url, answer)| Some(((*url).to_owned(), answer?)))
            .collect()
    }

    fn getter(&self) -> Getter {
        Getter {
            client: self.client.clone(),
            gate: self.gate.clone(),
        }
    }
}

/// What one request needs, so that several can run at once.
#[derive(Clone)]
struct Getter {
    client: reqwest::Client,
    gate: Arc<AtomicBool>,
}

impl Getter {
    async fn get(&self, url: &str, max: usize) -> Result<Vec<u8>, FetchError> {
        if !self.gate.load(Ordering::SeqCst) {
            return Err(FetchError::other(WAITING_FOR_VPN));
        }
        // The first response may carry the challenge cookie, so a 403 is
        // retried once with the jar before reporting the refusal.
        let mut first_403 = true;
        loop {
            let mut resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(FetchError::other)?;
            if resp.status().as_u16() == 403 && first_403 {
                first_403 = false;
                continue;
            }
            if let Err(e) = resp.error_for_status_ref() {
                let status = e.status().map(|s| s.as_u16());
                let message = fetch_error_message(url, status, &e.to_string());
                return Err(FetchError { status, message });
            }
            if let Some(len) = resp.content_length() {
                if len > max as u64 {
                    return Err(FetchError::other(format!("download exceeds {max} bytes")));
                }
            }
            let mut out = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(FetchError::other)? {
                if out.len() + chunk.len() > max {
                    return Err(FetchError::other(format!("download exceeds {max} bytes")));
                }
                out.extend_from_slice(&chunk);
            }
            return Ok(out);
        }
    }

    async fn text(&self, url: &str) -> Result<String, String> {
        let bytes = self.get(url, MAX_BODY).await.map_err(|e| e.message)?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }
}

/// The server an address belongs to.
fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

impl Http for RealHttp {
    fn fetch(&self, url: &str) -> Result<String, String> {
        self.rt.block_on(self.getter().text(url))
    }

    /// Different servers are asked at the same time, so a slow one does not hold
    /// up the others. The feeds of one server still go one after another: many
    /// at once would look like an attack to it.
    fn fetch_many(&self, urls: &[&str]) -> Vec<Result<String, String>> {
        self.per_host(urls, |getter, url| async move { getter.text(&url).await })
            .into_iter()
            .map(|answer| answer.unwrap_or_else(|| Err("the feed was not fetched".to_owned())))
            .collect()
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
    if crate::commands::is_magnet_link(link) {
        return true;
    }
    let lower = link.to_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    (link.starts_with("http://") || link.starts_with("https://"))
        && (path.ends_with(".torrent") || path.ends_with("/torrent"))
}

/// The magnet or .torrent address of a feed item. Many feeds link to a web page
/// and carry the torrent as an enclosure.
fn entry_link(entry: &feed_rs::model::Entry) -> Option<String> {
    let is_torrent = |kind: &str| kind.eq_ignore_ascii_case("application/x-bittorrent");
    let web = |url: &str| url.starts_with("http://") || url.starts_with("https://");
    let links = entry.links.iter().find(|link| {
        let typed = link.media_type.as_deref().is_some_and(is_torrent);
        supported_link(&link.href) || (typed && web(&link.href))
    });
    if let Some(link) = links {
        return Some(link.href.clone());
    }
    let mut enclosures = entry.media.iter().flat_map(|media| &media.content);
    enclosures.find_map(|file| {
        let url = file.url.as_ref()?.as_str();
        let typed = file.content_type.as_ref();
        let typed = typed.is_some_and(|kind| is_torrent(&kind.essence().to_string()));
        (supported_link(url) || (typed && web(url))).then(|| url.to_owned())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeSpec {
    Any,
    Single { s: Option<u32>, e: u32 },
    Range { s: Option<u32>, a: u32, b: u32 },
    Season(u32),
}

fn parse_num(part: &str) -> Result<u32, String> {
    part.parse::<u32>()
        .map_err(|_| format!("bad number in episode spec: {part}"))
}

pub fn parse_episode_spec(s: &str) -> Result<EpisodeSpec, String> {
    let t = s.trim().to_uppercase();
    if t.is_empty() {
        return Ok(EpisodeSpec::Any);
    }
    // Season pack: S01.
    if let Some(rest) = t.strip_prefix('S') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(EpisodeSpec::Season(parse_num(rest)?));
        }
    }
    // Bare episode: E02 (any season).
    if let Some(rest) = t.strip_prefix('E') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(EpisodeSpec::Single {
                s: None,
                e: parse_num(rest)?,
            });
        }
    }
    // SnnEnn[-Enn|-nn].
    let Some(after_s) = t.strip_prefix('S') else {
        return Err(format!("bad episode spec: {s}"));
    };
    let Some((season_part, mut rest)) = after_s.split_once('E') else {
        return Err(format!("bad episode spec: {s}"));
    };
    if season_part.is_empty() || !season_part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad episode spec: {s}"));
    }
    let season = parse_num(season_part)?;
    let (start_part, end_part) = match rest.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    if start_part.is_empty() || !start_part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad episode spec: {s}"));
    }
    let a = parse_num(start_part)?;
    let Some(end_part) = end_part else {
        return Ok(EpisodeSpec::Single {
            s: Some(season),
            e: a,
        });
    };
    rest = end_part;
    let end_digits = rest.strip_prefix('E').unwrap_or(rest);
    if end_digits.is_empty() || !end_digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad episode spec: {s}"));
    }
    let b = parse_num(end_digits)?;
    if b < a {
        return Err(format!("bad episode spec range: {s}"));
    }
    Ok(EpisodeSpec::Range {
        s: Some(season),
        a,
        b,
    })
}

/// Episode value marking a season-only token ("S02" with no episode).
pub(crate) const SEASON_ONLY: u32 = u32::MAX;

/// Longest "E01-E04" range expanded; longer ones are almost surely not ranges.
const MAX_RANGE: u32 = 100;

/// Alphanumeric tokens (ASCII-uppercased) paired with the separator text
/// that precedes each one.
fn alnum_tokens(title: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut tok = String::new();
    let mut cur_sep = String::new();
    let mut pending = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            if tok.is_empty() {
                cur_sep = std::mem::take(&mut pending);
            }
            tok.push(c.to_ascii_uppercase());
        } else {
            if !tok.is_empty() {
                out.push((std::mem::take(&mut tok), std::mem::take(&mut cur_sep)));
            }
            pending.push(c);
        }
    }
    if !tok.is_empty() {
        out.push((tok, cur_sep));
    }
    out
}

/// Digits with an optional release-version suffix ("07v2"), at most four
/// long so a CRC like "E1234567" is not an episode.
pub(crate) fn episode_digits(part: &str) -> Option<u32> {
    let digits = match part.rfind(['v', 'V']) {
        Some(pos)
            if pos > 0
                && part.len() > pos + 1
                && part[pos + 1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            &part[..pos]
        }
        _ => part,
    };
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Plausible absolute episode number written after a spaced dash.
fn plausible_dash_episode(digits: &str) -> Option<u32> {
    let n = episode_digits(digits)?;
    let year_like = digits.len() == 4 && (1950..=2100).contains(&n);
    (n > 0 && n <= 1500 && !year_like).then_some(n)
}

/// Episodes closing a range that starts at `from` ("-E04" or "-04" after
/// the previous token), when the next token is such a close.
fn range_end(toks: &[(String, String)], i: usize, from: u32) -> Option<u32> {
    let (next, sep) = toks.get(i + 1)?;
    if sep != "-" {
        return None;
    }
    let digits = next.strip_prefix('E').unwrap_or(next);
    let to = episode_digits(digits)?;
    (to > from && to - from <= MAX_RANGE).then_some(to)
}

/// "E07.5": a half-episode marker, not episode 7.
fn fractional_next(toks: &[(String, String)], i: usize) -> bool {
    toks.get(i + 1)
        .is_some_and(|(t, sep)| sep == "." && t.len() == 1 && t.bytes().all(|b| b.is_ascii_digit()))
}

/// Episode pairs from a release title: (season, episode), season None for
/// bare E-numbers. Scans SnnEnn(..Enn)?, Enn and Snn tokens case-insensitively,
/// expanding "E01-E04" and "E01-04" ranges. A season-only token is
/// `(Some(season), SEASON_ONLY)`, and stays only when no episode number
/// follows it as " - 11" (SubsPlease "S2 - 11"). Date tokens (YYYY-MM-DD)
/// are ignored: in v1 they never satisfy a spec, so dated titles only
/// match an empty spec.
pub(crate) fn extract_episodes(title: &str) -> Vec<(Option<u32>, u32)> {
    let mut out: Vec<(Option<u32>, u32)> = Vec::new();
    let toks = alnum_tokens(title);
    let mut skip = false;
    for (i, (token, _)) in toks.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        let (season, mut eps): (Option<u32>, Vec<u32>) =
            if let Some(after_s) = token.strip_prefix('S') {
                let mut parts = after_s.split('E');
                let season_part = parts.next().unwrap_or("");
                if season_part.is_empty() || !season_part.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(season) = season_part.parse::<u32>() else {
                    continue;
                };
                let eps: Vec<u32> = parts.filter_map(episode_digits).collect();
                if eps.is_empty() {
                    out.push((Some(season), SEASON_ONLY));
                    continue;
                }
                (Some(season), eps)
            } else if let Some(after_e) = token.strip_prefix('E') {
                // Every part must be a number: "ECD14E09" is a CRC, not E09.
                let parsed: Option<Vec<u32>> = after_e.split('E').map(episode_digits).collect();
                let Some(eps) = parsed else { continue };
                (None, eps)
            } else {
                continue;
            };
        if fractional_next(&toks, i) {
            continue;
        }
        let last = eps.last().copied().unwrap_or(0);
        if let Some(to) = range_end(&toks, i, last) {
            eps.extend(last + 1..=to);
            skip = true;
        }
        out.extend(eps.into_iter().map(|e| (season, e)));
    }
    // Absolute numbering: "Show - 01 [1080p]" uses a spaced dash, which the
    // alphanumeric token split above drops. Season-only tokens do not block
    // it: "Show S2 - 11" is season 2, episode 11.
    if out.iter().all(|&(_, e)| e == SEASON_ONLY) {
        let season = out.first().and_then(|&(s, _)| s);
        let parts: Vec<&str> = title.split_whitespace().collect();
        let mut dash: Vec<(Option<u32>, u32)> = Vec::new();
        for pair in parts.windows(2) {
            if pair[0] == "-" {
                let ep = pair[1].trim_matches(|c: char| !c.is_ascii_alphanumeric());
                if let Some(e) = plausible_dash_episode(ep) {
                    dash.push((season, e));
                }
            }
        }
        if !dash.is_empty() {
            out = dash;
        }
    }
    out
}

pub fn spec_matches(spec: &EpisodeSpec, eps: &[(Option<u32>, u32)]) -> bool {
    match spec {
        EpisodeSpec::Any => true,
        EpisodeSpec::Single { s, e } => eps.iter().any(|(ps, pe)| pe == e && s == ps),
        EpisodeSpec::Range { s, a, b } => {
            eps.iter().any(|(ps, pe)| (*a..=*b).contains(pe) && s == ps)
        }
        EpisodeSpec::Season(season) => eps.iter().any(|(ps, _)| ps == &Some(*season)),
    }
}

fn words(list: &str) -> Vec<String> {
    list.split(',')
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn title_matches(feed: &Feed, title: &str) -> bool {
    let lower = title.to_lowercase();
    let smart = crate::release::has_smart_rule(feed);
    let new_fields_empty = feed.episodes.trim().is_empty()
        && feed.must.trim().is_empty()
        && feed.must_not.trim().is_empty()
        && !smart;
    if new_fields_empty {
        // Legacy path: exact substring behavior, byte-for-byte.
        let needle = feed.filter.trim().to_lowercase();
        return needle.is_empty() || lower.contains(&needle);
    }
    let show = feed.filter.trim().to_lowercase();
    if !show.is_empty() && !lower.contains(&show) {
        return false;
    }
    let spec = match parse_episode_spec(&feed.episodes) {
        Ok(spec) => spec,
        Err(_) => return false,
    };
    if !spec_matches(&spec, &extract_episodes(title)) {
        return false;
    }
    if smart && !crate::release::matches_rule(feed, &crate::release::parse(title)) {
        return false;
    }
    for w in words(&feed.must) {
        if !lower.contains(&w) {
            return false;
        }
    }
    for w in words(&feed.must_not) {
        if lower.contains(&w) {
            return false;
        }
    }
    true
}

pub struct NewLink {
    pub feed_id: String,
    pub link: String,
    pub title: String,
    pub key: String,
    pub time: u64,
}

pub struct FetchedFeed {
    pub seen: Option<u64>,
    pub fresh: Vec<NewLink>,
    pub all: Vec<NewLink>,
    pub baselining: bool,
}

fn poll_one<H: Http>(feed: &Feed, http: &H, now: u64) -> Result<FetchedFeed, String> {
    read_feed(feed, &[], &[], http.fetch(&feed.url)?, now)
}

/// Read one fetched feed, rule-aware: when at least one enabled rule applies to
/// the feed, items match against those rules; otherwise the feed's own
/// fields decide (legacy path, so rule-less feeds keep working).
fn read_feed(
    feed: &Feed,
    rules: &[crate::rules::DownloadRule],
    series: &[crate::series::Series],
    xml: String,
    now: u64,
) -> Result<FetchedFeed, String> {
    let parsed = feed_rs::parser::parse(xml.as_bytes()).map_err(|e| format!("parse: {e}"))?;
    // Invalid episode spec fails closed AND surfaces via the feed error
    // channel, so a typo never silently matches nothing forever.
    if !feed.episodes.trim().is_empty() {
        if let Err(e) = parse_episode_spec(&feed.episodes) {
            return Err(format!("feed {}: bad episode spec: {e}", feed.id));
        }
    }
    let needle = feed.filter.trim().to_lowercase();
    let baselining = feed.last_seen.is_none() && feed.seen.is_empty();
    let known: HashSet<&str> = feed.seen.iter().map(String::as_str).collect();
    let mut seen = feed.last_seen;
    let mut fresh = Vec::new();
    let mut all = Vec::new();
    let use_rules = rules.iter().any(|r| r.enabled && r.applies_to(&feed.id));
    // A feed with no filter of its own downloads nothing by itself, but every
    // item is still listed so shows can be picked out of it.
    let has_own_filter = !needle.is_empty()
        || !feed.episodes.trim().is_empty()
        || !feed.must.trim().is_empty()
        || !feed.must_not.trim().is_empty()
        || crate::release::has_smart_rule(feed);
    for entry in &parsed.entries {
        let title = entry.title.clone().map(|t| t.content).unwrap_or_default();
        let Some(link) = entry_link(entry) else {
            continue;
        };
        let key = if entry.id.is_empty() {
            link.clone()
        } else {
            entry.id.clone()
        };
        let time = entry_time(entry).map(|t| t.min(now)).unwrap_or(now);
        all.push(NewLink {
            feed_id: feed.id.clone(),
            link: link.clone(),
            title: title.clone(),
            key: key.clone(),
            time,
        });
        // Applicable rules exist, so the legacy fallback never fires.
        let filtered = if use_rules {
            crate::rules::any_rule_matches_due(rules, &feed.id, &title, now, || false)
        } else {
            has_own_filter && title_matches(feed, &title)
        };
        if !filtered && crate::series_poll::owning_series(series, Some(&feed.url), &title).is_none()
        {
            continue;
        }
        if known.contains(key.as_str()) {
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
            time,
        });
    }
    // The first successful poll ends the baseline even when nothing matched,
    // or a show followed later would never download.
    if baselining && seen.is_none() {
        seen = Some(now);
    }
    Ok(FetchedFeed {
        seen,
        fresh,
        all,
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
    stage(&mut current, seen, keys, &HashSet::new());
    store.add_feed(&current)?;
    Ok(true)
}

/// Seen keys kept per feed.
const MAX_SEEN: usize = 500;

/// Note what a poll saw in a feed. `listed` holds the keys the feed still
/// serves: those are never forgotten, or their releases would count as new
/// again. So a feed with more than [`MAX_SEEN`] items keeps them all.
fn stage(current: &mut Feed, seen: Option<u64>, keys: &[String], listed: &HashSet<&str>) {
    current.last_seen = seen;
    let mut known: HashSet<&str> = current.seen.iter().map(String::as_str).collect();
    let added: Vec<String> = keys
        .iter()
        .filter(|key| known.insert(key.as_str()))
        .cloned()
        .collect();
    current.seen.extend(added);
    let mut excess = current.seen.len().saturating_sub(MAX_SEEN);
    current.seen.retain(|key| {
        let forget = excess > 0 && !listed.contains(key.as_str());
        excess -= usize::from(forget);
        !forget
    });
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

/// Network phase of a poll: fetch and filter every feed. `feeds` is the
/// caller's snapshot, so this can run with no store lock held.
pub fn fetch_all<H: Http>(http: &H, feeds: &[Feed], now: u64) -> Vec<Result<FetchedFeed, String>> {
    fetch_all_with_rules(http, feeds, &[], now)
}

/// Rule-aware network phase: items match against enabled rules applying to
/// their feed, falling back to each feed's own fields when no rule applies.
pub fn fetch_all_with_rules<H: Http>(
    http: &H,
    feeds: &[Feed],
    rules: &[crate::rules::DownloadRule],
    now: u64,
) -> Vec<Result<FetchedFeed, String>> {
    fetch_all_following(http, feeds, rules, &[], now)
}

/// Like [`fetch_all_with_rules`], also staging items owned by followed shows.
pub fn fetch_all_following<H: Http>(
    http: &H,
    feeds: &[Feed],
    rules: &[crate::rules::DownloadRule],
    series: &[crate::series::Series],
    now: u64,
) -> Vec<Result<FetchedFeed, String>> {
    let urls: Vec<&str> = feeds.iter().map(|feed| feed.url.as_str()).collect();
    let fetched = feeds.iter().zip(http.fetch_many(&urls));
    fetched
        .map(|(feed, xml)| read_feed(feed, rules, series, xml?, now))
        .collect()
}

/// Save what was seen in each of `polled`. Feeds removed during the poll are
/// taken out of the list.
fn commit_polled(store: &Store, polled: &mut Vec<(String, FetchedFeed)>) -> Result<(), StoreError> {
    if polled.is_empty() {
        return Ok(());
    }
    let mut feeds = store.load_feeds()?;
    polled.retain(|(id, fetched)| {
        let Some(current) = feeds.iter_mut().find(|f| &f.id == id) else {
            return false;
        };
        let keys: Vec<String> = fetched.fresh.iter().map(|item| item.key.clone()).collect();
        let listed: HashSet<&str> = fetched.all.iter().map(|item| item.key.as_str()).collect();
        stage(current, fetched.seen, &keys, &listed);
        true
    });
    store.save_feeds(&feeds)
}

fn cached(item: &NewLink) -> crate::store::CachedEntry {
    crate::store::CachedEntry {
        title: item.title.clone(),
        link: item.link.clone(),
        time: item.time,
        key: item.key.clone(),
    }
}

/// Store phase of a poll: commit seen keys and the search cache for the
/// results of `fetch_all`, and return fresh non-baseline links plus per-feed
/// errors. Re-reads nothing from the network.
pub fn commit_results(
    store: &Store,
    feeds: &[Feed],
    results: Vec<Result<FetchedFeed, String>>,
    now: u64,
) -> CandidateSet {
    let mut links = Vec::new();
    let mut errors = Vec::new();
    let mut polled = Vec::new();
    let known: HashMap<String, Vec<crate::store::CachedEntry>> = store
        .load_all_entry_caches()
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut health = store.load_feed_health().unwrap_or_default();
    health.retain(|id, _| feeds.iter().any(|f| &f.id == id));
    for (feed, result) in feeds.iter().zip(results) {
        match &result {
            Ok(fetched) => {
                let old: HashSet<&str> = known
                    .get(&feed.id)
                    .map(|list| list.iter().map(|e| e.key.as_str()).collect())
                    .unwrap_or_default();
                let new: HashSet<&str> = fetched
                    .all
                    .iter()
                    .map(|item| item.key.as_str())
                    .filter(|key| !old.contains(key))
                    .collect();
                health
                    .entry(feed.id.clone())
                    .or_default()
                    .refreshed(now, new.len());
            }
            // The VPN is away: the feed was not asked.
            Err(e) if e == WAITING_FOR_VPN => {}
            Err(e) => health
                .entry(feed.id.clone())
                .or_default()
                .failed(now, &feed.url, e),
        }
        match result {
            Ok(fetched) => polled.push((feed.id.clone(), fetched)),
            Err(e) => errors.push((feed.id.clone(), e)),
        }
    }
    // One write for all feeds. Nothing is offered unless it is saved as seen,
    // or it would come again with every poll.
    match commit_polled(store, &mut polled) {
        Ok(()) => {
            let caches: Vec<(String, Vec<crate::store::CachedEntry>)> = polled
                .iter()
                .map(|(id, fetched)| (id.clone(), fetched.all.iter().map(cached).collect()))
                .collect();
            if let Err(e) = store.save_entry_caches(&caches) {
                // Cache never fails a poll: record it, items still process.
                let failed = polled.iter().map(|(id, _)| id.clone());
                errors.extend(failed.map(|id| (id, format!("cache: {e}"))));
            }
            for (_, fetched) in polled.into_iter().filter(|(_, f)| !f.baselining) {
                links.extend(fetched.fresh);
            }
        }
        Err(e) => errors.extend(polled.into_iter().map(|(id, _)| (id, format!("save: {e}")))),
    }
    // Only shown to the user, so a failure to save it does not fail the poll.
    if let Err(e) = store.save_feed_health(&health) {
        log::warn!("rss: cannot save the feed health: {e}");
    }
    (links, errors)
}

pub fn fetch_candidates<H: Http>(
    store: &Store,
    http: &H,
    now: u64,
) -> Result<CandidateSet, StoreError> {
    let feeds = store.load_feeds()?;
    // A corrupt rules file never fails a poll: matching falls back to each
    // feed's own fields until rules load again.
    let rules = match store.load_rules() {
        Ok(rules) => rules,
        Err(e) => {
            log::warn!("rss: rules unavailable, matching without them: {e}");
            Vec::new()
        }
    };
    let series = match store.load_series() {
        Ok(series) => series,
        Err(e) => {
            log::warn!("rss: series unavailable, matching without them: {e}");
            Vec::new()
        }
    };
    let results = fetch_all_following(http, &feeds, &rules, &series, now);
    Ok(commit_results(store, &feeds, results, now))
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
