//! Create `.torrent` files from a file or folder.
//!
//! Hashing runs on a throwaway runtime of its own, so callers only need to
//! keep it off the UI thread. The `.torrent` is written next to the source.

use std::path::{Path, PathBuf};

use crate::commands::CmdError;
use crate::create_v2::{self, Value};

/// Which clients the torrent is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Format {
    /// Every client.
    #[default]
    V1,
    /// Every client, with the v2 hashes too.
    Hybrid,
    /// Only clients that know BitTorrent v2.
    V2,
}

impl Format {
    /// The format of a choice in the window.
    pub fn parse(label: &str) -> Self {
        match label {
            "Hybrid" => Self::Hybrid,
            "v2" => Self::V2,
            _ => Self::V1,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateInput {
    pub source: String,
    /// One tracker URL per line; blank lines and duplicates are dropped.
    pub trackers: String,
    pub comment: String,
    /// Space or newline separated http(s) URLs (BEP 19 `url-list`).
    pub web_seeds: String,
    /// "Auto" or a size such as "512 KiB" / "4 MiB".
    pub piece: String,
    pub private: bool,
    pub format: Format,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub path: PathBuf,
    pub info_hash: String,
    pub piece_length: u32,
    pub total_bytes: u64,
    /// Each file starts a piece of its own in a v2 or hybrid torrent.
    pub pieces: u64,
}

fn bad(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_create", msg)
}

/// Piece length for a "Piece size" choice; `None` means pick automatically.
pub fn parse_piece(label: &str) -> Result<Option<u32>, CmdError> {
    let label = label.trim();
    if label.is_empty() || label.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    let (num, unit) = label
        .split_once(' ')
        .ok_or_else(|| bad("piece size must look like \"512 KiB\""))?;
    let n: u32 = num.parse().map_err(|_| bad("piece size is not a number"))?;
    let mult = match unit.to_ascii_lowercase().as_str() {
        "kib" | "kb" => 1024,
        "mib" | "mb" => 1024 * 1024,
        _ => return Err(bad("piece size unit must be KiB or MiB")),
    };
    let bytes = n
        .checked_mul(mult)
        .filter(|b| b.is_power_of_two() && (16 * 1024..=64 * 1024 * 1024).contains(b))
        .ok_or_else(|| bad("piece size must be a power of two from 16 KiB to 64 MiB"))?;
    Ok(Some(bytes))
}

/// Smallest power-of-two piece length (16 KiB to 16 MiB) that keeps the
/// torrent to about 1500 pieces or fewer, the usual rule of thumb.
pub fn auto_piece_length(total_bytes: u64) -> u32 {
    let mut len: u64 = 16 * 1024;
    while len < 16 * 1024 * 1024 && total_bytes / len > 1500 {
        len *= 2;
    }
    len as u32
}

/// Valid, de-duplicated tracker URLs from free text.
pub fn parse_trackers(text: &str) -> Result<Vec<String>, CmdError> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let url = url::Url::parse(line).map_err(|_| bad(format!("not a valid URL: {line}")))?;
        if !matches!(url.scheme(), "http" | "https" | "udp") {
            return Err(bad(format!("tracker must be http, https or udp: {line}")));
        }
        if !out.iter().any(|t| t == line) {
            out.push(line.to_owned());
        }
    }
    Ok(out)
}

/// Valid web seed URLs from free text (space or newline separated).
pub fn parse_web_seeds(text: &str) -> Result<Vec<String>, CmdError> {
    let mut out: Vec<String> = Vec::new();
    for item in text.split_whitespace() {
        let url = url::Url::parse(item).map_err(|_| bad(format!("not a valid URL: {item}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(bad(format!("web seed must be http or https: {item}")));
        }
        if !out.iter().any(|t| t == item) {
            out.push(item.to_owned());
        }
    }
    Ok(out)
}

/// Add a `url-list` key to a finished metainfo. Bencode dictionary keys are
/// sorted and `url-list` sorts after every key the library writes, so it goes
/// last, just before the closing `e`.
pub fn append_url_list(mut torrent: Vec<u8>, urls: &[String]) -> Vec<u8> {
    if urls.is_empty() || torrent.last() != Some(&b'e') {
        return torrent;
    }
    torrent.pop();
    torrent.extend_from_slice(b"8:url-listl");
    for url in urls {
        torrent.extend_from_slice(format!("{}:{}", url.len(), url).as_bytes());
    }
    torrent.extend_from_slice(b"ee");
    torrent
}

/// The `url-list` (BEP 19 web seeds) of a metainfo: a single string or a list
/// of strings. Anything unreadable yields no seeds rather than an error, since
/// web seeds are optional.
pub fn read_url_list(torrent: &[u8]) -> Vec<String> {
    fn int(b: &[u8], i: &mut usize) -> Option<usize> {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        std::str::from_utf8(&b[start..*i]).ok()?.parse().ok()
    }
    fn string<'a>(b: &'a [u8], i: &mut usize) -> Option<&'a [u8]> {
        let n = int(b, i)?;
        if b.get(*i) != Some(&b':') {
            return None;
        }
        *i += 1;
        let s = b.get(*i..i.checked_add(n)?)?;
        *i += n;
        Some(s)
    }
    fn skip(b: &[u8], i: &mut usize, depth: u32) -> Option<()> {
        if depth > 64 {
            return None;
        }
        match *b.get(*i)? {
            b'i' => {
                *i += 1;
                while *b.get(*i)? != b'e' {
                    *i += 1;
                }
                *i += 1;
            }
            b'l' => {
                *i += 1;
                while *b.get(*i)? != b'e' {
                    skip(b, i, depth + 1)?;
                }
                *i += 1;
            }
            b'd' => {
                *i += 1;
                while *b.get(*i)? != b'e' {
                    string(b, i)?;
                    skip(b, i, depth + 1)?;
                }
                *i += 1;
            }
            b'0'..=b'9' => {
                string(b, i)?;
            }
            _ => return None,
        }
        Some(())
    }
    fn scan(b: &[u8]) -> Option<Vec<String>> {
        let mut i = 0;
        if b.first() != Some(&b'd') {
            return None;
        }
        i += 1;
        let text = |s: &[u8]| String::from_utf8(s.to_vec()).ok();
        while *b.get(i)? != b'e' {
            let key = string(b, &mut i)?;
            if key != b"url-list" {
                skip(b, &mut i, 0)?;
                continue;
            }
            return match *b.get(i)? {
                b'l' => {
                    i += 1;
                    let mut out = Vec::new();
                    while *b.get(i)? != b'e' {
                        out.extend(text(string(b, &mut i)?));
                    }
                    Some(out)
                }
                _ => Some(text(string(b, &mut i)?).into_iter().collect()),
            };
        }
        Some(Vec::new())
    }
    scan(torrent)
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .collect()
}

fn dir_size(path: &Path) -> u64 {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(m) if m.is_dir() => std::fs::read_dir(path)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| dir_size(&e.path())).sum())
            .unwrap_or(0),
        _ => 0,
    }
}

