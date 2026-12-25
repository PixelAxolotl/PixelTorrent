//! AniList schedule source for the airing calendar.
//!
//! `ScheduleSource` is the seam the UI and tests use; `AnilistClient` is the
//! real implementation over AniList's public GraphQL API (no key). The parse
//! functions are pure (JSON text in, model types out) so they are tested
//! against saved responses. Requests honor the app's HTTP proxy plan the way
//! feed fetches do, and a strict (route-all) proxy fails closed.

use crate::calendar_model::{AiringEpisode, AnilistShow};
use crate::net::ProxyPlan;
use crate::rss::HttpBinding;
use serde_json::{json, Value};

pub const ENDPOINT: &str = "https://graphql.anilist.co";
/// AniList accepts up to 50 items per page; ids are sent in batches this size.
pub const MAX_IDS_PER_REQUEST: usize = 50;
/// Never refresh the cache more often than this.
pub const REFRESH_INTERVAL_SECS: u64 = 30 * 60;
const SEASONAL_COUNT: u32 = 50;
/// Upper bound on result pages for one id batch (one page is 50 episodes).
const MAX_AIRING_PAGES: u32 = 4;
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_IMAGE: usize = 2 * 1024 * 1024;

/// `https` on `anilist.co` or one of its subdomains, nothing else.
pub fn is_anilist_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.host_str()
                .is_some_and(|h| h == "anilist.co" || h.ends_with(".anilist.co"))
    })
}

pub trait ScheduleSource {
    fn search_shows(&self, query: &str) -> Result<Vec<AnilistShow>, String>;
    /// Currently airing anime, most popular first (about 50).
    fn seasonal_shows(&self) -> Result<Vec<AnilistShow>, String>;
    /// Episodes of `ids` airing in `[from_unix, to_unix]`, sorted by time.
    fn airing_in_range(
        &self,
        ids: &[u64],
        from_unix: u64,
        to_unix: u64,
    ) -> Result<Vec<AiringEpisode>, String>;

    /// Every anime airing in `[from_unix, to_unix]`, for the calendar's
    /// "All" view: the shows (adult ones left out) and their episodes.
    fn airing_all(
        &self,
        _from_unix: u64,
        _to_unix: u64,
    ) -> Result<(Vec<AnilistShow>, Vec<AiringEpisode>), String> {
        Ok((Vec::new(), Vec::new()))
    }
}

/// True when the cache is old enough to refresh. Never when AniList is off;
/// a cache stamped in the future (clock change) counts as stale.
pub fn needs_refresh(cache_fetched_at: u64, now: u64, anilist_enabled: bool) -> bool {
    if !anilist_enabled {
        return false;
    }
    if cache_fetched_at == 0 || cache_fetched_at > now {
        return true;
    }
    now - cache_fetched_at >= REFRESH_INTERVAL_SECS
}

// ---------------------------------------------------------------------------
// Pure parsing
// ---------------------------------------------------------------------------

fn parse_root(json: &str) -> Result<Value, String> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| format!("AniList reply is not JSON: {e}"))?;
    if let Some(errors) = root.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!(
                "AniList error: {}",
                if msg.is_empty() { "unknown" } else { &msg }
            ));
        }
    }
    Ok(root)
}

fn page_of(root: &Value) -> Result<&Value, String> {
    root.pointer("/data/Page")
        .filter(|p| p.is_object())
        .ok_or_else(|| "AniList reply has no data".to_owned())
}

fn has_next(page: &Value) -> bool {
    page.pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn non_empty(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_media(m: &Value) -> Option<AnilistShow> {
    let anilist_id = m.get("id")?.as_u64()?;
    let t = m.get("title");
    let romaji = non_empty(t.and_then(|t| t.get("romaji")));
    let english = non_empty(t.and_then(|t| t.get("english")));
    let native = non_empty(t.and_then(|t| t.get("native")));
    let title = romaji
        .clone()
        .or_else(|| english.clone())
        .or_else(|| native.clone())?;
    let mut aliases: Vec<String> = Vec::new();
    let candidates = english.into_iter().chain(native).chain(
        m.get("synonyms")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| non_empty(Some(s))),
    );
    for c in candidates {
        let dup =
            c.eq_ignore_ascii_case(&title) || aliases.iter().any(|a| a.eq_ignore_ascii_case(&c));
        if !dup {
            aliases.push(c);
        }
    }
    let mut services: Vec<String> = Vec::new();
    for link in m
        .get("externalLinks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if link.get("type").and_then(Value::as_str) != Some("STREAMING") {
            continue;
        }
        if let Some(site) = non_empty(link.get("site")) {
            if !services.contains(&site) {
                services.push(site);
            }
        }
    }
    Some(AnilistShow {
        anilist_id,
        title,
        aliases,
        episodes_total: m
            .get("episodes")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0),
        services,
        poster_url: non_empty(m.pointer("/coverImage/large")),
    })
}

