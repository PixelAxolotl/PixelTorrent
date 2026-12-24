//! "Only download while my VPN is connected" (kill switch).
//!
//! This module decides; it sends no traffic. The pieces:
//!
//! * [`list_adapters`] / [`resolve`]: which network adapter the user means.
//! * [`VpnGuard`]: a pure state machine over successive [`Resolution`]s that
//!   says when traffic must stop and when it may go on.
//! * [`spawn_monitor`]: a small thread that polls the adapters every 3 s,
//!   feeds the guard, flips a shared gate and reports events.
//!
//! Sockets are bound to the adapter by interface when the librqbit session is
//! created (`SessionConfig::bind_device`), and the app's HTTP clients bind to
//! the adapter when they are built ([`crate::rss::AppHttp`]). Neither can be rebuilt live, so when
//! the VPN comes back on a different interface or address the app must
//! restart (`Restored { same_interface: false }`).
//!
//! Known gap: name lookups (DNS) for RSS feeds and other app HTTP go through
//! the system resolver and cannot be bound to the adapter. The feed gate
//! (`RealHttp::set_network_gate`) stops them while the VPN is down, but a
//! lookup made while it is up may still be answered by a non-VPN resolver.

use crate::engine::{Backend, Engine};
use crate::peersession::SessionConfig;
use crate::rss::HttpBinding;
use crate::store::Store;
use librqbit_dualstack_sockets::{BindDevice, BindOpts, UdpSocket};
use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How often the monitor looks at the adapters.
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Consecutive observations needed before the guard reports a change
/// (debounce: a flapping adapter or one slow poll does not pause everything).
/// At the default 3 s poll that is about 6 s from the real change.
const CONFIRMATIONS: u32 = 2;

/// Polls (5 minutes at the default interval) after which an adapter that
/// could not be bound is tried again: the failure may have been temporary.
pub const REJECTED_RETRY_POLLS: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    /// Name as the OS gives it to `bind_device_name`: the interface name on
    /// Linux and macOS, the friendly name ("Wi-Fi", "ProtonVPN") on Windows
    /// (the `network-interface` crate reads `FriendlyName` there).
    pub name: String,
    /// Has at least one usable address (not loopback, not link-local). The
    /// crate gives no operational status, so this is what "connected" means.
    pub up: bool,
    pub index: u32,
    pub addrs: Vec<IpAddr>,
    /// The name looks like a VPN adapter ([`looks_like_vpn`]).
    pub vpn_like: bool,
}

impl Adapter {
    /// First usable address of the family, for binding an HTTP client.
    pub fn local_addr(&self, ipv6: bool) -> Option<IpAddr> {
        self.addrs
            .iter()
            .copied()
            .find(|a| a.is_ipv6() == ipv6 && usable(a))
    }
}

/// Not loopback, unspecified or link-local.
fn usable(ip: &IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
    }
}

/// Adapters of this machine, loopback skipped, one entry per name (the OS
/// lists an adapter once per address family). Empty if the OS call fails.
pub fn list_adapters() -> Vec<Adapter> {
    match NetworkInterface::show() {
        Ok(list) => adapters_from(list),
        Err(e) => {
            log::warn!("vpn: cannot list network adapters: {e}");
            Vec::new()
        }
    }
}

fn adapters_from(list: Vec<NetworkInterface>) -> Vec<Adapter> {
    let mut out: Vec<Adapter> = Vec::new();
    for nic in list {
        let addrs: Vec<IpAddr> = nic.addr.iter().map(|a: &Addr| a.ip()).collect();
        if nic.internal || (!addrs.is_empty() && addrs.iter().all(IpAddr::is_loopback)) {
            continue;
        }
        match out.iter_mut().find(|a| a.name == nic.name) {
            Some(existing) => {
                existing.addrs.extend(addrs);
                existing.up = existing.addrs.iter().any(usable);
            }
            None => out.push(Adapter {
                up: addrs.iter().any(usable),
                vpn_like: looks_like_vpn(&nic.name),
                name: nic.name,
                index: nic.index,
                addrs,
            }),
        }
    }
    out
}