/// `<name>.torrent` beside the source, or `<name> (2).torrent` and so on
/// when that name is taken.
pub fn output_path(source: &Path) -> PathBuf {
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "torrent".to_owned());
    let mut candidate = parent.join(format!("{name}.torrent"));
    let mut n = 2;
    while candidate.exists() {
        candidate = parent.join(format!("{name} ({n}).torrent"));
        n += 1;
    }
    candidate
}

/// Hash `input.source` and write the `.torrent`. Blocks for as long as the
/// hashing takes.
pub fn create(input: &CreateInput) -> Result<Created, CmdError> {
    let source = PathBuf::from(input.source.trim());
    if input.source.trim().is_empty() {
        return Err(bad("choose a file or folder to share"));
    }
    if !source.exists() {
        return Err(bad("that file or folder does not exist"));
    }
    let total_bytes = dir_size(&source);
    if total_bytes == 0 {
        return Err(bad(
            "there is nothing to share: the file or folder is empty",
        ));
    }
    let trackers = parse_trackers(&input.trackers)?;
    let web_seeds = parse_web_seeds(&input.web_seeds)?;
    if input.private && trackers.is_empty() {
        return Err(bad("a private torrent needs at least one tracker"));
    }
    let piece_length = parse_piece(&input.piece)?.unwrap_or_else(|| auto_piece_length(total_bytes));
    let source = source.canonicalize().map_err(|e| bad(e.to_string()))?;
    let (bytes, info_hash, pieces) = match input.format {
        Format::V1 => {
            let (bytes, info_hash) = make_v1(&source, input, trackers, piece_length)?;
            (bytes, info_hash, total_bytes.div_ceil(piece_length as u64))
        }
        format => {
            let hybrid = format == Format::Hybrid;
            let made =
                create_v2::make(&source, piece_length, input.private, hybrid).map_err(bad)?;
            let bytes = with_outer_keys(made.info, made.piece_layers, input, trackers);
            (bytes, made.info_hash, made.pieces)
        }
    };
    let bytes = append_url_list(bytes, &web_seeds);
    let out = output_path(&PathBuf::from(input.source.trim()));
    std::fs::write(&out, &bytes)
        .map_err(|e| bad(format!("could not write {}: {e}", out.display())))?;
    Ok(Created {
        path: out,
        info_hash,
        piece_length,
        total_bytes,
        pieces,
    })
}

