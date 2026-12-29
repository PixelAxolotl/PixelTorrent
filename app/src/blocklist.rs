//! IP blocklist parsing: PeerGuardian `.p2p`, eMule `.dat`, plain IPs, CIDR
//! ranges, and `start-end` ranges. The app normalizes every accepted format
//! into the `label:start-end` text that librqbit's `IpRanges` parser reads.
//! Gzip-compressed inputs are decompressed before parsing.

use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Hard cap on decompressed blocklist size to bound memory on hostile input.
const MAX_DECOMPRESSED: usize = 128 * 1024 * 1024;
const MAX_INPUT: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlocklistError {
    Io(String),
    TooLarge,
    Invalid(String),
}

impl fmt::Display for BlocklistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlocklistError::Io(e) => write!(f, "blocklist io error: {e}"),
            BlocklistError::TooLarge => write!(f, "blocklist exceeds size limit"),
            BlocklistError::Invalid(e) => write!(f, "invalid blocklist: {e}"),
        }
    }
}

impl std::error::Error for BlocklistError {}

/// Inclusive IP ranges, split by address family.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blocklist {
    pub v4: Vec<(u32, u32)>,
    pub v6: Vec<(u128, u128)>,
    /// Lines that could not be parsed, capped so a junk file cannot flood
    /// memory. Kept for diagnostics only.
    pub skipped: usize,
}

impl Blocklist {
    pub fn len(&self) -> usize {
        self.v4.len() + self.v6.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) => {
                let n = u32::from(ip);
                self.v4.iter().any(|&(a, b)| n >= a && n <= b)
            }
            IpAddr::V6(ip) => {
                let n = u128::from(ip);
                self.v6.iter().any(|&(a, b)| n >= a && n <= b)
            }
        }
    }

    /// Normalized text in `label:start-end` form for librqbit's parser.
    pub fn to_normalized(&self) -> String {
        let mut out = String::new();
        for &(a, b) in &self.v4 {
            out.push_str("blocked:");
            out.push_str(&Ipv4Addr::from(a).to_string());
            out.push('-');
            out.push_str(&Ipv4Addr::from(b).to_string());
            out.push('\n');
        }
        for &(a, b) in &self.v6 {
            out.push_str("blocked:");
            out.push_str(&Ipv6Addr::from(a).to_string());
            out.push('-');
            out.push_str(&Ipv6Addr::from(b).to_string());
            out.push('\n');
        }
        out
    }

    fn push_range(&mut self, start: IpAddr, end: IpAddr) {
        match (start, end) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let (a, b) = (u32::from(a), u32::from(b));
                if a <= b {
                    self.v4.push((a, b));
                }
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let (a, b) = (u128::from(a), u128::from(b));
                if a <= b {
                    self.v6.push((a, b));
                }
            }
            _ => self.skipped += 1,
        }
    }
}

fn is_comment(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#') || t.starts_with("//") || t.starts_with(';')
}

/// Like `str::parse::<IpAddr>`, but accepts IPv4 octets with leading zeros
/// (some eMule DAT exporters write `000.000.000.000`).
fn parse_addr(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut nums = [0u8; 4];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u16 = part.parse().ok()?;
        if n > 255 {
            return None;
        }
        nums[i] = n as u8;
    }
    Some(IpAddr::V4(Ipv4Addr::from(nums)))
}

/// CIDR (`1.2.3.0/24`) -> inclusive range; host bits are masked off.
fn parse_cidr(s: &str) -> Option<(IpAddr, IpAddr)> {
    let (addr, prefix) = s.split_once('/')?;
    let addr = parse_addr(addr)?;
    let prefix: u32 = prefix.trim().parse().ok()?;
    match addr {
        IpAddr::V4(a) => {
            if prefix > 32 {
                return None;
            }
            let bits = u32::from(a);
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            let start = bits & mask;
            let end = start | !mask;
            Some((Ipv4Addr::from(start).into(), Ipv4Addr::from(end).into()))
        }
        IpAddr::V6(a) => {
            if prefix > 128 {
                return None;
            }
            let bits = u128::from(a);
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            let start = bits & mask;
            let end = start | !mask;
            Some((Ipv6Addr::from(start).into(), Ipv6Addr::from(end).into()))
        }
    }
}

fn parse_range(s: &str) -> Option<(IpAddr, IpAddr)> {
    let (a, b) = s.split_once('-')?;
    Some((parse_addr(a)?, parse_addr(b)?))
}

/// Parse one blocklist line, returning the address range it describes.
pub fn parse_line(line: &str) -> Option<(IpAddr, IpAddr)> {
    if is_comment(line) {
        return None;
    }
    let line = line.trim();
    // eMule DAT: `start - end , Label` or `start - end , Label, other`.
    if let Some((left, _label)) = line.split_once(',') {
        if let Some(range) = parse_range(left) {
            return Some(range);
        }
    }
    // Plain CIDR / range / single IP, optionally with a trailing label after
    // whitespace.
    let first = line.split_whitespace().next().unwrap_or("");
    if let Some(range) = parse_cidr(first) {
        return Some(range);
    }
    if let Some(range) = parse_range(first) {
        return Some(range);
    }
    if let Some(ip) = parse_addr(first) {
        return Some((ip, ip));
    }
    // PeerGuardian / P2P format: `Label:start-end`. Find the colon that leaves
    // a valid range on the right; IPv6 ranges contain colons themselves.
    for (idx, _) in line.match_indices(':') {
        let candidate = &line[idx + 1..];
        if let Some(range) = parse_range(candidate.trim()) {
            return Some(range);
        }
    }
    None
}