/// Word-like name parts that mean a VPN when they are the whole word (digits
/// at the end are ignored: `tun0`, `wg1`, `utun3`).
const VPN_WORDS: &[&str] = &["tun", "utun", "tap", "wg", "ppp", "pia"];
/// Distinctive names that count anywhere in the adapter name.
const VPN_PARTS: &[&str] = &[
    "vpn",
    "wireguard",
    "proton",
    "mullvad",
    "nord",
    "surfshark",
    "ipvanish",
    "windscribe",
    "cyberghost",
    "privateinternetaccess",
];
/// Overlay networks that are not download VPNs (they only reach your own
/// devices), so never auto-picked.
const NOT_DOWNLOAD_VPN: &[&str] = &["tailscale", "zerotier"];

/// Heuristic: does this adapter name look like a VPN? Case-insensitive.
/// Tailscale and ZeroTier are excluded on purpose. Only used by Auto-detect;
/// an adapter picked by name never goes through it.
pub fn looks_like_vpn(name: &str) -> bool {
    let lower = name.to_lowercase();
    if NOT_DOWNLOAD_VPN.iter().any(|n| lower.contains(n)) {
        return false;
    }
    if VPN_PARTS.iter().any(|p| lower.contains(p)) {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()))
        .any(|w| VPN_WORDS.contains(&w))
}

/// Reject adapter names that can never be real (empty means auto-detect).
pub fn validate_adapter_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.chars().count() > 256 || name.chars().any(char::is_control) {
        return Err("is not a valid adapter name".to_owned());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The adapter exists and has an address.
    Found(Adapter),
    /// A named adapter is missing or has no address (the name asked for).
    Down(String),
    /// Auto-detect found no connected VPN-like adapter.
    NoneFound,
}

