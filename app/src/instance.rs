//! Single-instance guard and "open this magnet/.torrent" forwarding.
//!
//! The first copy listens on a loopback port and records the port and a
//! random token in the data folder. A second copy (for example launched by
//! Windows when a magnet link is clicked) connects, hands over its
//! arguments and exits. Only loopback is used and every message carries the
//! token, so other local software cannot inject links without reading the
//! user's data folder.

use std::collections::hash_map::RandomState;
use std::fs::{File, TryLockError};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PORT_FILE: &str = "instance.port";
const TOKEN_FILE: &str = "instance.token";
/// Locked for as long as a copy runs; empty, so it can still be copied.
const LOCK_FILE: &str = "instance.lock";
const GREETING: &str = "PIXELTORRENT 1";
const CLOSING: &str = "CLOSING";
/// How long a starting copy may need to answer: it can first load a blocklist and
/// every torrent, and recover a move.
const REPLY_WAIT: Duration = Duration::from_secs(30);
/// How long a copy that closes waits for its deletes.
pub const CLOSE_WAIT: Duration = Duration::from_secs(10);
const PROGRAM_LIST: &str = if cfg!(windows) {
    "Task Manager"
} else if cfg!(target_os = "macos") {
    "Activity Monitor"
} else {
    "the system monitor"
};
const MAX_LINES: usize = 64;
const MAX_LINE_BYTES: usize = 8 * 1024;

/// Whether a copy of the app runs on the profile in `dir`.
pub fn is_running(dir: &Path) -> bool {
    let file = File::open(dir.join(LOCK_FILE));
    file.is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}

/// One thing the user asked the app to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchItem {
    Magnet(String),
    TorrentFile(PathBuf),
}

/// Command-line arguments split into items to open and whether the window
/// should stay hidden (`--minimized`, used by the start-with-Windows entry).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaunchArgs {
    pub items: Vec<LaunchItem>,
    pub minimized: bool,
    /// `--screenshots`: save a picture of every screen, then carry on.
    pub screenshots: bool,
}

/// Interpret arguments. Anything that is neither a `magnet:` link nor a
/// `.torrent` path is ignored, so a stray argument never reaches the add
/// flow.
pub fn parse_args<I, S>(args: I) -> LaunchArgs
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = LaunchArgs::default();
    for arg in args {
        let arg = arg.as_ref().trim();
        if arg.eq_ignore_ascii_case("--minimized") {
            out.minimized = true;
        } else if arg.eq_ignore_ascii_case("--screenshots") {
            out.screenshots = true;
        } else if arg
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:?"))
        {
            out.items.push(LaunchItem::Magnet(arg.to_owned()));
        } else if let Some(path) = torrent_path_arg(arg) {
            out.items.push(LaunchItem::TorrentFile(path));
        }
    }
    out
}

/// The arguments for the app restarting itself: the switches of this run,
/// without the links (they are kept in the store) or a screenshot run, and
/// `--minimized` as the window is now.
pub fn restart_args(args: &[String], minimized: bool) -> Vec<String> {
    let mut out: Vec<String> = args
        .iter()
        .filter(|a| {
            let one = parse_args([a.as_str()]);
            one.items.is_empty() && !one.minimized && !one.screenshots
        })
        .cloned()
        .collect();
    if minimized {
        out.push("--minimized".to_owned());
    }
    out
}

/// Start the app again. Call it last in `main`: the new copy waits for this
/// one to exit before it takes over.
pub fn respawn(args: &[String]) -> io::Result<()> {
    // Inside an AppImage the running binary's mount goes away with us.
    let exe = match std::env::var_os("APPIMAGE") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?,
    };
    std::process::Command::new(exe).args(args).spawn()?;
    Ok(())
}

