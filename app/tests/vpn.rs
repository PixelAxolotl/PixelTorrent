use pixeltorrent::peersession::SessionConfig;
use pixeltorrent::vpn::{
    configure_session, current_ipv4, looks_like_vpn, poll_once, resolve, spawn_monitor_with,
    validate_adapter_name, Adapter, Resolution, VpnEvent, VpnGuard, REJECTED_RETRY_POLLS,
};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn ad(name: &str, index: u32, up: bool) -> Adapter {
    Adapter {
        name: name.to_owned(),
        up,
        index,
        addrs: if up {
            vec!["10.0.0.2".parse::<IpAddr>().unwrap()]
        } else {
            Vec::new()
        },
        vpn_like: looks_like_vpn(name),
    }
}

fn found(name: &str, index: u32) -> Resolution {
    Resolution::Found(ad(name, index, true))
}

#[test]
fn vpn_names_are_recognised() {
    for yes in [
        "tun0",
        "tap0",
        "wg0",
        "wg-mullvad",
        "utun3",
        "ppp0",
        "ProtonVPN",
        "proton0",
        "Mullvad VPN",
        "NordLynx",
        "Surfshark WireGuard",
        "ExpressVPN TAP Adapter",
        "TAP-Windows Adapter V9",
        "ipvanish",
        "Windscribe",
        "CyberGhost",
        "OpenVPN Data Channel Offload",
        "pia0",
        "WireGuard Tunnel",
    ] {
        assert!(looks_like_vpn(yes), "{yes}");
    }
    for no in [
        "eth0",
        "wlan0",
        "Wi-Fi",
        "Ethernet",
        "en0",
        "docker0",
        "br-1a2b",
        "lo",
        "tailscale0",
        "Tailscale",
        "ZeroTier One [abc]",
        "Pianta LAN",
        "vEthernet (WSL)",
        "tunnel-less",
        "",
    ] {
        assert!(!looks_like_vpn(no), "{no}");
    }
}

#[test]
fn auto_picks_the_first_up_vpn_by_name() {
    let list = vec![
        ad("eth0", 2, true),
        ad("wg1", 9, true),
        ad("WG0", 8, true),
        ad("tun0", 5, false),
    ];
    // tun0 is down, "WG0" < "wg1" ignoring case.
    assert_eq!(resolve("  ", &list), found_of(&list[2]));
    assert_eq!(
        resolve("", &[ad("eth0", 2, true), ad("tun0", 3, false)]),
        Resolution::NoneFound
    );
    assert_eq!(resolve("", &[]), Resolution::NoneFound);
}

fn found_of(a: &Adapter) -> Resolution {
    Resolution::Found(a.clone())
}

#[test]
fn explicit_names_match_case_insensitively() {
    let list = vec![
        ad("eth0", 2, true),
        ad("ProtonVPN", 4, true),
        ad("tun0", 5, false),
    ];
    assert_eq!(resolve("protonvpn", &list), found_of(&list[1]));
    assert_eq!(resolve(" PROTONVPN ", &list), found_of(&list[1]));
    // Named adapters need not look like a VPN.
    assert_eq!(resolve("ETH0", &list), found_of(&list[0]));
    assert_eq!(resolve("tun0", &list), Resolution::Down("tun0".to_owned()));
    assert_eq!(resolve("gone", &list), Resolution::Down("gone".to_owned()));
}

#[test]
fn adapter_name_validation() {
    assert!(validate_adapter_name("").is_ok());
    assert!(validate_adapter_name("Wi-Fi 2").is_ok());
    assert!(validate_adapter_name("a\nb").is_err());
    assert!(validate_adapter_name(&"x".repeat(300)).is_err());
}

fn down() -> Resolution {
    Resolution::Down("wg0".to_owned())
}

#[test]
fn open_guard_stays_quiet_while_the_adapter_is_there() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    assert!(g.is_open());
    for _ in 0..5 {
        assert!(g.observe(&found("wg0", 7)).is_empty());
    }
    assert!(g.is_open());
}

#[test]
fn drop_needs_two_observations_and_one_good_one_resets() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    assert!(g.observe(&down()).is_empty());
    assert!(g.is_open());
    assert!(g.observe(&found("wg0", 7)).is_empty(), "flap");
    assert!(g.observe(&Resolution::NoneFound).is_empty());
    assert_eq!(g.observe(&down()), vec![VpnEvent::Dropped]);
    assert!(!g.is_open());
    // No repeat events while it stays down.
    assert!(g.observe(&down()).is_empty());
    assert!(g.observe(&Resolution::NoneFound).is_empty());
}

