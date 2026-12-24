// qBittorrent BT_backup import planner: dry-run only, no engine changes.
//
// qBittorrent keeps one `<infohash>.torrent` plus an optional
// `<infohash>.fastresume` per torrent. Layouts on disk differ: multi-file
// torrents usually live under `save_path/<name>/`, while single-file or
// "no subfolder" torrents sit directly under `save_path`. The engine always
// stores under `output_dir/<folder>`, so the plan reports which root matched
// and whether that matches the engine convention.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::engine::data_folder_name;

#[derive(Debug)]
pub enum ImportError {
    Io(std::io::Error),
    Parse(String),
    Torrent(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Io(e) => write!(f, "import I/O error: {e}"),
            ImportError::Parse(e) => write!(f, "import parse error: {e}"),
            ImportError::Torrent(e) => write!(f, "bad torrent: {e}"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ImportError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ImportError {
    fn from(e: std::io::Error) -> Self {
        ImportError::Io(e)
    }
}

// Minimal bencode reader: qB .fastresume files are small dicts, so a flat
// value tree beats a new dependency (and its merge conflicts).
#[derive(Debug, Clone)]
enum Benc {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Benc>),
    Dict(Vec<(Vec<u8>, Benc)>),
}

struct Parser<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn parse_value(&mut self) -> Result<Benc, String> {
        const MAX_DEPTH: usize = 64;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("bencode too deeply nested".to_owned());
        }
        let v = match self.buf.get(self.pos).copied() {
            Some(b'i') => self.parse_int().map(Benc::Int)?,
            Some(b'l') => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.buf.get(self.pos).copied() != Some(b'e') {
                    if self.pos >= self.buf.len() {
                        return Err("unterminated list".to_owned());
                    }
                    items.push(self.parse_value()?);
                }
                self.pos += 1;
                Benc::List(items)
            }
            Some(b'd') => {
                self.pos += 1;
                let mut pairs = Vec::new();
                while self.buf.get(self.pos).copied() != Some(b'e') {
                    if self.pos >= self.buf.len() {
                        return Err("unterminated dict".to_owned());
                    }
                    let Benc::Bytes(key) = self.parse_value()? else {
                        return Err("non-string dict key".to_owned());
                    };
                    let value = self.parse_value()?;
                    // First key wins; duplicates in the wild are junk.
                    if !pairs.iter().any(|(k, _): &(Vec<u8>, Benc)| k == &key) {
                        pairs.push((key, value));
                    }
                }
                self.pos += 1;
                Benc::Dict(pairs)
            }
            Some(c) if c.is_ascii_digit() => Benc::Bytes(self.parse_bytes()?),
            Some(c) => return Err(format!("unexpected bencode prefix: {c}")),
            None => return Err("unexpected end of bencode".to_owned()),
        };
        self.depth -= 1;
        Ok(v)
    }

    fn parse_int(&mut self) -> Result<i64, String> {
        self.pos += 1; // 'i'
        let start = self.pos;
        while self.buf.get(self.pos).copied() != Some(b'e') {
            if self.pos >= self.buf.len() {
                return Err("unterminated integer".to_owned());
            }
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.buf[start..self.pos])
            .map_err(|_| "non-utf8 integer".to_owned())?;
        self.pos += 1; // 'e'
        text.parse::<i64>()
            .map_err(|_| format!("bad integer: {text}"))
    }

    fn parse_bytes(&mut self) -> Result<Vec<u8>, String> {
        let start = self.pos;
        while self
            .buf
            .get(self.pos)
            .copied()
            .is_some_and(|c| c.is_ascii_digit())
        {
            self.pos += 1;
        }
        if self.buf.get(self.pos).copied() != Some(b':') {
            return Err("bad string length prefix".to_owned());
        }
        let len: usize = std::str::from_utf8(&self.buf[start..self.pos])
            .map_err(|_| "non-utf8 string length".to_owned())?
            .parse()
            .map_err(|_| "bad string length".to_owned())?;
        self.pos += 1; // ':'
        let end = self.pos.checked_add(len).ok_or("string length overflow")?;
        if end > self.buf.len() {
            return Err("string runs past end of input".to_owned());
        }
        let out = self.buf[self.pos..end].to_vec();
        self.pos = end;
        Ok(out)
    }
}

