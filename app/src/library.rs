//! Library organization: path template rendering, Windows-safe
//! sanitization, and collision-safe destination planning.
//!
//! Templates are relative paths with `/` as separator, e.g. the default
//! `{series}/Season {season:02}/{series} - S{season:02}E{episode:02}.{ext}`.
//! Placeholders: `{series} {season} {episode} {absolute_episode} {title}`
//! `{resolution} {source} {group} {ext}`, with optional zero-pad width for
//! the numeric ones (`{season:02}`, `{episode:02}`).

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Default relative-path template for organized episodes.
pub const DEFAULT_TEMPLATE: &str =
    "{series}/Season {season:02}/{series} - S{season:02}E{episode:02}.{ext}";

/// How the organized file should be placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrganizeMode {
    Move,
    Hardlink,
}

/// Metadata values used to render a template. `None` (or empty string for
/// text) means "unknown"; rendering a template that needs it fails with
/// [`LibraryError::MissingValue`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateVars {
    pub series: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub absolute_episode: Option<u32>,
    pub title: Option<String>,
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub group: Option<String>,
    pub ext: Option<String>,
}

/// Typed failures for template rendering and destination planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryError {
    UnknownPlaceholder(String),
    MalformedTemplate(String),
    MissingValue(String),
    UnsafePath(String),
    Collision(String),
}

impl fmt::Display for LibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownPlaceholder(s) => write!(f, "unknown placeholder: {s}"),
            Self::MalformedTemplate(s) => write!(f, "malformed template: {s}"),
            Self::MissingValue(s) => write!(f, "missing value for: {s}"),
            Self::UnsafePath(s) => write!(f, "unsafe path: {s}"),
            Self::Collision(s) => write!(f, "no free name: {s}"),
        }
    }
}

impl std::error::Error for LibraryError {}

fn text_var(value: &Option<String>, name: &str) -> Result<String, LibraryError> {
    match value {
        Some(v) if !v.trim().is_empty() => Ok(v.trim().to_owned()),
        _ => Err(LibraryError::MissingValue(name.to_owned())),
    }
}

fn num_var(value: Option<u32>, name: &str, width: Option<usize>) -> Result<String, LibraryError> {
    match value {
        Some(v) => Ok(match width {
            Some(w) => format!("{v:0>w$}"),
            None => v.to_string(),
        }),
        None => Err(LibraryError::MissingValue(name.to_owned())),
    }
}

/// Clean one injected metadata value so it always stays inside a single
/// path component: surrounding whitespace is trimmed and every
/// separator/invalid char (`/ \ :` etc.) becomes `_`. Template literal `/`
/// stays the only separator.
fn sanitize_value(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn lookup(name: &str, width: Option<usize>, vars: &TemplateVars) -> Result<String, LibraryError> {
    if width.is_some() {
        match name {
            "season" | "episode" | "absolute_episode" => {}
            _ => {
                return Err(LibraryError::MalformedTemplate(format!(
                    "width only allowed on season/episode/absolute_episode, got {{{name}}}"
                )));
            }
        }
    }
    match name {
        "series" => text_var(&vars.series, name).map(|v| sanitize_value(&v)),
        "title" => text_var(&vars.title, name).map(|v| sanitize_value(&v)),
        "resolution" => text_var(&vars.resolution, name).map(|v| sanitize_value(&v)),
        "source" => text_var(&vars.source, name).map(|v| sanitize_value(&v)),
        "group" => text_var(&vars.group, name).map(|v| sanitize_value(&v)),
        "ext" => text_var(&vars.ext, name).map(|e| sanitize_value(e.trim_start_matches('.'))),
        "season" => num_var(vars.season, name, width),
        "episode" => num_var(vars.episode, name, width),
        "absolute_episode" => num_var(vars.absolute_episode, name, width),
        _ => Err(LibraryError::UnknownPlaceholder(name.to_owned())),
    }
}

enum Segment {
    Literal(String),
    Field { name: String, width: Option<usize> },
}

fn parse_template(template: &str) -> Result<Vec<Segment>, LibraryError> {
    if template.is_empty() {
        return Err(LibraryError::MalformedTemplate(
            "template is empty".to_owned(),
        ));
    }
    let bytes = template.as_bytes();
    let mut segs = Vec::new();
    let mut lit = String::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let start = i;
                let Some(end) = template[start..].find('}') else {
                    return Err(LibraryError::MalformedTemplate(format!(
                        "unclosed '{{' at byte {start}"
                    )));
                };
                let inner = &template[start + 1..start + end];
                if inner.is_empty() || inner.contains('{') {
                    return Err(LibraryError::MalformedTemplate(format!(
                        "bad placeholder '{{{inner}}}'"
                    )));
                }
                let (name, width) = match inner.split_once(':') {
                    Some((n, w)) => {
                        if n.is_empty() || w.is_empty() || !w.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(LibraryError::MalformedTemplate(format!(
                                "bad placeholder '{{{inner}}}'"
                            )));
                        }
                        let width: usize = w.parse().map_err(|_| {
                            LibraryError::MalformedTemplate(format!("bad width in '{{{inner}}}'"))
                        })?;
                        if width > 10 {
                            return Err(LibraryError::MalformedTemplate(format!(
                                "width too large in '{{{inner}}}'"
                            )));
                        }
                        (n, Some(width))
                    }
                    None => (inner, None),
                };
                if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    return Err(LibraryError::MalformedTemplate(format!(
                        "bad placeholder '{{{inner}}}'"
                    )));
                }
                if !lit.is_empty() {
                    segs.push(Segment::Literal(std::mem::take(&mut lit)));
                }
                segs.push(Segment::Field {
                    name: name.to_owned(),
                    width,
                });
                i = start + end + 1;
            }
            b'}' => {
                return Err(LibraryError::MalformedTemplate(format!(
                    "stray '}}' at byte {i}"
                )));
            }
            _ => {
                // Push one char (templates are small; char-boundary safe).
                let ch = template[i..].chars().next().expect("char boundary");
                lit.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !lit.is_empty() {
        segs.push(Segment::Literal(lit));
    }
    Ok(segs)
}