/// Pick the adapter for the setting. Empty setting = auto-detect: the up,
/// VPN-like adapters, first by name (case-insensitive, then exact) wins.
/// A name matches case-insensitively and is `Down` if it is absent or has no
/// address.
pub fn resolve(setting: &str, adapters: &[Adapter]) -> Resolution {
    let setting = setting.trim();
    if setting.is_empty() {
        return adapters
            .iter()
            .filter(|a| a.up && a.vpn_like)
            .min_by_key(|a| (a.name.to_lowercase(), a.name.clone()))
            .map_or(Resolution::NoneFound, |a| Resolution::Found(a.clone()));
    }
    let wanted = setting.to_lowercase();
    match adapters.iter().find(|a| a.name.to_lowercase() == wanted) {
        Some(a) if a.up => Resolution::Found(a.clone()),
        Some(a) => Resolution::Down(a.name.clone()),
        None => Resolution::Down(setting.to_owned()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VpnEvent {
    /// The adapter went away (confirmed twice): pause everything.
    Dropped,
    /// The adapter is back. With `same_interface` the existing sockets work
    /// again and traffic may resume; otherwise (new index or address, the
    /// session started without a network, or any return on Windows) the app
    /// must restart to rebind.
    Restored { same_interface: bool },
    /// The kill switch is on but the adapter was not there at startup (the
    /// session runs offline).
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// Session bound and traffic allowed.
    Open,
    /// Bound adapter gone; waiting for it to return.
    Dropped,
    /// Started without an adapter; waiting for one.
    Offline,
    /// Came back on something the session is not bound to: closed until
    /// restart. No further events.
    NeedsRestart,
}

/// What the sockets are tied to: the interface, and the IPv4 address the
/// HTTP client is bound to. A change of either needs a restart.
type Identity = (u32, String, Option<IpAddr>);

fn identity(a: &Adapter) -> Identity {
    (a.index, a.name.clone(), a.local_addr(false))
}

/// State machine for the kill switch. Pure: no threads, no clock, no OS.
/// Feed it one [`Resolution`] per poll. A change is only reported after
/// [`CONFIRMATIONS`] consecutive observations (debounce), except `Waiting`,
/// which is reported at the first observation of an absent adapter.
#[derive(Debug, Clone)]
pub struct VpnGuard {
    bound: Option<Identity>,
    phase: Phase,
    /// Consecutive observations that disagree with the phase's expectation.
    streak: u32,
    /// What the streak of "present" observations is made of.
    candidate: Option<Identity>,
    waiting_sent: bool,
    /// An adapter the session could not be bound to: counts as absent, so
    /// the app does not restart for it until it changes, goes away or
    /// [`REJECTED_RETRY_POLLS`] have passed.
    rejected: Option<Identity>,
    rejected_polls: u32,
    /// Every return after a drop needs a restart (Windows).
    restart_on_return: bool,
}

impl VpnGuard {
    /// The session started with no adapter (it is offline).
    pub fn new() -> Self {
        Self {
            bound: None,
            phase: Phase::Offline,
            streak: 0,
            candidate: None,
            waiting_sent: false,
            rejected: None,
            rejected_polls: 0,
            // Sockets bound to a removed address can be dead for good there
            // (DHT and uTP stop on a receive error), even if the same
            // interface and address come back.
            restart_on_return: cfg!(windows),
        }
    }

    /// Override whether any return after a drop needs a restart (the default
    /// follows the OS).
    pub fn restart_on_return(mut self, yes: bool) -> Self {
        self.restart_on_return = yes;
        self
    }

    /// The session is offline because binding to `adapter` failed.
    pub fn unusable(adapter: &Adapter) -> Self {
        Self {
            rejected: Some(identity(adapter)),
            ..Self::new()
        }
    }

    /// The session was bound to `adapter`; traffic is allowed.
    pub fn bound(adapter: &Adapter) -> Self {
        Self {
            bound: Some(identity(adapter)),
            phase: Phase::Open,
            ..Self::new()
        }
    }

    /// May traffic flow?
    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The session cannot use the adapter that is there; restart the app.
    pub fn needs_restart(&self) -> bool {
        self.phase == Phase::NeedsRestart
    }

    /// Name of the adapter the session is bound to, if any.
    pub fn bound_name(&self) -> Option<&str> {
        self.bound.as_ref().map(|(_, n, _)| n.as_str())
    }

    fn present(res: &Resolution) -> Option<Identity> {
        match res {
            Resolution::Found(a) => Some(identity(a)),
            _ => None,
        }
    }

    pub fn observe(&mut self, res: &Resolution) -> Vec<VpnEvent> {
        let present = Self::present(res);
        if present.is_none() {
            self.rejected = None;
        } else if present == self.rejected {
            self.rejected_polls += 1;
            if self.rejected_polls >= REJECTED_RETRY_POLLS {
                self.rejected = None;
            }
        }
        let seen = present.filter(|now| self.rejected.as_ref() != Some(now));
        let mut events = Vec::new();
        match self.phase {
            Phase::Open => {
                // The bound adapter counts as there only if it is the very
                // same interface (a re-created one has a new index).
                if seen == self.bound {
                    self.streak = 0;
                } else {
                    self.streak += 1;
                    if self.streak >= CONFIRMATIONS {
                        self.phase = Phase::Dropped;
                        self.streak = 0;
                        self.candidate = None;
                        events.push(VpnEvent::Dropped);
                    }
                }
            }
            Phase::Dropped | Phase::Offline => {
                if self.phase == Phase::Offline && seen.is_none() && !self.waiting_sent {
                    self.waiting_sent = true;
                    events.push(VpnEvent::Waiting);
                }
                match seen {
                    None => {
                        self.streak = 0;
                        self.candidate = None;
                    }
                    Some(now) => {
                        // Count only the same adapter in a row.
                        if self.candidate.as_ref() == Some(&now) {
                            self.streak += 1;
                        } else {
                            self.candidate = Some(now.clone());
                            self.streak = 1;
                        }
                        if self.streak >= CONFIRMATIONS {
                            let same = !self.restart_on_return
                                && self.phase == Phase::Dropped
                                && self.bound.as_ref() == Some(&now);
                            self.streak = 0;
                            self.candidate = None;
                            self.phase = if same {
                                Phase::Open
                            } else {
                                Phase::NeedsRestart
                            };
                            events.push(VpnEvent::Restored {
                                same_interface: same,
                            });
                        }
                    }
                }
            }
            Phase::NeedsRestart => {}
        }
        events
    }
}

impl Default for VpnGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// Startup glue: bind the session to the resolved adapter and return the
/// guard, or (adapter not there) make the session offline.
pub fn configure_session(config: &mut SessionConfig, res: &Resolution) -> VpnGuard {
    match res {
        Resolution::Found(adapter) => {
            config.bind_device = Some(adapter.name.clone());
            config.offline = false;
            no_router_mapping(config);
            VpnGuard::bound(adapter)
        }
        Resolution::Down(_) | Resolution::NoneFound => {
            config.bind_device = None;
            config.offline = true;
            no_router_mapping(config);
            VpnGuard::new()
        }
    }
}

/// UPnP and NAT-PMP talk to the home router, not to the VPN.
fn no_router_mapping(config: &mut SessionConfig) {
    config.upnp = false;
    config.natpmp = false;
}

/// The IPv4 address `name` has in `adapters`, for [`check_binding`].
pub fn current_ipv4(name: &str, adapters: &[Adapter]) -> Result<Ipv4Addr, String> {
    adapters
        .iter()
        .find(|a| a.name == name)
        .and_then(|a| match a.local_addr(false) {
            Some(IpAddr::V4(ip)) => Some(ip),
            _ => None,
        })
        .ok_or_else(|| format!("no IPv4 address on {name}"))
}

/// Can sockets be bound to `adapter`? Tried on a throwaway socket, so that a
/// session that fails for another reason (a port in use) is not taken for VPN
/// trouble. Windows binds to the adapter's address, so the adapter is looked
/// up again and the socket bound to the address it has now; elsewhere the
/// loopback address does.
pub fn check_binding(adapter: &Adapter) -> Result<(), String> {
    let addr = if cfg!(windows) {
        current_ipv4(&adapter.name, &list_adapters())?
    } else {
        Ipv4Addr::LOCALHOST
    };
    let device = BindDevice::new_from_name(&adapter.name).map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let _inside = rt.enter();
    let opts = BindOpts {
        device: Some(&device),
        ..Default::default()
    };
    UdpSocket::bind_udp((addr, 0).into(), opts)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Start the session under the kill switch. If `check` says the adapter
/// cannot be bound, start offline instead: never an unbound networked
/// session. Any other start failure is returned, as without the kill switch.
/// Returns the session, its guard and a message for the user about the
/// fallback.
pub fn start_session<T>(
    mut config: SessionConfig,
    res: &Resolution,
    check: impl Fn(&Adapter) -> Result<(), String>,
    mut start: impl FnMut(SessionConfig) -> Result<T, String>,
) -> Result<(T, VpnGuard, Option<String>), String> {
    let guard = configure_session(&mut config, res);
    let mut failed = None;
    if let Resolution::Found(adapter) = res {
        match check(adapter) {
            Ok(()) => match start(config.clone()) {
                Ok(session) => return Ok((session, guard, None)),
                // The adapter may have gone while the session started.
                Err(e) => failed = Some((adapter, check(adapter).err().ok_or(e)?)),
            },
            Err(e) => failed = Some((adapter, e)),
        }
    }
    let Some((adapter, why)) = failed else {
        return start(config).map(|session| (session, guard, None));
    };
    config.bind_device = None;
    config.offline = true;
    let session = start(config)?;
    let problem = format!(
        "Cannot use the VPN connection ({why}). Nothing is downloaded until \
         PixelTorrent can use it."
    );
    Ok((session, VpnGuard::unusable(adapter), Some(problem)))
}

/// What the app's HTTP client binds to. None for a proxy on this computer,
/// which cannot be reached through the VPN.
pub fn http_binding(res: &Resolution, proxy_url: Option<&str>) -> Option<HttpBinding> {
    let loopback_proxy = proxy_url
        .and_then(|u| url::Url::parse(u).ok())
        .is_some_and(|u| match u.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(d)) => {
                d.eq_ignore_ascii_case("localhost")
                    || d.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            }
            None => false,
        });
    match res {
        Resolution::Found(a) if !loopback_proxy => Some(HttpBinding {
            interface: a.name.clone(),
            addr: a.local_addr(false).or(a.local_addr(true))?,
        }),
        _ => None,
    }
}

/// Entries of the "VPN connection" list as `(label, stored name)`:
/// Auto-detect first, then VPN-looking adapters, then the rest. A saved name
/// that is not connected stays selectable.
pub fn adapter_choices(saved: &str, adapters: &[Adapter]) -> Vec<(String, String)> {
    let saved = saved.trim();
    let mut sorted: Vec<&Adapter> = adapters.iter().collect();
    sorted.sort_by_key(|a| (!a.vpn_like, a.name.to_lowercase()));
    let mut out = vec![("Auto-detect VPN".to_owned(), String::new())];
    for a in sorted {
        let label = if a.up {
            a.name.clone()
        } else {
            format!("{} (not connected)", a.name)
        };
        out.push((label, a.name.clone()));
    }
    if !saved.is_empty() && choice_index(saved, &out).is_none() {
        out.push((format!("{saved} (not connected)"), saved.to_owned()));
    }
    out
}

/// Where `saved` is in [`adapter_choices`] (case-insensitive, like [`resolve`]).
pub fn choice_index(saved: &str, choices: &[(String, String)]) -> Option<usize> {
    let wanted = saved.trim().to_lowercase();
    choices.iter().position(|(_, v)| v.to_lowercase() == wanted)
}

/// Most automatic restarts within [`RESTART_WINDOW_SECS`].
pub const MAX_RESTARTS: usize = 3;
pub const RESTART_WINDOW_SECS: u64 = 600;

/// Record an automatic restart at `now`, unless there were already
/// [`MAX_RESTARTS`] lately. False also when it cannot be recorded, so a
/// broken disk cannot cause a restart loop.
pub fn record_restart(store: &Store, now: u64) -> bool {
    let mut times = store.load_vpn_restarts();
    times.retain(|t| now.saturating_sub(*t) < RESTART_WINDOW_SECS);
    if times.len() >= MAX_RESTARTS {
        return false;
    }
    times.push(now);
    match store.save_vpn_restarts(&times) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("vpn: cannot record the restart: {e}");
            false
        }
    }
}

