//! Network safety helpers: proxy URL validation and isolation policy, plus a
//! minimal NAT-PMP client (RFC 6886) that creates and refreshes a port
//! mapping on the local gateway.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Proxy policy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyScheme {
    Socks5,
    Socks5h,
    Http,
    Https,
}

impl ProxyScheme {
    pub fn parse(scheme: &str) -> Option<Self> {
        match scheme.to_ascii_lowercase().as_str() {
            "socks5" => Some(Self::Socks5),
            "socks5h" => Some(Self::Socks5h),
            "http" => Some(Self::Http),
            "https" => Some(Self::Https),
            _ => None,
        }
    }
    /// Only SOCKS proxies can carry BitTorrent peer TCP; HTTP proxies are
    /// CONNECT-style and are used for HTTP traffic only.
    pub fn carries_peers(self) -> bool {
        matches!(self, Self::Socks5 | Self::Socks5h)
    }
}

/// Validate a proxy URL. Empty means "no proxy". Requires an explicit port.
pub fn validate_proxy_url(raw: &str) -> Result<Option<ProxyScheme>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let url = url::Url::parse(s).map_err(|e| format!("invalid proxy URL: {e}"))?;
    let scheme = ProxyScheme::parse(url.scheme())
        .ok_or_else(|| format!("unsupported proxy scheme \"{}\"", url.scheme()))?;
    if url.host_str().is_none() {
        return Err("proxy URL is missing a host".to_owned());
    }
    if url.port().is_none() {
        return Err("proxy URL must include a port (host:port)".to_owned());
    }
    if url.path() != "" && url.path() != "/" {
        return Err("proxy URL must not contain a path".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("proxy URL must not contain a query or fragment".to_owned());
    }
    if url.password().is_some() && url.username().is_empty() {
        return Err("proxy URL has a password but no username".to_owned());
    }
    Ok(Some(scheme))
}

/// Where a configured proxy applies. `strict` is the fail-closed mode: when
/// true, nothing may talk to the network outside the proxy (no DHT, LSD,
/// UDP trackers, inbound listening, or port mapping), so an unreachable proxy
/// means no traffic instead of a direct fallback.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyPlan {
    pub url: Option<String>,
    /// Peer TCP goes through the SOCKS proxy.
    pub peers: bool,
    /// HTTP clients (RSS, tracker list, blocklist fetch, HTTP announces) use
    /// the proxy.
    pub http: bool,
    pub strict: bool,
}

impl ProxyPlan {
    pub fn is_active(&self) -> bool {
        self.url.is_some()
    }
    pub fn peer_proxy_url(&self) -> Option<&str> {
        if self.peers {
            self.url.as_deref()
        } else {
            None
        }
    }
    pub fn http_proxy_url(&self) -> Option<&str> {
        if self.http {
            self.url.as_deref()
        } else {
            None
        }
    }
}

/// Resolve `proxy_url` + `route_all` into a policy. `route_all` requires a
/// SOCKS scheme because HTTP proxies cannot carry peer traffic.
pub fn proxy_plan(proxy_url: &str, route_all: bool) -> Result<ProxyPlan, String> {
    let Some(scheme) = validate_proxy_url(proxy_url)? else {
        return Ok(ProxyPlan::default());
    };
    let url = proxy_url.trim().to_owned();
    if scheme.carries_peers() {
        Ok(ProxyPlan {
            url: Some(url),
            peers: true,
            http: true,
            strict: route_all,
        })
    } else if route_all {
        Err(
            "HTTP proxies cannot carry peer traffic; uncheck \"route all traffic\" or use a socks5:// proxy"
                .to_owned(),
        )
    } else {
        Ok(ProxyPlan {
            url: Some(url),
            peers: false,
            http: true,
            strict: false,
        })
    }
}

// ---------------------------------------------------------------------------
// NAT-PMP (RFC 6886)
// ---------------------------------------------------------------------------