fn is_reserved_stem(stem: &str) -> bool {
    // Windows compares the stem ignoring trailing spaces/dots.
    let stem = stem.trim_end_matches([' ', '.']);
    // Map superscript ¹²³ so COM¹/LPT³ count as COM1/LPT3.
    let upper: String = stem
        .to_uppercase()
        .chars()
        .map(|c| match c {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            _ => c,
        })
        .collect();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    if let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    {
        return matches!(rest, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9");
    }
    false
}

/// Make one path component safe on Windows: invalid/control chars become
/// `_`, trailing dots/spaces are trimmed, `.`/`..`/empty become `_`, and
/// reserved device names get a leading `_`. Overlong components are
/// truncated to 100 chars keeping the extension, then re-trimmed.
pub fn sanitize_component(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    s = s.trim_end_matches(['.', ' ']).to_owned();
    // shortcut: components longer than filesystems like get truncated here,
    // keeping the extension so the file type survives.
    if s.chars().count() > 100 {
        s = match s.rfind('.') {
            Some(dot) if dot > 0 => {
                let ext = &s[dot..];
                if ext.chars().count() >= 100 {
                    s.chars().take(100).collect()
                } else {
                    let keep = 100 - ext.chars().count();
                    s.chars().take(keep).collect::<String>() + ext
                }
            }
            _ => s.chars().take(100).collect(),
        };
        s = s.trim_end_matches(['.', ' ']).to_owned();
    }
    if s.is_empty() || s == "." || s == ".." {
        return "_".to_owned();
    }
    let stem = s.split('.').next().unwrap_or("");
    if is_reserved_stem(stem) {
        return format!("_{s}");
    }
    s
}

/// Render `template` with `vars` into a relative [`PathBuf`]. Only `/` in
/// template literals separates components (`\` there is rejected); every
/// injected value is pre-sanitized so it stays one component. Every
/// component is sanitized again, and absolute templates are rejected.
pub fn render_relative_path(template: &str, vars: &TemplateVars) -> Result<PathBuf, LibraryError> {
    if template.starts_with('/') {
        return Err(LibraryError::UnsafePath(
            "template must be relative".to_owned(),
        ));
    }
    let mut components: Vec<String> = Vec::new();
    let mut current = String::new();
    for seg in parse_template(template)? {
        match seg {
            Segment::Literal(l) => {
                if l.contains('\\') {
                    return Err(LibraryError::UnsafePath(
                        "backslash separator is not allowed".to_owned(),
                    ));
                }
                let mut parts = l.split('/');
                current.push_str(parts.next().unwrap_or(""));
                for part in parts {
                    components.push(std::mem::take(&mut current));
                    current.push_str(part);
                }
            }
            Segment::Field { name, width } => current.push_str(&lookup(&name, width, vars)?),
        }
    }
    components.push(current);
    if components.iter().all(|c| c.is_empty()) {
        return Err(LibraryError::UnsafePath(
            "template rendered empty".to_owned(),
        ));
    }
    let mut path = PathBuf::new();
    for comp in &components {
        // Raw `.`/`..` literals never survive: sanitize maps them to `_`.
        path.push(sanitize_component(comp));
    }
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDestination {
    pub destination: PathBuf,
    pub mode: OrganizeMode,
}

/// Windows and default macOS filesystems compare case-insensitively; Windows
/// also treats `/` and `\` as the same separator. Linux paths are case
/// sensitive.
fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
        norm(a) == norm(b)
    }
    #[cfg(target_os = "macos")]
    {
        let norm = |p: &Path| p.to_string_lossy().to_lowercase();
        norm(a) == norm(b)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let norm = |p: &Path| p.components().collect::<PathBuf>();
        norm(a) == norm(b)
    }
}

/// Collision-free destination inside `library_root` for `relative`.
///
/// `exists` checks whether a candidate is taken (pass `|p| p.exists()` in
/// production, a set lookup in tests). Same source/destination returns the
/// destination unchanged; otherwise the first free ` (2)`, ` (3)`, ... name
/// before the extension wins instead of overwriting.
pub fn plan_destination(
    source: &Path,
    library_root: &Path,
    relative: &Path,
    mode: OrganizeMode,
    exists: impl Fn(&Path) -> bool,
) -> Result<PlannedDestination, LibraryError> {
    for comp in relative.components() {
        match comp {
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(LibraryError::UnsafePath(format!(
                    "relative path must stay inside library root: {}",
                    relative.display()
                )));
            }
            Component::Normal(_) => {}
        }
    }
    let mut dest = PathBuf::from(library_root);
    dest.push(relative);
    if same_path(&dest, source) {
        return Ok(PlannedDestination {
            destination: dest,
            mode,
        });
    }
    if !exists(&dest) {
        return Ok(PlannedDestination {
            destination: dest,
            mode,
        });
    }
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()));
    for n in 2..10_000 {
        let candidate = match &ext {
            Some(e) => dest.with_file_name(format!("{stem} ({n}){e}")),
            None => dest.with_file_name(format!("{stem} ({n})")),
        };
        if !exists(&candidate) {
            return Ok(PlannedDestination {
                destination: candidate,
                mode,
            });
        }
    }
    Err(LibraryError::Collision(dest.display().to_string()))
}