/// The restart the monitor asked for. It stays pending while the restart
/// limit is reached and is tried again until it is allowed.
#[derive(Debug, Default)]
pub struct PendingRestart {
    pending: AtomicBool,
    told: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStep {
    Wait,
    Restart,
    /// The limit is reached: ask the user (reported once).
    TellUser,
}

impl PendingRestart {
    pub fn request(&self) {
        self.pending.store(true, Ordering::SeqCst);
    }

    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// Call when nothing stands in the way of a restart.
    pub fn step(&self, store: &Store, now: u64) -> RestartStep {
        if !self.is_pending() {
            RestartStep::Wait
        } else if record_restart(store, now) {
            self.pending.store(false, Ordering::SeqCst);
            RestartStep::Restart
        } else if !self.told.swap(true, Ordering::SeqCst) {
            RestartStep::TellUser
        } else {
            RestartStep::Wait
        }
    }
}

/// What the app has to do after [`apply_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Paused,
    Resumed,
    Waiting,
    /// The sockets are tied to a connection that is gone: restart.
    Restart,
}

/// Pause or resume the downloads for one event of the monitor.
pub fn apply_event<B: Backend>(engine: &mut Engine<B>, event: &VpnEvent) -> Action {
    match event {
        VpnEvent::Dropped => {
            engine.pause_for_vpn();
            Action::Paused
        }
        VpnEvent::Restored {
            same_interface: true,
        } => {
            engine.resume_after_vpn();
            Action::Resumed
        }
        VpnEvent::Restored {
            same_interface: false,
        } => Action::Restart,
        VpnEvent::Waiting => Action::Waiting,
    }
}

