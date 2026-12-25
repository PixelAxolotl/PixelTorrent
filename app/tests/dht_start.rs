//! Trouble with the DHT never keeps the app from starting. No test here needs
//! the network: the session only opens its sockets.

mod common;

use common::fresh_dir;
use pixeltorrent::peersession::{own_dht_file, udp_free, PeerSession, SessionConfig};
use std::path::PathBuf;

fn config(dht_file: PathBuf) -> SessionConfig {
    SessionConfig {
        lsd_enabled: false,
        disable_trackers: true,
        dht_file: Some(dht_file),
        // Nobody answers there, and nothing leaves this machine.
        dht_bootstrap: Some(vec!["127.0.0.1:1".to_owned()]),
        ..SessionConfig::default()
    }
}

fn saved_dht(port: u16) -> String {
    let (first, last) = ("0".repeat(40), "f".repeat(40));
    serde_json::json!({
        "addr": format!("[::]:{port}"),
        "table": {
            "id": first,
            "size": 0,
            "buckets": {
                "data": [{
                    "bits": 160,
                    "start": first,
                    "end_inclusive": last,
                    "data": { "Leaf": { "nodes": [] } },
                }],
                "size": 0,
                "max_size": 512,
            },
        },
    })
    .to_string()
}

#[test]
fn a_saved_dht_port_that_another_program_holds_does_not_stop_the_start() {
    let dir = fresh_dir("dht-port-taken");
    // What it takes for the port to count as taken depends on the system.
    #[cfg(windows)]
    let other = {
        let config = config(dir.join("other.json"));
        PeerSession::new_with_config(dir.join("other"), config).unwrap()
    };
    #[cfg(windows)]
    let port = other.dht_port().unwrap();
    #[cfg(unix)]
    let other = std::net::UdpSocket::bind("[::]:0").unwrap();
    #[cfg(unix)]
    let port = other.local_addr().unwrap().port();
    let file = dir.join("dht.json");
    std::fs::write(&file, saved_dht(port)).unwrap();
    for utp_enabled in [false, true] {
        let config = SessionConfig {
            utp_enabled,
            ..config(file.clone())
        };
        let session = PeerSession::new_with_config(dir.join("out"), config).unwrap();
        assert_eq!(session.dht_problem(), None);
        let dht = session.dht_port().expect("the DHT runs");
        assert_ne!(dht, port);
    }
    drop(other);
}

/// Holds a UDP port the way another program does, or a start that just failed.
#[cfg(windows)]
fn hold_udp(dir: &std::path::Path, port: Option<u16>) -> (PeerSession, u16) {
    let file = dir.join("dht.json");
    std::fs::create_dir_all(dir).unwrap();
    if let Some(port) = port {
        std::fs::write(&file, saved_dht(port)).unwrap();
    }
    let session = PeerSession::new_with_config(dir.join("out"), config(file)).unwrap();
    let port = session.dht_port().unwrap();
    (session, port)
}

#[cfg(unix)]
fn hold_udp(_: &std::path::Path, port: Option<u16>) -> (std::net::UdpSocket, u16) {
    let socket = std::net::UdpSocket::bind(("::", port.unwrap_or(0))).unwrap();
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

/// The first try fails on the port of the DHT, and `listen` is in use as well.
#[test]
fn a_new_try_waits_for_the_utp_port_or_says_that_utp_is_off() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for freed in [true, false] {
        let dir = fresh_dir("dht-utp");
        let (_other, dht) = hold_udp(&dir.join("dht"), None);
        // Free for TCP, which the session needs too.
        let tcp = std::net::TcpListener::bind("[::]:0").unwrap();
        let listen = tcp.local_addr().unwrap().port();
        drop(tcp);
        let (utp, listen) = hold_udp(&dir.join("utp"), Some(listen));
        let file = dir.join("dht.json");
        std::fs::write(&file, saved_dht(dht)).unwrap();
        let config = SessionConfig {
            enable_incoming: true,
            utp_enabled: true,
            listen_port: listen,
            ..config(file)
        };
        assert!(!udp_free(&runtime, listen, false));
        let mut utp = Some(utp);
        let later = freed.then(|| {
            let utp = utp.take();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                drop(utp);
            })
        });
        let session = PeerSession::new_with_config(dir.join("out"), config).unwrap();
        later.into_iter().for_each(|t| t.join().unwrap());
        assert!(session.dht_port().is_some());
        // Nobody else has it once it was let go. Linux lets the sockets of
        // librqbit share a port, but no plain one.
        let free = match cfg!(windows) {
            true => udp_free(&runtime, listen, false),
            false => std::net::UdpSocket::bind(("::", listen)).is_ok(),
        };
        assert!(!free, "uTP listens on {listen}");
        let said = session.utp_problem().unwrap_or_default();
        assert_eq!(said.starts_with("uTP is off"), !freed, "{said}");
    }
}

#[test]
fn without_a_dht_the_app_starts_and_says_so() {
    let dir = fresh_dir("dht-broken");
    // Its folder cannot be made: there is a file of that name.
    std::fs::write(dir.join("file"), b"x").unwrap();
    let config = config(dir.join("file").join("dht.json"));
    let session = PeerSession::new_with_config(dir.join("out"), config).unwrap();
    assert_eq!(session.dht_port(), None);
    let said = session.dht_problem().unwrap();
    assert!(said.starts_with("DHT is off"), "{said}");
}

#[test]
fn the_dht_file_of_older_versions_is_taken_over_once() {
    let dir = fresh_dir("dht-file");
    let shared = dir.join("shared.json");
    let own = dir.join("dht.json");
    assert_eq!(own_dht_file(&dir, Some(shared.clone())), own);
    assert!(!own.exists(), "there was none");

    std::fs::write(&shared, "old").unwrap();
    assert_eq!(own_dht_file(&dir, None), own);
    assert!(!own.exists(), "another profile does not get it");

    own_dht_file(&dir, Some(shared.clone()));
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "old");
    std::fs::write(&own, "mine").unwrap();
    own_dht_file(&dir, Some(shared.clone()));
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "old");
}

/// A listen port that another program holds from the start leaves uTP off, and
/// that is said, also when nothing else went wrong.
#[test]
fn a_utp_port_held_by_another_program_is_said() {
    let dir = fresh_dir("utp-held");
    let tcp = std::net::TcpListener::bind("[::]:0").unwrap();
    let listen = tcp.local_addr().unwrap().port();
    drop(tcp);
    let (_other, listen) = hold_udp(&dir.join("utp"), Some(listen));
    let config = SessionConfig {
        enable_incoming: true,
        utp_enabled: true,
        listen_port: listen,
        ..config(dir.join("dht.json"))
    };
    let session = PeerSession::new_with_config(dir.join("out"), config).unwrap();
    let said = session.utp_problem().unwrap_or_default();
    assert!(said.starts_with("uTP is off"), "{said}");
}