pub const NATPMP_PORT: u16 = 5351;
/// IANA protocol number for TCP in a NAT-PMP map request.
pub const PROTO_TCP: u16 = 6;
pub const DEFAULT_LIFETIME_SECS: u32 = 3600;
const REQUEST_ATTEMPTS: usize = 3;
const RESPONSE_TIMEOUT: Duration = Duration::from_millis(1000);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const MIN_REFRESH: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NatPmpError {
    Io(String),
    Refused(u16),
    Invalid(String),
}

impl fmt::Display for NatPmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NatPmpError::Io(e) => write!(f, "nat-pmp io error: {e}"),
            NatPmpError::Refused(code) => write!(f, "nat-pmp refused (code {code})"),
            NatPmpError::Invalid(e) => write!(f, "invalid nat-pmp response: {e}"),
        }
    }
}

impl std::error::Error for NatPmpError {}

/// External address request: version 0, opcode 0.
pub fn external_address_request() -> [u8; 2] {
    [0, 0]
}

/// Parse an external address response:
/// `[0, 128, result:u16, epoch:u32, ip:4]`.
pub fn parse_external_address_response(buf: &[u8]) -> Result<(u32, Ipv4Addr), NatPmpError> {
    if buf.len() < 12 {
        return Err(NatPmpError::Invalid(
            "short external address response".to_owned(),
        ));
    }
    if buf[0] != 0 || buf[1] != 128 {
        return Err(NatPmpError::Invalid(format!(
            "unexpected header {:02x} {:02x}",
            buf[0], buf[1]
        )));
    }
    let result = u16::from_be_bytes([buf[2], buf[3]]);
    if result != 0 {
        return Err(NatPmpError::Refused(result));
    }
    let epoch = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let ip = Ipv4Addr::new(buf[8], buf[9], buf[10], buf[11]);
    Ok((epoch, ip))
}

/// Map request: `[0, 1, protocol:u16, internal_port:u16, external_port:u16,
/// lifetime:u32]`. A lifetime of 0 deletes the mapping.
pub fn map_request(
    protocol: u16,
    internal_port: u16,
    external_port: u16,
    lifetime: u32,
) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[1] = 1;
    out[2..4].copy_from_slice(&protocol.to_be_bytes());
    out[4..6].copy_from_slice(&internal_port.to_be_bytes());
    out[6..8].copy_from_slice(&external_port.to_be_bytes());
    out[8..12].copy_from_slice(&lifetime.to_be_bytes());
    out
}

/// Parse a map response:
/// `[0, 129, result:u16, epoch:u32, internal:u16, external:u16, lifetime:u32]`.
pub fn parse_map_response(
    buf: &[u8],
    expected_internal_port: u16,
) -> Result<(u32, u16, u32), NatPmpError> {
    if buf.len() < 16 {
        return Err(NatPmpError::Invalid("short map response".to_owned()));
    }
    if buf[0] != 0 || buf[1] != 129 {
        return Err(NatPmpError::Invalid(format!(
            "unexpected header {:02x} {:02x}",
            buf[0], buf[1]
        )));
    }
    let result = u16::from_be_bytes([buf[2], buf[3]]);
    if result != 0 {
        return Err(NatPmpError::Refused(result));
    }
    let epoch = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let internal = u16::from_be_bytes([buf[8], buf[9]]);
    if internal != expected_internal_port {
        return Err(NatPmpError::Invalid(format!(
            "response internal port {internal} does not match {expected_internal_port}"
        )));
    }
    let external = u16::from_be_bytes([buf[10], buf[11]]);
    let lifetime = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
    Ok((epoch, external, lifetime))
}

