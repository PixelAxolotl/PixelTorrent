//! Live network tests for the networking and safety features.
//!
//! These hit the real internet/local gateway and are `#[ignore]`d so the
//! default `cargo test` stays offline per the repo rules. Run them with:
//!
//! ```powershell
//! cargo test --test live_net -- --ignored --test-threads=1 --nocapture
//! ```

use pixeltorrent::blocklist;
use pixeltorrent::geoip::GeoIp;
use pixeltorrent::net;
use pixeltorrent::peersession::{PeerSession, SessionConfig};
use pixeltorrent::rss::RealHttp;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-live-{}-{}-{}",
        std::process::id(),
        tag,
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore]
fn live_http_fetches_tracker_list() {
    let http = RealHttp::new().unwrap();
    let bytes = http
        .fetch_bytes(
            "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
        )
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    let parsed = pixeltorrent::trackers::parse_tracker_list(&bytes);
    println!(
        "live tracker list: {} bytes, {} trackers",
        text.len(),
        parsed.len()
    );
    assert!(!parsed.is_empty(), "expected trackers from live feed");
}

#[test]
#[ignore]
fn live_blocklist_download_and_normalize() {
    let http = RealHttp::new().unwrap();
    let dir = temp_dir("blocklist");
    let out = dir.join("blocklist.normalized.txt");
    let fetch = |url: &str| http.fetch_bytes_limit(url, 64 * 1024 * 1024);
    // FireHOL level 1 is a public CIDR/netset blocklist published as plain text.
    let path = blocklist::prepare(
        true,
        "",
        "https://iplists.firehol.org/files/firehol_level1.netset",
        &out,
        &fetch,
    )
    .unwrap()
    .expect("blocklist prepared");
    let list = blocklist::load_file(&path).unwrap();
    println!("live blocklist: {} ranges", list.len());
    assert!(!list.is_empty());
    // Known reserved range from level 1 (0.0.0.0/8 style entries).
    assert!(list.contains("0.0.0.1".parse().unwrap()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn live_geoip_database_lookup() {
    let http = RealHttp::new().unwrap();
    let bytes = http
        .fetch_bytes_limit(
            "https://raw.githubusercontent.com/maxmind/MaxMind-DB/main/test-data/GeoIP2-Country-Test.mmdb",
            32 * 1024 * 1024,
        )
        .unwrap();
    println!("live geoip db: {} bytes", bytes.len());
    let db = GeoIp::from_bytes(bytes).unwrap();
    // Known entries from MaxMind's public test database.
    assert_eq!(
        db.country_code("81.2.69.142".parse().unwrap()).as_deref(),
        Some("GB")
    );
    assert_eq!(
        db.country_code("216.160.83.56".parse().unwrap()).as_deref(),
        Some("US")
    );
    assert_eq!(
        db.country_code("2001:218::1".parse().unwrap()).as_deref(),
        Some("JP")
    );
}

#[test]
#[ignore]
fn live_proxy_is_fail_closed() {
    // A dead proxy must fail the fetch, never fall back to a direct request.
    let http = RealHttp::with_proxy(Some("http://127.0.0.1:9")).unwrap();
    let err = http
        .fetch_bytes("https://example.com/")
        .expect_err("dead proxy must not fall back to direct");
    println!("dead proxy error: {err}");

    let socks = RealHttp::with_proxy(Some("socks5://127.0.0.1:9")).unwrap();
    let err = socks
        .fetch_bytes("https://example.com/")
        .expect_err("dead socks proxy must not fall back to direct");
    println!("dead socks error: {err}");
}

#[test]
#[ignore]
fn live_session_listen_port_and_strict_isolation() {
    let dir = temp_dir("session");

    // Normal session with an OS-assigned port: listener binds and reports it.
    {
        let normal = SessionConfig::default();
        let session = PeerSession::new_with_config(dir.join("normal"), normal).unwrap();
        let port = session.listen_port().expect("non-strict session listens");
        println!("normal session listen port: {port}");
        assert_ne!(port, 0);
    }

    // Strict proxy session: no listener, no DHT/trackers; proxy is unreachable
    // so nothing can leak. Session still starts.
    {
        let plan = net::proxy_plan("socks5://127.0.0.1:9", true).unwrap();
        assert!(plan.strict && plan.peers && plan.http);
        let strict = SessionConfig {
            proxy: plan,
            ..Default::default()
        };
        let session = PeerSession::new_with_config(dir.join("strict"), strict).unwrap();
        println!("strict session listen port: {:?}", session.listen_port());
        assert_eq!(session.listen_port(), None);
    }

    // HTTP-only proxy without route-all: no peer proxy, not strict.
    {
        let plan = net::proxy_plan("http://127.0.0.1:9", false).unwrap();
        assert!(!plan.strict && !plan.peers && plan.http);
        let http_only = SessionConfig {
            proxy: plan,
            ..Default::default()
        };
        let session = PeerSession::new_with_config(dir.join("http"), http_only).unwrap();
        assert!(session.listen_port().is_some());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn live_natpmp_and_gateway_probe() {
    let gw = net::default_gateway_v4();
    println!("default gateway: {gw:?}");
    assert!(gw.is_some(), "expected a default IPv4 gateway");

    // Start the refresh task on an arbitrary port and observe the status. The
    // gateway may refuse or ignore NAT-PMP; either way the task must report a
    // result (a mapping or an error) once the first exchange finishes, and
    // stop cleanly.
    let mut handle = net::NatPmpHandle::start(6881, true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    let mut status = handle.status();
    while status.last_error.is_none() && status.mapped_port.is_none() {
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        status = handle.status();
    }
    println!("natpmp status: {status:?}");
    assert!(
        status.last_error.is_some() || status.mapped_port.is_some(),
        "NAT-PMP task should report a mapping or an error: {status:?}"
    );
    handle.stop();
    let stopped = std::time::Instant::now();
    handle.stop();
    assert!(stopped.elapsed() < std::time::Duration::from_secs(5));
}