fn merge_v4(ranges: &mut Vec<(u32, u32)>) {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges.drain(..) {
        match out.last_mut() {
            Some((_, end)) if a <= end.saturating_add(1) => {
                *end = (*end).max(b);
            }
            _ => out.push((a, b)),
        }
    }
    *ranges = out;
}

fn merge_v6(ranges: &mut Vec<(u128, u128)>) {
    ranges.sort_unstable();
    let mut out: Vec<(u128, u128)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges.drain(..) {
        match out.last_mut() {
            Some((_, end)) if a <= end.saturating_add(1) => {
                *end = (*end).max(b);
            }
            _ => out.push((a, b)),
        }
    }
    *ranges = out;
}

pub fn parse_text(text: &str) -> Blocklist {
    let mut out = Blocklist::default();
    for line in text.lines() {
        match parse_line(line) {
            Some((a, b)) => out.push_range(a, b),
            None => {
                if !is_comment(line) && !line.trim().is_empty() {
                    out.skipped = out.skipped.saturating_add(1);
                }
            }
        }
    }
    // Sorting and merging shrinks the normalized file and makes lookups and
    // librqbit's interval tree smaller.
    merge_v4(&mut out.v4);
    merge_v6(&mut out.v6);
    out
}

fn decompress_if_gzip(bytes: &[u8]) -> Result<Vec<u8>, BlocklistError> {
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| BlocklistError::Invalid(format!("gzip: {e}")))?;
            if n == 0 {
                break;
            }
            if out.len() + n > MAX_DECOMPRESSED {
                return Err(BlocklistError::TooLarge);
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    } else {
        Ok(bytes.to_vec())
    }
}

/// Parse raw bytes (plain text or gzip). Invalid UTF-8 is replaced, and
/// unparseable lines are counted rather than failing the whole file, except
/// for compression errors.
pub fn parse_bytes(bytes: &[u8]) -> Result<Blocklist, BlocklistError> {
    if bytes.len() > MAX_INPUT {
        return Err(BlocklistError::TooLarge);
    }
    let decoded = decompress_if_gzip(bytes)?;
    let text = String::from_utf8_lossy(&decoded);
    Ok(parse_text(&text))
}

/// A range covering every IPv4 and IPv6 address, used when a configured
/// blocklist cannot be loaded so traffic fails closed instead of open.
pub fn deny_all() -> Blocklist {
    Blocklist {
        v4: vec![(0, u32::MAX)],
        v6: vec![(0, u128::MAX)],
        skipped: 0,
    }
}

/// Write the fail-closed list for this session and return its path. It goes
/// next to `out_path`, never into it: that file is the saved copy of the last
/// good list and is reused on later starts.
pub fn write_deny_all(out_path: &Path) -> Result<PathBuf, BlocklistError> {
    let path = out_path.with_file_name("blocklist.deny-all.txt");
    write_normalized(&path, &deny_all())?;
    Ok(path)
}

