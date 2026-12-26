//! File logging for diagnostics. The release build is a GUI subsystem binary,
//! so `eprintln!` has no visible destination; persistent logs live under
//! `<data dir>/logs/pixeltorrent.log`. URLs and magnet links are reduced to
//! their host (or redacted entirely) before writing so passkeys never reach disk.

use log::{LevelFilter, Log, Metadata, Record};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const LOG_DIR: &str = "logs";
const LOG_FILE: &str = "pixeltorrent.log";
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub fn log_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(LOG_DIR)
}

pub fn log_path(data_dir: &Path) -> PathBuf {
    log_dir(data_dir).join(LOG_FILE)
}

/// Install the file logger and panic hook. Failure is not fatal; callers keep
/// running and can report the error on stderr.
pub fn init(data_dir: &Path) -> io::Result<PathBuf> {
    let dir = log_dir(data_dir);
    fs::create_dir_all(&dir)?;
    let path = dir.join(LOG_FILE);
    let file = open_log(&path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let (level, invalid) = match std::env::var("PIXELTORRENT_LOG") {
        Ok(raw) => match raw.parse::<LevelFilter>() {
            Ok(level) => (level, None),
            Err(_) => (LevelFilter::Info, Some(raw)),
        },
        Err(_) => (LevelFilter::Info, None),
    };
    let logger = Logger {
        level,
        file: Mutex::new(FileLog {
            path: path.clone(),
            file: Some(file),
            len,
        }),
    };
    log::set_boxed_logger(Box::new(logger))
        .map_err(|e| io::Error::new(io::ErrorKind::AlreadyExists, e))?;
    // Dependency crates only log at Warn and above; our own crates use `level`.
    log::set_max_level(level.max(LevelFilter::Warn));
    if let Some(raw) = invalid {
        log::warn!(
            target: "pixeltorrent::logging",
            "invalid PIXELTORRENT_LOG value {raw:?}; using info"
        );
    }
    install_panic_hook(path.clone());
    Ok(path)
}

fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

struct Logger {
    level: LevelFilter,
    file: Mutex<FileLog>,
}

struct FileLog {
    path: PathBuf,
    // Option so rotation can close the handle on Windows before renaming.
    file: Option<File>,
    len: u64,
}

impl FileLog {
    fn write_line(&mut self, line: &str) {
        if self.file.is_none() {
            self.file = open_log(&self.path).ok();
        }
        if self.len > 0 && self.len.saturating_add(line.len() as u64) > MAX_LOG_BYTES {
            self.rotate();
        }
        let Some(file) = self.file.as_mut() else {
            eprintln!("pixeltorrent: cannot open log {}", self.path.display());
            return;
        };
        if let Err(e) = file.write_all(line.as_bytes()).and_then(|_| file.flush()) {
            eprintln!(
                "pixeltorrent: cannot write log {}: {e}",
                self.path.display()
            );
        } else {
            self.len = self.len.saturating_add(line.len() as u64);
        }
    }

    fn rotate(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
        self.file = None;
        let old = self.path.with_file_name(format!("{LOG_FILE}.1"));
        let _ = fs::remove_file(&old);
        if fs::rename(&self.path, &old).is_err() {
            self.file = open_log(&self.path).ok();
            // Retry only after another full-size batch, not on every line.
            self.len = 0;
            return;
        }
        match open_log(&self.path) {
            Ok(file) => {
                self.file = Some(file);
                self.len = 0;
            }
            Err(e) => {
                // Put the old log back so later lines are not lost.
                if fs::rename(&old, &self.path).is_ok() {
                    self.file = open_log(&self.path).ok();
                }
                eprintln!("pixeltorrent: cannot rotate log: {e}");
            }
        }
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let own = metadata.target().starts_with("pixeltorrent");
        metadata.level() <= if own { self.level } else { LevelFilter::Warn }
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = redact_links(&record.args().to_string());
        let mut line = String::with_capacity(64 + message.len());
        let _ = writeln!(
            line,
            "{} {:<5} {}: {}",
            timestamp(),
            record.level(),
            record.target(),
            message
        );
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.write_line(&line);
    }

    fn flush(&self) {
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = file.file.as_mut() {
            let _ = f.flush();
        }
    }
}

fn install_panic_hook(path: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_owned());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_owned());
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("<unnamed>");
        // Bypass the logger mutex: the panicking thread may be holding it.
        let line = redact_links(&format!(
            "{} ERROR pixeltorrent::panic: panic at {location} (thread {thread}): {payload}\n",
            timestamp()
        ));
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
        previous(info);
    }));
}

