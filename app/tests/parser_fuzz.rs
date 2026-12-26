//! Deterministic randomized ("fuzz-style") coverage for the parsers that take
//! untrusted bytes: blocklists, GeoIP databases, NAT-PMP responses, episode
//! specs, proxy URLs, and torrent metadata. No network and no nondeterminism:
//! the same seeds always produce the same inputs.

use pixeltorrent::{blocklist, geoip::GeoIp, net, rss};

/// Small deterministic PRNG (xorshift64*), seeded per test.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

const ALPHABET: &[u8] =
    b"0123456789.:-/,# \\abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ[]()\n\r\t";

fn random_text(rng: &mut Rng, max_len: usize) -> String {
    let len = rng.below(max_len + 1);
    (0..len)
        .map(|_| ALPHABET[rng.below(ALPHABET.len())] as char)
        .collect()
}

/// Sprinkle valid-looking entries among junk so parsers see both paths.
fn mixed_blocklist_text(rng: &mut Rng) -> String {
    let templates = [
        "10.0.0.1-10.0.0.9",
        "192.168.0.0/24",
        "Label:172.16.0.1-172.16.255.255",
        "001.002.003.004 - 001.002.003.010 , eMule",
        "2001:db8::/32",
        "2001:db8::1-2001:db8::ff",
        "::/0",
        "255.255.255.255",
        "not an ip",
        "",
        "# comment",
    ];
    let mut out = String::new();
    for _ in 0..rng.below(30) {
        if rng.below(2) == 0 {
            out.push_str(templates[rng.below(templates.len())]);
        } else {
            out.push_str(&random_text(rng, 40));
        }
        out.push('\n');
    }
    out
}

#[test]
fn blocklist_text_and_bytes_never_panic() {
    let mut rng = Rng::new(0xB10C_1A57);
    for _ in 0..400 {
        let text = mixed_blocklist_text(&mut rng);
        let list = blocklist::parse_text(&text);
        // Normalization round-trips through the same parser.
        let normalized = list.to_normalized();
        let again = blocklist::parse_text(&normalized);
        assert_eq!(list.v4, again.v4);
        assert_eq!(list.v6, again.v6);
        // contains() agrees with the ranges it reports.
        for _ in 0..10 {
            let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::from(rng.next() as u32));
            let in_range = list.v4.iter().any(|&(a, b)| {
                u32::from(match ip {
                    std::net::IpAddr::V4(v) => v,
                    _ => unreachable!(),
                }) >= a
                    && u32::from(match ip {
                        std::net::IpAddr::V4(v) => v,
                        _ => unreachable!(),
                    }) <= b
            });
            assert_eq!(list.contains(ip), in_range);
        }
    }
    for _ in 0..400 {
        let len = rng.below(512);
        let raw = rng.bytes(len);
        // parse_bytes either rejects (bad gzip) or returns a list; never panics.
        let _ = blocklist::parse_bytes(&raw);
    }
}

#[test]
fn blocklist_gzip_garbage_never_panics() {
    let mut rng = Rng::new(0x6221_0000);
    for _ in 0..200 {
        let mut raw = vec![0x1f, 0x8b];
        let n = rng.below(256);
        raw.extend(rng.bytes(n));
        let _ = blocklist::parse_bytes(&raw);
    }
}