impl Action {
    /// The status line and notification text.
    pub fn message(self) -> &'static str {
        match self {
            Action::Paused => "VPN disconnected, downloads paused",
            Action::Resumed => "VPN is back, downloads resumed",
            Action::Waiting => "Waiting for your VPN",
            Action::Restart => "VPN is back, restarting PixelTorrent to use it",
        }
    }
}

/// One poll: resolve, step the guard, set the gate, report events. In auto
/// mode a bound adapter that is still there is kept, so a second VPN that
/// sorts earlier does not look like a change.
pub fn poll_once(
    setting: &str,
    guard: &mut VpnGuard,
    gate: &AtomicBool,
    adapters: &[Adapter],
    on_events: &mut dyn FnMut(&[VpnEvent]),
) {
    let effective = if setting.trim().is_empty() {
        guard.bound_name().unwrap_or("")
    } else {
        setting
    };
    let mut res = resolve(effective, adapters);
    if matches!(res, Resolution::Down(_)) && setting.trim().is_empty() {
        // The bound adapter is gone: auto-detect may find a replacement.
        res = resolve("", adapters);
    }
    let events = guard.observe(&res);
    gate.store(guard.is_open(), Ordering::SeqCst);
    if !events.is_empty() {
        on_events(&events);
    }
}