/// Default IPv4 gateway via the Windows routing table (GetBestRoute2).
#[cfg(windows)]
pub fn default_gateway_v4() -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute2, MIB_IPFORWARD_ROW2};
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR_IN, SOCKADDR_INET,
    };
    let dest = SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 { S_addr: 0 },
            },
            sin_zero: [0; 8],
        },
    };
    let mut route: MIB_IPFORWARD_ROW2 = unsafe { std::mem::zeroed() };
    let mut source: SOCKADDR_INET = unsafe { std::mem::zeroed() };
    let status = unsafe {
        GetBestRoute2(
            std::ptr::null(),
            0,
            std::ptr::null(),
            &dest,
            0,
            &mut route,
            &mut source,
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: GetBestRoute2 filled `NextHop`; for an AF_INET destination the
    // returned next hop is IPv4.
    let family = unsafe { route.NextHop.si_family };
    if family != AF_INET {
        return None;
    }
    let addr = unsafe { route.NextHop.Ipv4.sin_addr.S_un.S_addr };
    let ip = Ipv4Addr::from(u32::from_be(addr));
    if ip.is_unspecified() || ip.is_loopback() {
        return None;
    }
    Some(ip)
}

#[cfg(target_os = "linux")]
pub fn default_gateway_v4() -> Option<Ipv4Addr> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    parse_proc_route_gateway(&table)
}

/// Pick the lowest-metric default route from `/proc/net/route`. The gateway
/// column is the IPv4 address in host byte order, printed as hex.
#[cfg(target_os = "linux")]
fn parse_proc_route_gateway(text: &str) -> Option<Ipv4Addr> {
    let mut best: Option<(u32, Ipv4Addr)> = None;
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 8 || cols[1] != "00000000" || cols[7] != "00000000" {
            continue;
        }
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        if flags & 0x1 == 0 {
            continue; // RTF_UP
        }
        let Some(gw) = decode_route_hex(cols[2]) else {
            continue;
        };
        if gw.is_unspecified() || gw.is_loopback() {
            continue;
        }
        let metric = cols[6].parse::<u32>().unwrap_or(u32::MAX);
        if best.is_none_or(|(m, _)| metric < m) {
            best = Some((metric, gw));
        }
    }
    best.map(|(_, gw)| gw)
}

#[cfg(target_os = "linux")]
fn decode_route_hex(hex: &str) -> Option<Ipv4Addr> {
    if hex.len() != 8 || !hex.is_ascii() {
        return None;
    }
    Some(Ipv4Addr::from(
        u32::from_str_radix(hex, 16).ok()?.to_ne_bytes(),
    ))
}