/// A `.torrent` argument: a plain path or a `file://` URL from a desktop
/// entry (`%U`), decoded before the extension check.
fn torrent_path_arg(arg: &str) -> Option<PathBuf> {
    if arg.starts_with('-') {
        return None;
    }
    let path = if arg
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        url::Url::parse(arg).ok()?.to_file_path().ok()?
    } else {
        PathBuf::from(arg)
    };
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
        .then_some(path)
}

fn random_token() -> String {
    let mut parts = Vec::new();
    for _ in 0..2 {
        let mut h = RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        parts.push(format!("{:016x}", h.finish()));
    }
    parts.concat()
}

/// The running copy's end of the channel.
pub struct Listener {
    listener: TcpListener,
    token: String,
    port_file: PathBuf,
    token_file: PathBuf,
    lock: Option<File>,
}

/// Outcome of starting up.
pub enum Claim {
    /// No other copy is running; this one is primary.
    Primary(Listener),
    /// The same, but it cannot be reached by later launches. Hold on to the
    /// file: it keeps them out.
    Alone(File, io::Error),
    /// Another copy accepted the arguments; this one should exit.
    Forwarded,
}

/// Become the primary instance, or hand `args` to the running one. After an
/// error another copy may be running: nothing in `data_dir` may be opened.
pub fn claim(data_dir: &Path, args: &[String]) -> io::Result<Claim> {
    let try_lock = || -> Result<File, TryLockError> {
        let mut options = File::options();
        let options = options.create(true).truncate(false).write(true);
        let file = options.open(data_dir.join(LOCK_FILE));
        let file = file.map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(file)
    };
    // Another copy may be starting and not listen yet, or be closing.
    let until = Instant::now() + CLOSE_WAIT + Duration::from_secs(5);
    let lock = loop {
        // A free lock means no copy runs. A port file left by one that
        // crashed is not to be trusted: the port may be another program's now.
        let locked = try_lock();
        if let Ok(file) = locked {
            break Some(file);
        }
        let answer = match forward(data_dir, args) {
            Ok(()) => return Ok(Claim::Forwarded),
            Err(e) => e.kind(),
        };
        // One that took the message but is slow gets to it later: sending
        // again would open it twice.
        let slow = matches!(answer, ErrorKind::TimedOut | ErrorKind::WouldBlock);
        match locked {
            Ok(file) => break Some(file),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(_)) if slow || answer == ErrorKind::ResourceBusy => {}
            // Some network drives have no locks; the port is what is left then.
            Err(TryLockError::Error(e)) => {
                log::warn!("instance: cannot lock {}: {e}", data_dir.display());
                break None;
            }
        }
        if slow || Instant::now() > until {
            return Err(io::Error::other(format!(
                "PixelTorrent is already running, but it is still starting or does not \
                 answer. Wait a moment and try again, or close it in {PROGRAM_LIST} first."
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    match listen(data_dir) {
        Ok(listener) => Ok(Claim::Primary(Listener { lock, ..listener })),
        Err(e) => match lock {
            Some(lock) => Ok(Claim::Alone(lock, e)),
            None => Err(io::Error::new(
                e.kind(),
                format!("cannot listen for later launches: {e}"),
            )),
        },
    }
}

fn listen(data_dir: &Path) -> io::Result<Listener> {
    // Gone before anything slow: a second launch must not use a stale one.
    let _ = std::fs::remove_file(data_dir.join(PORT_FILE));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let token = random_token();
    let port_file = data_dir.join(PORT_FILE);
    let token_file = data_dir.join(TOKEN_FILE);
    std::fs::write(&token_file, &token)?;
    std::fs::write(&port_file, port.to_string())?;
    Ok(Listener {
        listener,
        token,
        port_file,
        token_file,
        lock: None,
    })
}

fn forward(data_dir: &Path, args: &[String]) -> io::Result<()> {
    let port: u16 = std::fs::read_to_string(data_dir.join(PORT_FILE))?
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad port file"))?;
    let token = std::fs::read_to_string(data_dir.join(TOKEN_FILE))?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Not `TimedOut`: that is for a copy that took the message.
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| io::Error::new(ErrorKind::NotConnected, e))?;
    stream.set_read_timeout(Some(REPLY_WAIT))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut msg = format!("{GREETING} {}\n", token.trim());
    for a in args.iter().take(MAX_LINES) {
        // Newlines would break the framing; an argument holding one is junk.
        if !a.contains(['\n', '\r']) && a.len() <= MAX_LINE_BYTES {
            msg.push_str(a);
            msg.push('\n');
        }
    }
    msg.push('\n');
    stream.write_all(msg.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    match reply.trim() {
        "OK" => Ok(()),
        CLOSING => Err(ErrorKind::ResourceBusy.into()),
        _ => Err(io::Error::other("not acknowledged")),
    }
}

/// Removes the port/token files on drop so a later launch does not try to
/// talk to a copy that is gone (a stale file only costs one failed connect).
pub struct Guard {
    port_file: PathBuf,
    token_file: PathBuf,
    closing: Arc<Mutex<bool>>,
    lock: Option<File>,
}

impl Guard {
    /// Take nothing more: later launches wait until this copy is gone.
    pub fn close(&self) {
        *lock_closing(&self.closing) = true;
    }

    /// The end of `main`: other threads can still save until the process is
    /// gone, so only its end may release the lock.
    pub fn lock_until_exit(mut self) {
        std::mem::forget(self.lock.take());
    }
}

fn lock_closing(closing: &Mutex<bool>) -> MutexGuard<'_, bool> {
    closing.lock().unwrap_or_else(|e| e.into_inner())
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.port_file);
        let _ = std::fs::remove_file(&self.token_file);
    }
}

/// The other launch stopped waiting and told the user to try again.
fn gave_up(stream: &TcpStream) -> bool {
    let _ = stream.set_nonblocking(true);
    let gone = match stream.peek(&mut [0]) {
        Ok(read) => read == 0,
        Err(e) => e.kind() != ErrorKind::WouldBlock,
    };
    let _ = stream.set_nonblocking(false);
    gone
}

impl Listener {
    /// Serve forwarded arguments on a background thread until the process
    /// ends. `on_args` receives the raw argument lines of each forward, before
    /// that launch gets its OK: it must have them safe when it returns, and not
    /// wait for the thread that calls `close`.
    pub fn serve<F>(mut self, on_args: F) -> Guard
    where
        F: Fn(Vec<String>) + Send + 'static,
    {
        let closing = Arc::new(Mutex::new(false));
        let guard = Guard {
            port_file: self.port_file.clone(),
            token_file: self.token_file.clone(),
            closing: closing.clone(),
            lock: self.lock.take(),
        };
        std::thread::spawn(move || {
            for stream in self.listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let Some(args) = self.read_request(&stream) else {
                    continue;
                };
                if gave_up(&stream) {
                    continue;
                }
                // Held over both: what got an OK is passed on before `close`.
                let closing = lock_closing(&closing);
                if *closing {
                    let _ = writeln!(stream, "{CLOSING}");
                } else {
                    on_args(args);
                    let _ = stream.write_all(b"OK\n");
                }
            }
        });
        guard
    }

    fn read_request(&self, stream: &TcpStream) -> Option<Vec<String>> {
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .ok()?;
        let mut reader = BufReader::new(stream.take(((MAX_LINES + 2) * MAX_LINE_BYTES) as u64));
        let mut first = String::new();
        reader.read_line(&mut first).ok()?;
        if first.trim() != format!("{GREETING} {}", self.token) {
            return None;
        }
        let mut args = Vec::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).ok()?;
            let line = line.trim_end_matches(['\r', '\n']);
            if n == 0 || line.is_empty() {
                break;
            }
            if args.len() >= MAX_LINES {
                return None;
            }
            args.push(line.to_owned());
        }
        Some(args)
    }
}