#[cfg(windows)]
fn timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: `st` is a valid out-pointer for the duration of the call.
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

#[cfg(unix)]
fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let time = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `tm` is a valid out-pointer; localtime_r fills it.
    let ok = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    if ok {
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            now.subsec_millis()
        );
    }
    format!("{}.{:03}Z", now.as_secs(), now.subsec_millis())
}

#[cfg(not(any(windows, unix)))]
fn timestamp() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}Z", d.as_secs(), d.subsec_millis())
}

/// Strip URL userinfo, path, query, and fragment before text reaches the log.
/// A bare host (and port) stays readable; magnet links keep only their scheme.
fn redact_links(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if crate::commands::is_magnet_link(&input[i..]) {
            out.push_str("magnet:?<redacted>");
            i = skip_link_tail(bytes, i + "magnet:?".len());
            continue;
        }
        if let Some((scheme_end, after)) = url_scheme_at(bytes, i) {
            let mut end = after;
            while end < bytes.len() && !is_link_stop(bytes[end]) {
                end += 1;
            }
            let rest = &input[after..end];
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..authority_end];
            let host = authority.rsplit('@').next().unwrap_or(authority);
            out.push_str(&input[i..scheme_end]);
            out.push_str("://");
            out.push_str(host);
            if authority_end < rest.len() {
                out.push_str("/<redacted>");
            }
            i = end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn url_scheme_at(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    if !bytes.get(start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'-' | b'.'))
    {
        i += 1;
    }
    if bytes.get(i..i + 3) == Some(b"://") {
        Some((i, i + 3))
    } else {
        None
    }
}

fn skip_link_tail(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && !is_link_stop(bytes[i]) {
        i += 1;
    }
    i
}

fn is_link_stop(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b'<' | b'>' | b'(' | b')' | b'[' | b']' | b'{' | b'}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn redacts_url_secrets_and_keeps_host() {
        let text = "fetch https://user:secret@tracker.example:443/announce?passkey=abc failed";
        assert_eq!(
            redact_links(text),
            "fetch https://tracker.example:443/<redacted> failed"
        );
        assert_eq!(
            redact_links("http://host/path?token=1"),
            "http://host/<redacted>"
        );
        assert_eq!(redact_links("https://host"), "https://host");
        assert_eq!(
            redact_links("proxy socks5://u:p@127.0.0.1:1080 failed"),
            "proxy socks5://127.0.0.1:1080 failed"
        );
        assert_eq!(
            redact_links("magnet:?xt=urn:btih:abc&tr=https://tracker/passkey"),
            "magnet:?<redacted>"
        );
        assert_eq!(
            redact_links("bad link: MAGNET:?tr=https://tracker/passkey"),
            "bad link: magnet:?<redacted>"
        );
    }

    #[test]
    fn rotates_at_size_limit_and_keeps_one_backup() {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("pixeltorrent-log-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LOG_FILE);
        fs::write(&path, vec![b'x'; 64]).unwrap();
        let file = open_log(&path).unwrap();
        let mut log = FileLog {
            path: path.clone(),
            file: Some(file),
            len: MAX_LOG_BYTES,
        };
        log.write_line("fresh line\n");
        assert_eq!(
            fs::metadata(dir.join(format!("{LOG_FILE}.1")))
                .unwrap()
                .len(),
            64
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "fresh line\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn timestamp_has_date_and_time_fields() {
        let ts = timestamp();
        assert!(ts.len() >= 19, "timestamp too short: {ts}");
        assert!(ts.contains(':') && ts.contains('-'));
    }
}