fn parse_bencode(buf: &[u8]) -> Result<Benc, String> {
    let mut p = Parser {
        buf,
        pos: 0,
        depth: 0,
    };
    let v = p.parse_value()?;
    if p.pos != buf.len() {
        return Err("trailing bytes after bencode value".to_owned());
    }
    Ok(v)
}

impl Benc {
    fn dict_get(&self, key: &str) -> Option<&Benc> {
        let Benc::Dict(pairs) = self else {
            return None;
        };
        pairs
            .iter()
            .find(|(k, _)| k == key.as_bytes())
            .map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<String> {
        match self {
            Benc::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }

    fn first_str(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|k| self.dict_get(k)?.as_str())
    }

    fn first_int(&self, keys: &[&str]) -> Option<i64> {
        keys.iter().find_map(|k| match self.dict_get(k)? {
            Benc::Int(i) => Some(*i),
            _ => None,
        })
    }
}

/// qBittorrent resume data we care about. Key names vary across qB versions
/// (libtorrent `save_path` plus `qBt-*` extensions), so each field tries
/// several spellings and treats the rest as unknown. When both are present
/// the libtorrent `save_path` wins over `qBt-savePath` (qB 4.x behavior).
#[derive(Debug, Clone, Default)]
pub struct FastResume {
    pub save_path: String,
    pub paused: bool,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub mapped_files: Vec<String>,
}

pub fn parse_fastresume(bytes: &[u8]) -> Result<FastResume, ImportError> {
    let root = parse_bencode(bytes).map_err(ImportError::Parse)?;
    if !matches!(root, Benc::Dict(_)) {
        return Err(ImportError::Parse("fastresume is not a dict".to_owned()));
    }
    let save_path = root
        .first_str(&["save_path", "qBt-savePath", "qBt-save_path", "savePath"])
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ImportError::Parse("fastresume has no save_path".to_owned()))?;
    let paused = root.first_int(&["paused", "qBt-paused"]).unwrap_or(0) != 0;
    let category = root.first_str(&["qBt-category", "category"]);
    let tags = root.first_str(&["qBt-tags", "tags"]);
    let mapped_files = match root.dict_get("mapped_files") {
        Some(Benc::List(items)) => items.iter().filter_map(|i| i.as_str()).collect(),
        _ => Vec::new(),
    };
    Ok(FastResume {
        save_path,
        paused,
        category,
        tags,
        mapped_files,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
}

#[derive(Debug, Clone)]
pub enum ImportIssue {
    MissingFastResume,
    CorruptFastResume { message: String },
    InfohashFilenameMismatch { path: PathBuf, stem: String },
    MappedFilesUnsupported { count: usize },
    MissingData { files: usize },
    ShortData { files: usize },
    EngineLayoutMismatch { engine_root: PathBuf },
}

impl ImportIssue {
    pub fn severity(&self) -> Severity {
        match self {
            ImportIssue::MissingFastResume | ImportIssue::EngineLayoutMismatch { .. } => {
                Severity::Info
            }
            _ => Severity::Warning,
        }
    }
}

impl fmt::Display for ImportIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportIssue::MissingFastResume => write!(f, "no .fastresume; used fallback save path"),
            ImportIssue::CorruptFastResume { message } => {
                write!(
                    f,
                    "unreadable .fastresume ({message}); used fallback save path"
                )
            }
            ImportIssue::InfohashFilenameMismatch { path, stem } => write!(
                f,
                "{} stem {stem} is not the torrent infohash",
                path.display()
            ),
            ImportIssue::MappedFilesUnsupported { count } => write!(
                f,
                "{count} remapped file(s) ignored; import uses torrent paths"
            ),
            ImportIssue::MissingData { files } => write!(f, "{files} file(s) missing on disk"),
            ImportIssue::ShortData { files } => write!(f, "{files} file(s) smaller than expected"),
            ImportIssue::EngineLayoutMismatch { engine_root } => write!(
                f,
                "data is not under the engine folder layout ({})",
                engine_root.display()
            ),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FileCheck {
    pub total: usize,
    pub present_full: usize,
    pub missing: Vec<String>,
    pub short: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub torrent_path: PathBuf,
    pub info_hash: String,
    pub name: String,
    // shortcut: whole .torrent bytes ride along per entry; fine for a
    // dry-run preview, revisit (re-read from disk / share via Arc) if scans
    // ever grow large.
    pub torrent_bytes: Vec<u8>,
    pub fast_resume: Option<FastResume>,
    pub save_path: String,
    pub content_root: PathBuf,
    pub engine_layout_ok: bool,
    pub file_check: FileCheck,
    pub issues: Vec<ImportIssue>,
}

#[derive(Debug)]
pub struct ImportEntry {
    pub torrent_path: PathBuf,
    pub result: Result<ImportPlan, ImportError>,
}

/// Join `root` with torrent-relative `rel` without ever escaping `root`:
/// only normal components survive, so `..`, absolute paths and prefixes die.
fn safe_join(root: &Path, rel: &Path) -> PathBuf {
    let mut out = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            out.push(part);
        }
    }
    out
}