/// Handle to the polling thread; dropping it stops the thread.
pub struct Monitor {
    stop: Arc<AtomicBool>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Poll the real adapters every [`POLL_INTERVAL`]. `gate` is kept equal to
/// `guard.is_open()` (set it open before if the guard starts open). Events
/// reach `on_events` on the monitor thread, after the gate is updated.
pub fn spawn_monitor(
    setting: String,
    guard: VpnGuard,
    gate: Arc<AtomicBool>,
    on_events: impl FnMut(&[VpnEvent]) + Send + 'static,
) -> std::io::Result<Monitor> {
    spawn_monitor_with(
        setting,
        guard,
        gate,
        POLL_INTERVAL,
        list_adapters,
        on_events,
    )
}

/// [`spawn_monitor`] with an injectable adapter source and interval.
pub fn spawn_monitor_with(
    setting: String,
    mut guard: VpnGuard,
    gate: Arc<AtomicBool>,
    interval: Duration,
    mut source: impl FnMut() -> Vec<Adapter> + Send + 'static,
    mut on_events: impl FnMut(&[VpnEvent]) + Send + 'static,
) -> std::io::Result<Monitor> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    gate.store(guard.is_open(), Ordering::SeqCst);
    std::thread::Builder::new()
        .name("vpn-monitor".to_owned())
        .spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                let adapters = source();
                poll_once(&setting, &mut guard, &gate, &adapters, &mut on_events);
                // Sleep in short slices so dropping the Monitor is prompt.
                let mut left = interval;
                while !left.is_zero() && !flag.load(Ordering::SeqCst) {
                    let step = left.min(Duration::from_millis(50));
                    std::thread::sleep(step);
                    left -= step;
                }
            }
        })?;
    Ok(Monitor { stop })
}

#[cfg(test)]
mod tests {
    use super::*;
    use network_interface::NetworkInterface;
    use std::net::Ipv6Addr;

    #[test]
    fn adapters_merge_families_and_skip_loopback() {
        let list = vec![
            NetworkInterface::new_afinet("lo", Ipv4Addr::LOCALHOST, None, None, 1, true),
            NetworkInterface::new_afinet("wg0", Ipv4Addr::new(10, 2, 0, 2), None, None, 7, false),
            NetworkInterface::new_afinet6(
                "wg0",
                "fe80::1".parse::<Ipv6Addr>().unwrap(),
                None,
                None,
                7,
                false,
            ),
            NetworkInterface::new_afinet6(
                "eth1",
                "fe80::2".parse::<Ipv6Addr>().unwrap(),
                None,
                None,
                3,
                false,
            ),
            NetworkInterface::new_afinet(
                "eth2",
                Ipv4Addr::new(169, 254, 3, 4),
                None,
                None,
                4,
                false,
            ),
        ];
        let adapters = adapters_from(list);
        let names: Vec<&str> = adapters.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["wg0", "eth1", "eth2"]);
        assert!(adapters[0].up && adapters[0].vpn_like);
        assert_eq!(adapters[0].addrs.len(), 2);
        assert_eq!(
            adapters[0].local_addr(false),
            Some(Ipv4Addr::new(10, 2, 0, 2).into())
        );
        assert_eq!(adapters[0].local_addr(true), None);
        assert!(!adapters[1].up, "link-local only is not connected");
        assert!(!adapters[2].up);
    }

    #[test]
    fn list_adapters_does_not_report_loopback() {
        assert!(list_adapters()
            .iter()
            .all(|a| a.addrs.is_empty() || !a.addrs.iter().all(IpAddr::is_loopback)));
    }
}