fn created_at() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// The whole `.torrent` around a v2 or hybrid `info`.
fn with_outer_keys(
    info: Value,
    piece_layers: Value,
    input: &CreateInput,
    trackers: Vec<String>,
) -> Vec<u8> {
    let mut top = std::collections::BTreeMap::new();
    let mut set = |key: &str, value| top.insert(key.as_bytes().to_vec(), value);
    if !trackers.is_empty() {
        let tier = trackers.iter().map(|t| Value::text(t)).collect();
        set("announce-list", Value::List(vec![Value::List(tier)]));
    }
    let comment = input.comment.trim();
    if !comment.is_empty() {
        set("comment", Value::text(comment));
    }
    set("created by", Value::text("PixelTorrent"));
    if let Some(now) = created_at() {
        set("creation date", Value::Int(now));
    }
    set("encoding", Value::text("utf-8"));
    set("info", info);
    set("piece layers", piece_layers);
    let mut bytes = Vec::new();
    Value::Dict(top).encode(&mut bytes);
    bytes
}

fn make_v1(
    source: &Path,
    input: &CreateInput,
    trackers: Vec<String>,
    piece_length: u32,
) -> Result<(Vec<u8>, String), CmdError> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| bad(e.to_string()))?;
    let mut made = rt
        .block_on(async {
            // The spawner grabs the runtime handle, so it is built inside it.
            let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
            librqbit::create_torrent(
                source,
                librqbit::CreateTorrentOptions {
                    name: None,
                    trackers,
                    piece_length: Some(piece_length),
                    private: input.private,
                },
                &spawner,
            )
            .await
        })
        .map_err(|e| bad(format!("{e:#}")))?;
    let comment = input.comment.trim();
    if !comment.is_empty() {
        made.meta.comment = Some(librqbit::ByteBufOwned::from(comment.as_bytes()));
    }
    made.meta.created_by = Some(librqbit::ByteBufOwned::from(&b"PixelTorrent"[..]));
    made.meta.creation_date = created_at().map(|secs| secs as usize);
    let bytes = made.as_bytes().map_err(|e| bad(format!("{e:#}")))?.to_vec();
    Ok((bytes, made.info_hash().as_string()))
}