#[test]
fn geoip_random_and_corrupted_databases_never_panic() {
    let mut rng = Rng::new(0x6E0_1A00);
    // Pure random bytes with and without the metadata marker.
    for _ in 0..150 {
        let n = rng.below(2048);
        let _ = GeoIp::from_bytes(rng.bytes(n));
    }
    for _ in 0..150 {
        let n = rng.below(1024);
        let mut raw = rng.bytes(n);
        raw.extend_from_slice(b"\xab\xcd\xefMaxMind.com");
        let n = rng.below(256);
        raw.extend(rng.bytes(n));
        let _ = GeoIp::from_bytes(raw);
    }
    // Take a valid small database (built the same way as the unit tests) and
    // mutate random bytes: open may fail, lookups must never panic.
    let mut valid = Vec::new();
    let push24 = |out: &mut Vec<u8>, n: u32| {
        out.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    };
    // node_count=1: node 0 records point at data offset 0 (value 1+16=17).
    push24(&mut valid, 17);
    push24(&mut valid, 17);
    valid.extend_from_slice(&[0u8; 16]);
    // Data section: {"country":{"iso_code":"FR"}}
    valid.push((7 << 5) | 1);
    valid.push((2 << 5) | 7);
    valid.extend_from_slice(b"country");
    valid.push((7 << 5) | 1);
    valid.push((2 << 5) | 8);
    valid.extend_from_slice(b"iso_code");
    valid.push((2 << 5) | 2);
    valid.extend_from_slice(b"FR");
    // Metadata
    valid.extend_from_slice(b"\xab\xcd\xefMaxMind.com");
    let mut meta = vec![(7 << 5) | 3];
    let add_str = |m: &mut Vec<u8>, s: &str| {
        m.push((2 << 5) | s.len() as u8);
        m.extend_from_slice(s.as_bytes());
    };
    let add_u16 = |m: &mut Vec<u8>, n: u16| {
        m.push((5 << 5) | 2);
        m.extend_from_slice(&n.to_be_bytes());
    };
    add_str(&mut meta, "node_count");
    add_u16(&mut meta, 1);
    add_str(&mut meta, "record_size");
    add_u16(&mut meta, 24);
    add_str(&mut meta, "ip_version");
    add_u16(&mut meta, 4);
    valid.extend(meta);
    let ok = GeoIp::from_bytes(valid.clone());
    if let Ok(db) = &ok {
        assert_eq!(
            db.country_code("1.1.1.1".parse().unwrap()).as_deref(),
            Some("FR")
        );
    }
    for _ in 0..200 {
        let mut mutated = valid.clone();
        let flips = 1 + rng.below(4);
        for _ in 0..flips {
            let idx = rng.below(mutated.len());
            mutated[idx] = rng.next() as u8;
        }
        if let Ok(db) = GeoIp::from_bytes(mutated) {
            for ip in [
                "1.1.1.1".parse().unwrap(),
                "0.0.0.0".parse().unwrap(),
                "255.255.255.255".parse().unwrap(),
                "2001:db8::1".parse().unwrap(),
                "::1".parse().unwrap(),
            ] {
                let _ = db.country_code(ip);
            }
        }
    }
}

#[test]
fn natpmp_response_parsers_never_panic() {
    let mut rng = Rng::new(0x0A7B_0001);
    for _ in 0..500 {
        let n = rng.below(64);
        let raw = rng.bytes(n);
        let _ = net::parse_external_address_response(&raw);
        let _ = net::parse_map_response(&raw, net::MapProtocol::Tcp, rng.next() as u16);
    }
}

#[test]
fn proxy_url_validation_never_panics() {
    let mut rng = Rng::new(0x0B0C_0002);
    let seeds = [
        "socks5://127.0.0.1:1080",
        "socks5h://user:pass@host:1",
        "http://proxy:8080/",
        "https://proxy:443",
        "socks5://",
        "://",
        "http://host",
        "http://host:99999",
    ];
    for _ in 0..500 {
        let raw = if rng.below(3) == 0 {
            let mut s = seeds[rng.below(seeds.len())].to_owned();
            s.push_str(&random_text(&mut rng, 16));
            s
        } else {
            random_text(&mut rng, 64)
        };
        if net::validate_proxy_url(&raw).is_ok() {
            let _ = net::proxy_plan(&raw, rng.below(2) == 0);
        }
    }
}

#[test]
fn episode_spec_parser_never_panics() {
    let mut rng = Rng::new(0x0E01_0003);
    let seeds = [
        "S01",
        "E02",
        "S01E01",
        "S01E01-E02",
        "S01E01-02",
        "S01E01E02",
        "",
        "  ",
        "S999999999999999999999E1",
        "S01E00",
        "S01E05-E04",
    ];
    for _ in 0..1000 {
        let raw = if rng.below(2) == 0 {
            seeds[rng.below(seeds.len())].to_owned()
        } else {
            random_text(&mut rng, 24)
        };
        let _ = rss::parse_episode_spec(&raw);
    }
}

#[test]
fn torrent_bytes_parser_never_panics() {
    let mut rng = Rng::new(0x7072_0004);
    for _ in 0..300 {
        let n = rng.below(512);
        let raw = rng.bytes(n);
        let _ = pixeltorrent::peersession::list_files_from_bytes(&raw);
    }
}