#[test]
fn restore_same_interface_after_debounce() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true)).restart_on_return(false);
    g.observe(&down());
    assert_eq!(g.observe(&down()), vec![VpnEvent::Dropped]);
    assert!(g.observe(&found("wg0", 7)).is_empty());
    assert!(!g.is_open());
    // A miss in between restarts the count.
    assert!(g.observe(&down()).is_empty());
    assert!(g.observe(&found("wg0", 7)).is_empty());
    assert_eq!(
        g.observe(&found("wg0", 7)),
        vec![VpnEvent::Restored {
            same_interface: true
        }]
    );
    assert!(g.is_open());
    assert!(!g.needs_restart());
}

#[test]
fn restore_on_a_new_interface_needs_a_restart() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    g.observe(&down());
    g.observe(&down());
    assert!(g.observe(&found("wg0", 11)).is_empty());
    assert_eq!(
        g.observe(&found("wg0", 11)),
        vec![VpnEvent::Restored {
            same_interface: false
        }]
    );
    assert!(
        !g.is_open(),
        "stays closed: the session is bound to the old index"
    );
    assert!(g.needs_restart());
    // Terminal: nothing more is reported.
    assert!(g.observe(&down()).is_empty());
    assert!(g.observe(&down()).is_empty());
    assert!(!g.is_open());
}

#[test]
fn candidate_must_be_stable_to_count() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    g.observe(&down());
    g.observe(&down());
    assert!(g.observe(&found("wg0", 7)).is_empty());
    // A different adapter in between does not extend the streak.
    assert!(g.observe(&found("tun0", 9)).is_empty());
    assert!(g.observe(&found("wg0", 7)).is_empty());
    assert!(!g.is_open());
}

#[test]
fn replaced_interface_while_open_counts_as_a_drop() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    assert!(g.observe(&found("wg0", 8)).is_empty());
    assert_eq!(g.observe(&found("wg0", 8)), vec![VpnEvent::Dropped]);
    g.observe(&found("wg0", 8));
    assert_eq!(
        g.observe(&found("wg0", 8)),
        vec![VpnEvent::Restored {
            same_interface: false
        }]
    );
}

#[test]
fn offline_start_waits_then_asks_for_a_restart() {
    let mut g = VpnGuard::new();
    assert!(!g.is_open());
    assert_eq!(g.observe(&Resolution::NoneFound), vec![VpnEvent::Waiting]);
    assert!(
        g.observe(&Resolution::NoneFound).is_empty(),
        "Waiting only once"
    );
    assert!(g.observe(&found("wg0", 7)).is_empty());
    assert_eq!(
        g.observe(&found("wg0", 7)),
        vec![VpnEvent::Restored {
            same_interface: false
        }]
    );
    assert!(!g.is_open());
    assert!(g.needs_restart());
}

#[test]
fn offline_start_with_adapter_present_at_first_poll() {
    let mut g = VpnGuard::new();
    assert!(g.observe(&found("wg0", 7)).is_empty());
    assert_eq!(
        g.observe(&found("wg0", 7)),
        vec![VpnEvent::Restored {
            same_interface: false
        }]
    );
}

#[test]
fn configure_session_binds_or_goes_offline() {
    let mut config = SessionConfig::default();
    let guard = configure_session(&mut config, &found("wg0", 7));
    assert_eq!(config.bind_device.as_deref(), Some("wg0"));
    assert!(!config.offline);
    assert!(guard.is_open());

    for res in [Resolution::NoneFound, down()] {
        let mut config = SessionConfig::default();
        let guard = configure_session(&mut config, &res);
        assert_eq!(config.bind_device, None);
        assert!(config.offline);
        assert!(!guard.is_open());
    }
}

#[test]
fn poll_once_sets_the_gate_and_reports() {
    let gate = AtomicBool::new(true);
    let mut guard = VpnGuard::bound(&ad("wg0", 7, true)).restart_on_return(false);
    let mut seen: Vec<VpnEvent> = Vec::new();
    let mut cb = |e: &[VpnEvent]| seen.extend_from_slice(e);
    let gone = vec![ad("eth0", 2, true)];
    let back = vec![ad("eth0", 2, true), ad("wg0", 7, true)];
    poll_once("", &mut guard, &gate, &gone, &mut cb);
    assert!(gate.load(Ordering::SeqCst));
    poll_once("", &mut guard, &gate, &gone, &mut cb);
    assert!(!gate.load(Ordering::SeqCst));
    poll_once("", &mut guard, &gate, &back, &mut cb);
    poll_once("", &mut guard, &gate, &back, &mut cb);
    assert!(gate.load(Ordering::SeqCst));
    assert_eq!(
        seen,
        vec![
            VpnEvent::Dropped,
            VpnEvent::Restored {
                same_interface: true
            }
        ]
    );
}