/// Parse a `Page { media }` response (search or seasonal). Returns the shows
/// and whether AniList has more pages.
pub fn parse_shows_page(json: &str) -> Result<(Vec<AnilistShow>, bool), String> {
    let root = parse_root(json)?;
    let page = page_of(&root)?;
    let shows = page
        .get("media")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(parse_media).collect())
        .unwrap_or_default();
    Ok((shows, has_next(page)))
}

pub fn parse_shows(json: &str) -> Result<Vec<AnilistShow>, String> {
    parse_shows_page(json).map(|(s, _)| s)
}

/// Parse a `Page { airingSchedules }` response, sorted by air time.
pub fn parse_airing_page(json: &str) -> Result<(Vec<AiringEpisode>, bool), String> {
    let root = parse_root(json)?;
    let page = page_of(&root)?;
    let mut eps: Vec<AiringEpisode> = page
        .get("airingSchedules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some(AiringEpisode {
                anilist_id: s.get("mediaId")?.as_u64()?,
                episode: u32::try_from(s.get("episode")?.as_u64()?).ok()?,
                air_unix: s.get("airingAt")?.as_u64()?,
            })
        })
        .collect();
    eps.sort_by_key(|e| (e.air_unix, e.anilist_id, e.episode));
    Ok((eps, has_next(page)))
}

/// Shows named by a `Page { airingSchedules { media } }` response.
pub fn parse_airing_media(json: &str) -> Result<Vec<AnilistShow>, String> {
    let root = parse_root(json)?;
    Ok(page_of(&root)?
        .get("airingSchedules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("media"))
        .filter(|m| m.get("isAdult").and_then(Value::as_bool) != Some(true))
        .filter_map(parse_media)
        .collect())
}

pub fn parse_airing(json: &str) -> Result<Vec<AiringEpisode>, String> {
    parse_airing_page(json).map(|(e, _)| e)
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

const MEDIA_FIELDS: &str = "id title { romaji english native } synonyms episodes coverImage { large } externalLinks { site type }";

fn search_query() -> String {
    format!(
        "query($search: String, $perPage: Int) {{ Page(page: 1, perPage: $perPage) {{ pageInfo {{ hasNextPage }} media(search: $search, type: ANIME, sort: SEARCH_MATCH) {{ {MEDIA_FIELDS} }} }} }}"
    )
}

fn seasonal_query() -> String {
    format!(
        "query($perPage: Int) {{ Page(page: 1, perPage: $perPage) {{ pageInfo {{ hasNextPage }} media(type: ANIME, status: RELEASING, sort: POPULARITY_DESC) {{ {MEDIA_FIELDS} }} }} }}"
    )
}

const AIRING_QUERY: &str = "query($ids: [Int], $from: Int, $to: Int, $page: Int) { Page(page: $page, perPage: 50) { pageInfo { hasNextPage } airingSchedules(mediaId_in: $ids, airingAt_greater: $from, airingAt_lesser: $to, sort: TIME) { mediaId episode airingAt } } }";

fn all_airing_query() -> String {
    format!(
        "query($from: Int, $to: Int, $page: Int) {{ Page(page: $page, perPage: 50) {{ pageInfo {{ hasNextPage }} airingSchedules(airingAt_greater: $from, airingAt_lesser: $to, sort: TIME) {{ mediaId episode airingAt media {{ isAdult {MEDIA_FIELDS} }} }} }} }}"
    )
}

/// A week holds a few hundred episodes at 50 a page.
const MAX_ALL_PAGES: u32 = 10;

// ---------------------------------------------------------------------------
// HTTP client
// ---------------------------------------------------------------------------

pub struct AnilistClient {
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
    endpoint: String,
    gate: Option<Box<dyn Fn() -> bool>>,
}

/// Message for HTTP 429: say when to try again.
pub fn rate_limit_message(retry_after: Option<&str>) -> String {
    match retry_after.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(s) => format!("AniList rate limit reached; try again in {s} seconds"),
        None => "AniList rate limit reached; try again in a minute".to_owned(),
    }
}

fn remote_dns(proxy_url: &str) -> String {
    let url = proxy_url.trim();
    match url.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("socks5") => {
            format!("socks5h://{rest}")
        }
        _ => url.to_owned(),
    }
}