fn check_files(root: &Path, files: &[(PathBuf, u64)]) -> (FileCheck, usize) {
    let mut check = FileCheck {
        total: files.len(),
        ..FileCheck::default()
    };
    // Zero-length files need no bytes, so an absent (or present) empty file
    // must not steer root choice or block the engine-layout fallback. They
    // still land in `missing` when absent so the preview reports them.
    let mut nonempty_present = 0;
    for (rel, len) in files {
        let path = safe_join(root, rel);
        let label = rel.to_string_lossy().into_owned();
        match std::fs::metadata(&path) {
            Ok(md) if md.is_file() && md.len() >= *len => {
                check.present_full += 1;
                if *len > 0 {
                    nonempty_present += 1;
                }
            }
            Ok(_) => check.short.push(label),
            Err(_) => check.missing.push(label),
        }
    }
    check.missing.sort();
    check.short.sort();
    (check, nonempty_present)
}

fn plan_for_torrent(
    torrent_path: &Path,
    torrent_bytes: Vec<u8>,
    fallback_save_path: &str,
) -> Result<ImportPlan, ImportError> {
    let meta = librqbit::torrent_from_bytes(&torrent_bytes)
        .map_err(|e| ImportError::Torrent(format!("{}: {e:#}", torrent_path.display())))?;
    let validated = meta
        .info
        .data
        .validate()
        .map_err(|e| ImportError::Torrent(format!("{}: {e:#}", torrent_path.display())))?;
    let info_hash = meta.info_hash.as_string();
    let name = validated
        .name()
        .map(|c| c.into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| info_hash.clone());

    let mut issues = Vec::new();
    let stem = torrent_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // qBittorrent names a hybrid torrent's files by its truncated v2 hash.
    let v2_stem = meta
        .info_hash_v2
        .map(|v2| v2.truncate_for_dht().as_string());
    if !stem.eq_ignore_ascii_case(&info_hash)
        && !v2_stem.is_some_and(|v2| stem.eq_ignore_ascii_case(&v2))
    {
        issues.push(ImportIssue::InfohashFilenameMismatch {
            path: torrent_path.to_path_buf(),
            stem,
        });
    }

    // Same-stem .fastresume; absence just means the fallback save path.
    let mut fast_resume = None;
    let fr_path = torrent_path.with_extension("fastresume");
    if fr_path.exists() {
        match std::fs::read(&fr_path) {
            Ok(bytes) => match parse_fastresume(&bytes) {
                Ok(fr) => {
                    if !fr.mapped_files.is_empty() {
                        issues.push(ImportIssue::MappedFilesUnsupported {
                            count: fr.mapped_files.len(),
                        });
                    }
                    fast_resume = Some(fr);
                }
                Err(e) => issues.push(ImportIssue::CorruptFastResume {
                    message: e.to_string(),
                }),
            },
            Err(e) => issues.push(ImportIssue::CorruptFastResume {
                message: e.to_string(),
            }),
        }
    } else {
        issues.push(ImportIssue::MissingFastResume);
    }
    // Torrents named `<stem>.TORRENT` still pair `<stem>.fastresume`
    // through with_extension above. A relative save_path is rejected (never
    // silently resolved against the process CWD): the fallback wins and the
    // substitution is reported.
    let mut save_path = fast_resume
        .as_ref()
        .map(|fr| fr.save_path.clone())
        .unwrap_or_else(|| fallback_save_path.to_owned());
    if !Path::new(&save_path).is_absolute() {
        issues.push(ImportIssue::CorruptFastResume {
            message: format!("relative save_path rejected: {save_path}"),
        });
        save_path = fallback_save_path.to_owned();
    }
    let save_root = Path::new(&save_path);

    // Torrent-relative paths (multi-file paths exclude the top dir; a
    // single-file torrent is just its name). Padding files are virtual.
    let mut files: Vec<(PathBuf, u64)> = Vec::new();
    for fd in validated.iter_file_details() {
        if fd.attrs().padding {
            continue;
        }
        files.push((fd.filename.to_pathbuf(), fd.len));
    }

    let engine_root = save_root.join(data_folder_name(&name, &info_hash));
    let qb_root = safe_join(save_root, Path::new(&name));
    let roots = [qb_root, save_root.to_path_buf(), engine_root.clone()];
    let mut best: Option<(usize, FileCheck, PathBuf)> = None;
    for root in &roots {
        let (check, score) = check_files(root, &files);
        let better = match &best {
            None => true,
            Some((prev_score, _, _)) => score > *prev_score,
        };
        if better {
            best = Some((score, check, root.clone()));
        }
    }
    let (best_score, mut file_check, mut content_root) = best.expect("roots never empty");
    // Nothing scoreable on disk yet (or only zero-length files exist): point
    // at where the engine would put it.
    if best_score == 0 {
        content_root = engine_root.clone();
        file_check = check_files(&content_root, &files).0;
    }
    let engine_layout_ok = content_root == engine_root;
    if !engine_layout_ok {
        issues.push(ImportIssue::EngineLayoutMismatch {
            engine_root: engine_root.clone(),
        });
    }
    // Sort data issues after layout ones for a stable preview order.
    let missing = file_check.missing.len();
    let short = file_check.short.len();
    if missing > 0 {
        issues.push(ImportIssue::MissingData { files: missing });
    }
    if short > 0 {
        issues.push(ImportIssue::ShortData { files: short });
    }

    Ok(ImportPlan {
        torrent_path: torrent_path.to_path_buf(),
        info_hash,
        name,
        torrent_bytes,
        fast_resume,
        save_path,
        content_root,
        engine_layout_ok,
        file_check,
        issues,
    })
}

/// Preview every `*.torrent` in `dir` (sorted). One bad file never kills the
/// scan: its error rides along in its own entry.
pub fn scan_backup_dir(
    dir: &Path,
    fallback_save_path: &str,
) -> Result<Vec<ImportEntry>, ImportError> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let read = std::fs::read_dir(dir).map_err(ImportError::Io)?;
    for entry in read {
        let entry = entry.map_err(ImportError::Io)?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
        {
            paths.push(path);
        }
    }
    paths.sort();

    let mut out = Vec::with_capacity(paths.len());
    for torrent_path in paths {
        let result = match std::fs::read(&torrent_path) {
            Ok(bytes) => plan_for_torrent(&torrent_path, bytes, fallback_save_path),
            Err(e) => Err(ImportError::Io(e)),
        };
        out.push(ImportEntry {
            torrent_path: torrent_path.clone(),
            result,
        });
    }
    Ok(out)
}