#[test]
fn auto_mode_keeps_the_bound_adapter_when_another_vpn_appears() {
    let gate = AtomicBool::new(true);
    let mut guard = VpnGuard::bound(&ad("wg5", 7, true));
    let mut count = 0;
    let mut cb = |e: &[VpnEvent]| count += e.len();
    let list = vec![ad("tun0", 3, true), ad("wg5", 7, true)];
    for _ in 0..4 {
        poll_once("", &mut guard, &gate, &list, &mut cb);
    }
    assert_eq!(count, 0);
    assert!(gate.load(Ordering::SeqCst));
}

#[test]
fn monitor_thread_follows_an_injected_source() {
    let gate = Arc::new(AtomicBool::new(true));
    let present = Arc::new(AtomicBool::new(true));
    let events = Arc::new(Mutex::new(Vec::new()));
    let source_present = present.clone();
    let sink = events.clone();
    let monitor = spawn_monitor_with(
        "wg0".to_owned(),
        VpnGuard::bound(&ad("wg0", 7, true)).restart_on_return(false),
        gate.clone(),
        Duration::from_millis(5),
        move || {
            if source_present.load(Ordering::SeqCst) {
                vec![ad("wg0", 7, true)]
            } else {
                Vec::new()
            }
        },
        move |e| sink.lock().unwrap().extend_from_slice(e),
    )
    .unwrap();
    let wait = |want: bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while gate.load(Ordering::SeqCst) != want && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(gate.load(Ordering::SeqCst), want);
    };
    present.store(false, Ordering::SeqCst);
    wait(false);
    present.store(true, Ordering::SeqCst);
    wait(true);
    drop(monitor);
    let got = events.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            VpnEvent::Dropped,
            VpnEvent::Restored {
                same_interface: true
            }
        ]
    );
}

#[test]
fn restart_on_return_restarts_even_on_the_same_connection() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true)).restart_on_return(true);
    g.observe(&down());
    g.observe(&down());
    g.observe(&found("wg0", 7));
    assert_eq!(
        g.observe(&found("wg0", 7)),
        vec![VpnEvent::Restored {
            same_interface: false
        }]
    );
    assert!(!g.is_open());
    assert!(g.needs_restart());
}

#[test]
fn the_default_follows_the_os() {
    let mut g = VpnGuard::bound(&ad("wg0", 7, true));
    g.observe(&down());
    g.observe(&down());
    g.observe(&found("wg0", 7));
    g.observe(&found("wg0", 7));
    assert_eq!(g.needs_restart(), cfg!(windows));
    assert_eq!(g.is_open(), !cfg!(windows));
}

#[test]
fn an_unusable_adapter_is_tried_again_after_it_went_away() {
    let adapter = ad("wg0", 7, true);
    let mut g = VpnGuard::unusable(&adapter);
    for _ in 0..3 {
        g.observe(&found("wg0", 7));
    }
    assert!(!g.needs_restart());
    g.observe(&down());
    g.observe(&found("wg0", 7));
    g.observe(&found("wg0", 7));
    assert!(g.needs_restart());
}

#[test]
fn an_unusable_adapter_is_tried_again_after_a_delay() {
    let mut g = VpnGuard::unusable(&ad("wg0", 7, true));
    for _ in 0..REJECTED_RETRY_POLLS {
        g.observe(&found("wg0", 7));
    }
    assert!(!g.needs_restart(), "one good observation is not enough");
    g.observe(&found("wg0", 7));
    assert!(g.needs_restart());
}

#[test]
fn the_binding_check_uses_the_address_the_adapter_has_now() {
    let now = [ad("wg0", 7, true)];
    assert_eq!(
        current_ipv4("wg0", &now),
        Ok(std::net::Ipv4Addr::new(10, 0, 0, 2))
    );
    assert!(current_ipv4("wg0", &[ad("wg0", 7, false)]).is_err());
    assert!(current_ipv4("wg0", &[]).is_err());
}