impl AnilistClient {
    /// Build from the app's proxy plan, like feed fetches. A strict plan
    /// without a usable HTTP proxy URL is an error (no direct connection).
    pub fn from_plan(plan: &ProxyPlan) -> Result<Self, String> {
        Self::from_plan_bound(plan, None)
    }

    /// [`Self::from_plan`], with connections held to the VPN adapter the way
    /// feed fetches are.
    pub fn from_plan_bound(plan: &ProxyPlan, to: Option<&HttpBinding>) -> Result<Self, String> {
        if plan.strict && plan.http_proxy_url().is_none() {
            return Err("AniList disabled: strict proxy is set but has no HTTP route".to_owned());
        }
        // With `socks5` the name is looked up on this computer, outside the
        // proxy; `socks5h` leaves that to the proxy.
        match plan.http_proxy_url() {
            Some(url) if plan.strict => Self::build(ENDPOINT, Some(&remote_dns(url)), to),
            url => Self::build(ENDPOINT, url, to),
        }
    }

    /// Ask `allowed` before every single request, result pages included.
    pub fn with_gate(mut self, allowed: impl Fn() -> bool + 'static) -> Self {
        self.gate = Some(Box::new(allowed));
        self
    }

    fn check_gate(&self) -> Result<(), String> {
        match &self.gate {
            Some(allowed) if !allowed() => Err("AniList is off".to_owned()),
            _ => Ok(()),
        }
    }

    pub fn with_proxy(proxy_url: Option<&str>) -> Result<Self, String> {
        Self::build(ENDPOINT, proxy_url, None)
    }

    fn build(
        endpoint: &str,
        proxy_url: Option<&str>,
        binding: Option<&HttpBinding>,
    ) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("PixelTorrent/", env!("CARGO_PKG_VERSION")))
            // Never follow a redirect away from AniList.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() < 5 && is_anilist_url(attempt.url().as_str()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .timeout(std::time::Duration::from_secs(15));
        if let Some(url) = proxy_url.map(str::trim).filter(|u| !u.is_empty()) {
            let proxy = reqwest::Proxy::all(url).map_err(|e| format!("invalid proxy URL: {e}"))?;
            builder = builder.proxy(proxy);
        }
        if let Some(to) = binding {
            // A proxy from the environment or the OS settings could take the
            // traffic around the adapter.
            if proxy_url.is_none_or(|u| u.trim().is_empty()) {
                builder = builder.no_proxy();
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                builder = builder.interface(&to.interface);
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                builder = builder.local_address(to.addr);
            }
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            rt,
            client,
            endpoint: endpoint.to_owned(),
            gate: None,
        })
    }

    /// A cover image from an AniList host, at most `MAX_IMAGE` bytes.
    pub fn get_image(&self, url: &str) -> Result<Vec<u8>, String> {
        if !is_anilist_url(url) {
            return Err("not an AniList image address".to_owned());
        }
        self.check_gate()?;
        self.rt.block_on(async {
            let mut resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| format!("poster request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("poster returned HTTP {}", resp.status().as_u16()));
            }
            let mut out: Vec<u8> = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("poster request failed: {e}"))?
            {
                if out.len() + chunk.len() > MAX_IMAGE {
                    return Err("poster is too large".to_owned());
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        })
    }

    /// One POST, no retry. Returns the body text.
    fn post(&self, query: &str, variables: Value) -> Result<String, String> {
        debug_assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "AnilistClient must not run inside a Tokio runtime"
        );
        self.check_gate()?;
        let body = json!({ "query": query, "variables": variables }).to_string();
        self.rt.block_on(async {
            let mut resp = self
                .client
                .post(&self.endpoint)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| format!("AniList request failed: {e}"))?;
            let status = resp.status();
            if status.as_u16() == 429 {
                let ra = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok());
                return Err(rate_limit_message(ra));
            }
            let mut out: Vec<u8> = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("AniList request failed: {e}"))?
            {
                if out.len() + chunk.len() > MAX_BODY {
                    return Err("AniList reply is too large".to_owned());
                }
                out.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&out).into_owned();
            if !status.is_success() {
                // AniList puts the reason in a JSON `errors` body.
                return Err(match parse_root(&text) {
                    Err(msg) if msg.starts_with("AniList error") => msg,
                    _ => format!("AniList returned HTTP {}", status.as_u16()),
                });
            }
            Ok(text)
        })
    }
}