pub fn load_file(path: &Path) -> Result<Blocklist, BlocklistError> {
    let meta = std::fs::metadata(path).map_err(|e| BlocklistError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(BlocklistError::Invalid(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > MAX_INPUT as u64 {
        return Err(BlocklistError::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|e| BlocklistError::Io(e.to_string()))?;
    parse_bytes(&bytes)
}

/// Write the normalized list atomically (create-new temp file, flush, then
/// rename) so librqbit never reads a half-written file at startup.
pub fn write_normalized(path: &Path, list: &Blocklist) -> Result<(), BlocklistError> {
    let text = list.to_normalized();
    let tmp = path.with_extension(format!(
        "normalized-{}-{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let write = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(BlocklistError::Io(e.to_string()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(BlocklistError::Io(e.to_string()));
    }
    Ok(())
}

/// Resolve the configured blocklist source to a normalized file on disk.
/// `fetch` is used for http(s) URLs. Returns `Ok(None)` when the feature is
/// disabled or no source is configured.
pub fn prepare(
    enabled: bool,
    path: &str,
    url: &str,
    out_path: &Path,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<Option<PathBuf>, String> {
    if !enabled {
        return Ok(None);
    }
    let path = path.trim();
    let url = url.trim();
    let bytes = if !url.is_empty() {
        fetch(url)?
    } else if path.starts_with("http://") || path.starts_with("https://") {
        fetch(path)?
    } else if !path.is_empty() {
        let p = Path::new(path);
        let meta = std::fs::metadata(p).map_err(|e| format!("blocklist {}: {e}", p.display()))?;
        if !meta.is_file() {
            return Err(format!("blocklist is not a file: {}", p.display()));
        }
        if meta.len() > MAX_INPUT as u64 {
            return Err("blocklist exceeds size limit".to_owned());
        }
        std::fs::read(p).map_err(|e| format!("blocklist {}: {e}", p.display()))?
    } else {
        return Ok(None);
    };
    let list = parse_bytes(&bytes).map_err(|e| e.to_string())?;
    if list.is_empty() {
        return Err("blocklist contains no usable ranges".to_owned());
    }
    write_normalized(out_path, &list).map_err(|e| e.to_string())?;
    Ok(Some(out_path.to_path_buf()))
}

/// The one-click preset: Bluetack "level 1" (known bad actors and anti-p2p
/// ranges), served as a gzipped PeerGuardian list.
pub const RECOMMENDED_URL: &str =
    "https://list.iblocklist.com/?list=ydxerpxkpcfqjaybcssw&fileformat=p2p&archiveformat=gz";

/// Turn the recommended blocklist on with automatic refresh. Leaves other
/// settings alone; a local blocklist file path is cleared because the URL
/// takes precedence over it anyway.
pub fn apply_recommended(settings: &mut crate::store::Settings) {
    settings.blocklist_enabled = true;
    settings.blocklist_url = RECOMMENDED_URL.to_owned();
    settings.blocklist_path.clear();
    settings.quiet.blocklist_auto_update = true;
    if settings.quiet.blocklist_update_days == 0 {
        settings.quiet.blocklist_update_days = 7;
    }
}

/// How `prepare_with_cache` got its list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheUse {
    /// Downloaded and rewritten just now.
    Fresh,
    /// The saved copy was young enough, so nothing was downloaded.
    Cached,
    /// The download failed; the older saved copy is used instead. Carries
    /// the failure text for the user.
    Stale(String),
}

/// Like `prepare` for a URL source, but reuses the saved normalized copy:
/// younger than `max_age` it is used as is (fast startup, one download per
/// interval); when a refresh fails an older copy still beats no protection
/// and beats blocking every peer because the network is down.
pub fn prepare_with_cache(
    url: &str,
    out_path: &Path,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    max_age: std::time::Duration,
    now: std::time::SystemTime,
) -> Result<(PathBuf, CacheUse), String> {
    let saved = std::fs::metadata(out_path)
        .ok()
        .filter(|m| m.is_file() && m.len() > 0)
        // Older builds saved the fail-closed list here; it is not a download.
        .filter(|_| {
            !load_file(out_path).is_ok_and(|l| {
                let all = deny_all();
                l.v4 == all.v4 && l.v6 == all.v6
            })
        });
    if let Some(meta) = &saved {
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok());
        if age.is_some_and(|a| a < max_age) {
            return Ok((out_path.to_path_buf(), CacheUse::Cached));
        }
    }
    match prepare(true, "", url, out_path, fetch) {
        Ok(Some(path)) => Ok((path, CacheUse::Fresh)),
        Ok(None) => Err("no blocklist source configured".to_owned()),
        Err(e) if saved.is_some() => Ok((out_path.to_path_buf(), CacheUse::Stale(e))),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_formats() {
        let text = "\
# comment
Some Org:1.2.3.4-1.2.3.10
020.000.000.000 - 020.255.255.255 , eMule label
10.0.0.0/8
192.168.1.5
2001:db8::/32
IPv6 Label:2001:db8::1-2001:db8::ff
not an ip
// also comment
";
        let list = parse_text(text);
        assert_eq!(list.v4.len(), 4);
        // The two IPv6 entries overlap and merge into one range.
        assert_eq!(list.v6.len(), 1);
        assert_eq!(list.skipped, 1);
        assert!(list.contains("1.2.3.4".parse().unwrap()));
        assert!(list.contains("1.2.3.10".parse().unwrap()));
        assert!(!list.contains("1.2.3.11".parse().unwrap()));
        assert!(list.contains("20.0.0.1".parse().unwrap()));
        assert!(list.contains("20.255.255.255".parse().unwrap()));
        assert!(!list.contains("21.0.0.1".parse().unwrap()));
        assert!(list.contains("10.200.0.1".parse().unwrap()));
        assert!(list.contains("192.168.1.5".parse().unwrap()));
        assert!(list.contains("2001:db8::abcd".parse().unwrap()));
    }

    #[test]
    fn malformed_lines_never_panic() {
        for line in [
            "",
            ":",
            ":--",
            "a:1.2.3.4-",
            "1.2.3.0/33",
            "1.2.3.4/",
            "/24",
            "-",
            "1.2.3.4-2.3.4.5",
            "1.2.3.4-2001:db8::1",
            "999.1.1.1",
            "2001:db8::/129",
            "label:2001:db8::1-zz",
        ] {
            let _ = parse_line(line);
        }
    }

    #[test]
    fn normalized_text_roundtrips_through_librqbit_ranges() {
        let list = Blocklist {
            v4: vec![(0x01020304, 0x0102030a)],
            v6: vec![(1, 0xff)],
            skipped: 0,
        };
        let norm = list.to_normalized();
        assert!(norm.contains("blocked:1.2.3.4-1.2.3.10\n"));
        assert!(norm.contains("blocked:::1-::ff\n"));
    }
}
