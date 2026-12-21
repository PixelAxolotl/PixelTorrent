//! Single-instance guard and "open this magnet/.torrent" forwarding.
//!
//! The first copy listens on a loopback port and records the port and a
//! random token in the data folder. A second copy (for example launched by
//! Windows when a magnet link is clicked) connects, hands over its
//! arguments and exits. Only loopback is used and every message carries the
//! token, so other local software cannot inject links without reading the
//! user's data folder.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PORT_FILE: &str = "instance.port";
const TOKEN_FILE: &str = "instance.token";
const GREETING: &str = "PIXELTORRENT 1";
const MAX_LINES: usize = 64;
const MAX_LINE_BYTES: usize = 8 * 1024;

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
}

/// Outcome of starting up.
pub enum Claim {
    /// No other copy is running; this one is primary.
    Primary(Listener),
    /// Another copy accepted the arguments; this one should exit.
    Forwarded,
}

/// Become the primary instance, or hand `args` to the running one.
pub fn claim(data_dir: &Path, args: &[String]) -> io::Result<Claim> {
    if forward(data_dir, args).is_ok() {
        return Ok(Claim::Forwarded);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let token = random_token();
    let port_file = data_dir.join(PORT_FILE);
    let token_file = data_dir.join(TOKEN_FILE);
    std::fs::write(&token_file, &token)?;
    std::fs::write(&port_file, port.to_string())?;
    Ok(Claim::Primary(Listener {
        listener,
        token,
        port_file,
        token_file,
    }))
}

fn forward(data_dir: &Path, args: &[String]) -> io::Result<()> {
    let port: u16 = std::fs::read_to_string(data_dir.join(PORT_FILE))?
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad port file"))?;
    let token = std::fs::read_to_string(data_dir.join(TOKEN_FILE))?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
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
    if reply.trim() == "OK" {
        Ok(())
    } else {
        Err(io::Error::other("not acknowledged"))
    }
}

/// Removes the port/token files on drop so a later launch does not try to
/// talk to a copy that is gone (a stale file only costs one failed connect).
pub struct Guard {
    port_file: PathBuf,
    token_file: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.port_file);
        let _ = std::fs::remove_file(&self.token_file);
    }
}

impl Listener {
    /// Serve forwarded arguments on a background thread until the process
    /// ends. `on_args` receives the raw argument lines of each forward.
    pub fn serve<F>(self, on_args: F) -> Guard
    where
        F: Fn(Vec<String>) + Send + 'static,
    {
        let guard = Guard {
            port_file: self.port_file.clone(),
            token_file: self.token_file.clone(),
        };
        std::thread::spawn(move || {
            for stream in self.listener.incoming() {
                let Ok(stream) = stream else { continue };
                if let Some(args) = self.read_request(stream) {
                    on_args(args);
                }
            }
        });
        guard
    }

    fn read_request(&self, mut stream: TcpStream) -> Option<Vec<String>> {
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .ok()?;
        let mut reader = BufReader::new((&stream).take(((MAX_LINES + 2) * MAX_LINE_BYTES) as u64));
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
        stream.write_all(b"OK\n").ok()?;
        Some(args)
    }
}