#[cfg(target_os = "macos")]
pub fn default_gateway_v4() -> Option<Ipv4Addr> {
    let output = std::process::Command::new("netstat")
        .args(["-rn", "-f", "inet"])
        .output()
        .or_else(|_| {
            std::process::Command::new("/usr/sbin/netstat")
                .args(["-rn", "-f", "inet"])
                .output()
        })
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_netstat_default(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
fn parse_netstat_default(text: &str) -> Option<Ipv4Addr> {
    text.lines().find_map(|line| {
        let mut cols = line.split_whitespace();
        if cols.next()? != "default" {
            return None;
        }
        let ip: Ipv4Addr = cols.next()?.parse().ok()?;
        (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
    })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn default_gateway_v4() -> Option<Ipv4Addr> {
    None
}

#[cfg(not(any(windows, unix)))]
pub fn default_gateway_v4() -> Option<Ipv4Addr> {
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NatPmpStatus {
    pub gateway: Option<Ipv4Addr>,
    pub external_ip: Option<Ipv4Addr>,
    pub mapped_port: Option<u16>,
    pub last_error: Option<String>,
}

struct Shared {
    stop: AtomicBool,
    status: Mutex<NatPmpStatus>,
}

impl Shared {
    fn set_status(&self, next: NatPmpStatus) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = next;
        }
    }
    fn error(&self, msg: String) {
        if let Ok(mut guard) = self.status.lock() {
            guard.last_error = Some(msg);
            guard.mapped_port = None;
        }
    }
}

/// Handle to a running NAT-PMP refresh task. Dropping it stops the task and
/// sends a best-effort delete request for the mapping.
pub struct NatPmpHandle {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl NatPmpHandle {
    pub fn start(port: u16) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            status: Mutex::new(NatPmpStatus::default()),
        });
        let thread = if port == 0 {
            shared.error("no listen port to map".to_owned());
            None
        } else {
            let task_shared = shared.clone();
            std::thread::Builder::new()
                .name("natpmp".to_owned())
                .spawn(move || run_natpmp(port, &task_shared))
                .ok()
        };
        Self { shared, thread }
    }

    pub fn status(&self) -> NatPmpStatus {
        self.shared
            .status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for NatPmpHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
    let step = Duration::from_millis(100);
    let mut left = duration;
    while !left.is_zero() && !stop.load(Ordering::SeqCst) {
        let chunk = left.min(step);
        std::thread::sleep(chunk);
        left = left.saturating_sub(chunk);
    }
}

fn exchange<T>(
    socket: &UdpSocket,
    request: &[u8],
    parse: impl Fn(&[u8]) -> Result<T, NatPmpError>,
    stop: &AtomicBool,
) -> Result<T, NatPmpError> {
    let mut last = NatPmpError::Io("no response".to_owned());
    let mut buf = [0u8; 64];
    for _ in 0..REQUEST_ATTEMPTS {
        if stop.load(Ordering::SeqCst) {
            return Err(NatPmpError::Io("stopped".to_owned()));
        }
        socket
            .send(request)
            .map_err(|e| NatPmpError::Io(e.to_string()))?;
        match socket.recv(&mut buf) {
            Ok(n) => match parse(&buf[..n]) {
                Ok(v) => return Ok(v),
                Err(e) => last = e,
            },
            Err(e) => last = NatPmpError::Io(e.to_string()),
        }
    }
    Err(last)
}

fn run_natpmp(port: u16, shared: &Shared) {
    let stop = &shared.stop;
    let mut gateway: Option<Ipv4Addr> = None;
    let mut socket: Option<UdpSocket> = None;
    let mut mapped: Option<(Ipv4Addr, u16)> = None;

    while !stop.load(Ordering::SeqCst) {
        let attempt = (|| -> Result<Duration, String> {
            let gw = match gateway {
                Some(gw) => gw,
                None => {
                    let gw = default_gateway_v4()
                        .ok_or_else(|| "no IPv4 default gateway for NAT-PMP".to_owned())?;
                    gateway = Some(gw);
                    gw
                }
            };
            if socket.is_none() {
                let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
                    .map_err(|e| format!("bind: {e}"))?;
                sock.connect(SocketAddr::from((gw, NATPMP_PORT)))
                    .map_err(|e| format!("connect: {e}"))?;
                sock.set_read_timeout(Some(RESPONSE_TIMEOUT))
                    .map_err(|e| format!("set timeout: {e}"))?;
                socket = Some(sock);
            }
            let sock = socket.as_ref().expect("created above");
            let (_epoch, external_ip) = exchange(
                sock,
                &external_address_request(),
                parse_external_address_response,
                stop,
            )
            .map_err(|e| e.to_string())?;
            let req = map_request(PROTO_TCP, port, port, DEFAULT_LIFETIME_SECS);
            let (_epoch, external_port, lifetime) =
                exchange(sock, &req, |b| parse_map_response(b, port), stop)
                    .map_err(|e| e.to_string())?;
            mapped = Some((gw, external_port));
            shared.set_status(NatPmpStatus {
                gateway: Some(gw),
                external_ip: Some(external_ip),
                mapped_port: Some(external_port),
                last_error: None,
            });
            let refresh_secs = (lifetime / 2).max(1) as u64;
            Ok(Duration::from_secs(refresh_secs).max(MIN_REFRESH))
        })();
        match attempt {
            Ok(wait) => sleep_interruptible(wait, stop),
            Err(e) => {
                shared.error(e);
                // Re-discover the gateway and rebuild the socket next time.
                gateway = None;
                socket = None;
                sleep_interruptible(RETRY_DELAY, stop);
            }
        }
    }

    // Best-effort delete so the router does not keep a stale mapping.
    if let Some((gw, external_port)) = mapped {
        if let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            if sock.connect(SocketAddr::from((gw, NATPMP_PORT))).is_ok() {
                let req = map_request(PROTO_TCP, port, external_port, 0);
                let _ = sock.send(&req);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_validation() {
        assert_eq!(validate_proxy_url("").unwrap(), None);
        assert_eq!(
            validate_proxy_url("socks5h://127.0.0.1:1080").unwrap(),
            Some(ProxyScheme::Socks5h)
        );
        assert_eq!(
            validate_proxy_url("http://user:pass@proxy.local:8080").unwrap(),
            Some(ProxyScheme::Http)
        );
        for bad in [
            "socks4://127.0.0.1:1080",
            "socks5://127.0.0.1",
            "socks5://:1080",
            "socks5://127.0.0.1:1080/path",
            "socks5://:secret@127.0.0.1:1080",
            "not a url",
        ] {
            assert!(validate_proxy_url(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn proxy_plan_isolation_policy() {
        let off = proxy_plan("", true).unwrap();
        assert!(!off.is_active());
        assert!(!off.strict);

        let strict = proxy_plan("socks5://127.0.0.1:9000", true).unwrap();
        assert!(strict.peers && strict.http && strict.strict);
        assert_eq!(strict.peer_proxy_url(), Some("socks5://127.0.0.1:9000"));

        let loose = proxy_plan("socks5h://127.0.0.1:9000", false).unwrap();
        assert!(loose.peers && !loose.strict);

        let http_only = proxy_plan("http://127.0.0.1:8080", false).unwrap();
        assert!(!http_only.peers && http_only.http);
        assert_eq!(http_only.peer_proxy_url(), None);
        assert!(proxy_plan("http://127.0.0.1:8080", true).is_err());
    }

    #[test]
    fn natpmp_request_encoding() {
        assert_eq!(external_address_request(), [0, 0]);
        let req = map_request(PROTO_TCP, 6881, 6881, 3600);
        assert_eq!(req, [0, 1, 0, 6, 0x1a, 0xe1, 0x1a, 0xe1, 0, 0, 0x0e, 0x10]);
        let del = map_request(PROTO_TCP, 6881, 6881, 0);
        assert_eq!(&del[8..12], &[0, 0, 0, 0]);
    }

    #[test]
    fn natpmp_response_parsing() {
        let mut ext = [0u8; 12];
        ext[1] = 128;
        ext[4..8].copy_from_slice(&42u32.to_be_bytes());
        ext[8..12].copy_from_slice(&[203, 0, 113, 7]);
        assert_eq!(
            parse_external_address_response(&ext).unwrap(),
            (42, Ipv4Addr::new(203, 0, 113, 7))
        );
        ext[3] = 2;
        assert_eq!(
            parse_external_address_response(&ext),
            Err(NatPmpError::Refused(2))
        );
        assert!(parse_external_address_response(&ext[..11]).is_err());

        let mut map = [0u8; 16];
        map[1] = 129;
        map[4..8].copy_from_slice(&7u32.to_be_bytes());
        map[8..10].copy_from_slice(&6881u16.to_be_bytes());
        map[10..12].copy_from_slice(&40000u16.to_be_bytes());
        map[12..16].copy_from_slice(&1800u32.to_be_bytes());
        assert_eq!(parse_map_response(&map, 6881).unwrap(), (7, 40000, 1800));
        assert!(parse_map_response(&map, 6882).is_err());
        map[1] = 128;
        assert!(parse_map_response(&map, 6881).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_route_picks_lowest_metric_default() {
        let table = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
eth0\t00000000\t0101A8C0\t0003\t0\t0\t200\t00000000\t0\t0\t0
eth1\t00000000\t0B01A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
eth1\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
";
        assert_eq!(
            parse_proc_route_gateway(table),
            Some(Ipv4Addr::new(192, 168, 1, 11))
        );
        assert_eq!(parse_proc_route_gateway("Iface\tDestination\n"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn netstat_default_parses_gateway() {
        let table = "\
Routing tables

Internet:
Destination        Gateway            Flags        Netif Expire
default            192.168.1.1        UGScg          en0
127                127.0.0.1          UCS            lo0
";
        assert_eq!(
            parse_netstat_default(table),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }
}