impl ScheduleSource for AnilistClient {
    fn search_shows(&self, query: &str) -> Result<Vec<AnilistShow>, String> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let text = self.post(&search_query(), json!({ "search": q, "perPage": 20 }))?;
        parse_shows(&text)
    }

    fn seasonal_shows(&self) -> Result<Vec<AnilistShow>, String> {
        let text = self.post(&seasonal_query(), json!({ "perPage": SEASONAL_COUNT }))?;
        parse_shows(&text)
    }

    fn airing_in_range(
        &self,
        ids: &[u64],
        from_unix: u64,
        to_unix: u64,
    ) -> Result<Vec<AiringEpisode>, String> {
        let mut all: Vec<AiringEpisode> = Vec::new();
        // AniList's greater/lesser filters are exclusive: widen by a second.
        let from = from_unix.saturating_sub(1);
        let to = to_unix.saturating_add(1);
        for batch in ids.chunks(MAX_IDS_PER_REQUEST) {
            for page in 1..=MAX_AIRING_PAGES {
                let text = self.post(
                    AIRING_QUERY,
                    json!({ "ids": batch, "from": from, "to": to, "page": page }),
                )?;
                let (eps, more) = parse_airing_page(&text)?;
                all.extend(eps);
                if !more {
                    break;
                }
            }
        }
        all.sort_by_key(|e| (e.air_unix, e.anilist_id, e.episode));
        all.dedup();
        Ok(all)
    }

    fn airing_all(
        &self,
        from_unix: u64,
        to_unix: u64,
    ) -> Result<(Vec<AnilistShow>, Vec<AiringEpisode>), String> {
        let from = from_unix.saturating_sub(1);
        let to = to_unix.saturating_add(1);
        let (mut shows, mut episodes) = (Vec::<AnilistShow>::new(), Vec::new());
        let query = all_airing_query();
        for page in 1..=MAX_ALL_PAGES {
            let text = self.post(&query, json!({ "from": from, "to": to, "page": page }))?;
            let (eps, more) = parse_airing_page(&text)?;
            for show in parse_airing_media(&text)? {
                if !shows.iter().any(|s| s.anilist_id == show.anilist_id) {
                    shows.push(show);
                }
            }
            episodes.extend(eps);
            if !more {
                break;
            }
        }
        episodes.retain(|e| shows.iter().any(|s| s.anilist_id == e.anilist_id));
        Ok((shows, episodes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = include_str!("../tests/fixtures/anilist_search.json");
    const SEASONAL: &str = include_str!("../tests/fixtures/anilist_seasonal.json");
    const AIRING: &str = include_str!("../tests/fixtures/anilist_airing.json");
    const ERROR: &str = include_str!("../tests/fixtures/anilist_error.json");
    const EMPTY: &str = include_str!("../tests/fixtures/anilist_empty.json");

    #[test]
    fn search_maps_titles_services_poster() {
        let shows = parse_shows(SEARCH).unwrap();
        assert_eq!(shows.len(), 2);
        let f = &shows[0];
        assert_eq!(f.anilist_id, 154587);
        assert_eq!(f.title, "Sousou no Frieren");
        assert_eq!(
            f.aliases,
            vec![
                "Frieren: Beyond Journey's End",
                "葬送のフリーレン",
                "Frieren at the Funeral"
            ]
        );
        assert_eq!(f.episodes_total, Some(28));
        assert_eq!(f.services, vec!["Crunchyroll", "Netflix"]);
        assert!(f.poster_url.as_deref().unwrap().ends_with("bx154587.jpg"));
    }

    #[test]
    fn search_handles_nulls() {
        let shows = parse_shows(SEARCH).unwrap();
        let s = &shows[1];
        assert_eq!(s.title, "Only Romaji");
        assert!(s.aliases.is_empty());
        assert_eq!(s.episodes_total, None);
        assert!(s.services.is_empty());
        assert_eq!(s.poster_url, None);
    }

    #[test]
    fn seasonal_parses_and_reports_more_pages() {
        let (shows, more) = parse_shows_page(SEASONAL).unwrap();
        assert!(more);
        assert_eq!(shows.len(), 2);
        assert_eq!(shows[0].title, "Dandadan");
        assert_eq!(shows[1].poster_url, None);
        assert_eq!(shows[1].episodes_total, None);
    }

    #[test]
    fn airing_sorted_by_time() {
        let eps = parse_airing(AIRING).unwrap();
        assert_eq!(eps.len(), 3);
        assert_eq!(
            eps[0],
            AiringEpisode {
                anilist_id: 154587,
                episode: 3,
                air_unix: 1759900000
            }
        );
        assert!(eps.windows(2).all(|w| w[0].air_unix <= w[1].air_unix));
    }

    #[test]
    fn graphql_errors_and_bad_json_are_errors() {
        let e = parse_shows(ERROR).unwrap_err();
        assert!(e.contains("Validation error"), "{e}");
        assert!(parse_airing("not json").is_err());
        assert!(parse_airing("{}").is_err());
    }

    #[test]
    fn empty_pages_parse_to_nothing() {
        assert!(parse_shows(EMPTY).unwrap().is_empty());
        assert!(parse_airing(EMPTY).unwrap().is_empty());
    }

    #[test]
    fn refresh_rules() {
        let t = 1_000_000;
        assert!(!needs_refresh(0, t, false));
        assert!(!needs_refresh(t - 10_000, t, false));
        assert!(needs_refresh(0, t, true));
        assert!(!needs_refresh(t - 1799, t, true));
        assert!(needs_refresh(t - 1800, t, true));
        assert!(needs_refresh(t + 5, t, true));
    }

    #[test]
    fn rate_limit_message_uses_retry_after() {
        assert!(rate_limit_message(Some("42")).contains("42 seconds"));
        assert!(rate_limit_message(Some("soon")).contains("a minute"));
        assert!(rate_limit_message(None).contains("rate limit"));
    }

    #[test]
    fn strict_plan_without_http_route_fails_closed() {
        let plan = ProxyPlan {
            url: None,
            peers: false,
            http: false,
            strict: true,
        };
        assert!(AnilistClient::from_plan(&plan).is_err());
        assert!(AnilistClient::from_plan(&ProxyPlan::default()).is_ok());
    }

    #[test]
    fn unreachable_strict_proxy_errors_without_direct_fallback() {
        // Port 1 on localhost refuses connections; the call must fail, not
        // go direct.
        let plan = crate::net::proxy_plan("socks5://127.0.0.1:1", true).unwrap();
        let c = AnilistClient::from_plan(&plan).unwrap();
        assert!(c.search_shows("x").is_err());
    }

    #[test]
    fn strict_proxy_never_resolves_names_here() {
        assert_eq!(remote_dns("socks5://h:1"), "socks5h://h:1");
        assert_eq!(remote_dns(" SOCKS5://u:p@h:1 "), "socks5h://u:p@h:1");
        assert_eq!(remote_dns("socks5h://h:1"), "socks5h://h:1");
        // What the proxy is asked for: a name (type 3), not an address.
        use std::io::{Read, Write};
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("socks5://{}", proxy.local_addr().unwrap());
        let seen = std::thread::spawn(move || {
            let (mut s, _) = proxy.accept().unwrap();
            let mut head = [0u8; 2];
            s.read_exact(&mut head).unwrap();
            s.read_exact(&mut vec![0u8; head[1] as usize]).unwrap();
            s.write_all(&[5, 0]).unwrap();
            let mut request = [0u8; 4];
            s.read_exact(&mut request).unwrap();
            request[3]
        });
        let plan = crate::net::proxy_plan(&url, true).unwrap();
        let client = AnilistClient::from_plan(&plan).unwrap();
        assert!(client.search_shows("x").is_err());
        assert_eq!(seen.join().unwrap(), 3);
    }

    #[test]
    fn turning_off_stops_the_next_result_page() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let mut s = stream.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                let _ = s.read(&mut [0u8; 8192]);
                let body =
                    r#"{"data":{"Page":{"pageInfo":{"hasNextPage":true},"airingSchedules":[]}}}"#;
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let asked = AtomicUsize::new(0);
        let client = AnilistClient::build(&endpoint, None, None)
            .unwrap()
            .with_gate(move || asked.fetch_add(1, Ordering::SeqCst) == 0);
        assert!(client.airing_in_range(&[1], 0, 10).is_err());
        assert!(client.get_image("https://s4.anilist.co/a.jpg").is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn empty_inputs_make_no_request() {
        let c = AnilistClient::build("http://127.0.0.1:1", None, None).unwrap();
        assert!(c.search_shows("  ").unwrap().is_empty());
        assert!(c.airing_in_range(&[], 0, 10).unwrap().is_empty());
    }

    #[test]
    fn a_client_held_to_an_adapter_that_is_gone_sends_nothing_around_it() {
        let gone = HttpBinding {
            interface: "pt-no-such-if".to_owned(),
            addr: "192.0.2.77".parse().unwrap(),
        };
        let client = AnilistClient::build("http://127.0.0.1:1/", None, Some(&gone)).unwrap();
        assert!(client.seasonal_shows().is_err());
    }
}
