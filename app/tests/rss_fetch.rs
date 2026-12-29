//! Getting feeds from the network, and which address of an item is used.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::rss::{fetch_all, fetch_candidates, Http, RealHttp};
use pixeltorrent::store::{Feed, Store};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const NOW: u64 = 1_800_000_000;
const MIB: usize = 1024 * 1024;

fn fresh_store() -> (Store, PathBuf) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let name = format!("pixeltorrent-rss-fetch-{}-{id}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    temp::prepare(&dir);
    (Store::open(&dir).unwrap(), dir)
}

struct Pages(HashMap<String, String>);

impl Http for Pages {
    fn fetch(&self, url: &str) -> Result<String, String> {
        self.0
            .get(url)
            .cloned()
            .ok_or_else(|| "HTTP 500".to_owned())
    }
}

fn rss(items: &str) -> String {
    format!("<rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>")
}

/// The link found for each item of a feed.
fn links(xml: String) -> Vec<String> {
    let feed = Feed::new("https://example.com/rss", "");
    let http = Pages(HashMap::from([(feed.url.clone(), xml)]));
    let fetched = fetch_all(&http, &[feed], NOW).remove(0).unwrap();
    fetched.all.into_iter().map(|item| item.link).collect()
}

#[test]
fn the_torrent_of_an_item_can_be_its_enclosure() {
    let page = "<title>A</title><guid>a</guid><link>https://example.com/view/1</link>";
    let typed = |url: &str, kind: &str| {
        links(rss(&format!(
            "<item>{page}<enclosure url=\"{url}\" length=\"1\" type=\"{kind}\"/></item>"
        )))
    };
    let torrent = "application/x-bittorrent";
    let download = "https://example.com/download.php?id=1";
    assert_eq!(typed(download, torrent), [download]);
    let file = "https://example.com/a.torrent";
    assert_eq!(typed(file, "application/octet-stream"), [file]);
    // A picture is no torrent, and neither is a file on this computer.
    assert!(typed("https://example.com/a.jpg", "image/jpeg").is_empty());
    assert!(typed("file:///c:/a.torrent", torrent).is_empty());
    assert!(links(rss(&format!("<item>{page}</item>"))).is_empty());
}

#[test]
fn a_usable_link_is_used_before_the_enclosure() {
    let magnet = "magnet:?dn=A&amp;xt=urn:btih:aa";
    let item = format!(
        "<item><title>A</title><guid>a</guid><link>{magnet}</link>\
         <enclosure url=\"https://example.com/a.torrent\" length=\"1\" type=\"application/x-bittorrent\"/></item>"
    );
    assert_eq!(links(rss(&item)), ["magnet:?dn=A&xt=urn:btih:aa"]);
}

#[test]
fn an_atom_entry_can_link_to_its_page_first() {
    let xml = "<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>t</title><id>f</id>\
        <updated>2026-01-01T00:00:00Z</updated><entry><title>A</title><id>a</id>\
        <updated>2026-01-01T00:00:00Z</updated>\
        <link rel=\"alternate\" href=\"https://example.com/view/1\"/>\
        <link rel=\"enclosure\" type=\"application/x-bittorrent\" href=\"https://example.com/get/1\"/>\
        </entry></feed>";
    assert_eq!(links(xml.to_owned()), ["https://example.com/get/1"]);
}

#[test]
fn a_poll_of_several_feeds_saves_each_and_offers_only_new_items() {
    let (store, _dir) = fresh_store();
    let item = |n: usize| {
        format!("<item><title>Show {n}</title><guid>{n}</guid><link>magnet:?xt=urn:btih:{n}</link></item>")
    };
    let urls = [
        "https://a.example/rss",
        "https://b.example/rss",
        "https://c.example/rss",
    ];
    for url in urls {
        store.add_feed(&Feed::new(url, "show")).unwrap();
    }
    let mut http = Pages(HashMap::from([
        (urls[0].to_owned(), rss(&item(1))),
        (urls[1].to_owned(), rss(&item(2))),
    ]));
    let (fresh, errors) = fetch_candidates(&store, &http, NOW).unwrap();
    assert!(fresh.is_empty(), "the first poll only notes what is there");
    assert_eq!(errors.len(), 1, "the third feed does not answer");

    http.0
        .insert(urls[0].to_owned(), rss(&(item(1) + &item(3))));
    http.0
        .insert(urls[1].to_owned(), rss(&(item(2) + &item(4))));
    let (fresh, _) = fetch_candidates(&store, &http, NOW + 300).unwrap();
    let mut titles: Vec<&str> = fresh.iter().map(|item| item.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["Show 3", "Show 4"]);
    let (again, _) = fetch_candidates(&store, &http, NOW + 600).unwrap();
    assert!(again.is_empty());

    let feeds = store.load_feeds().unwrap();
    assert_eq!(feeds.iter().map(|f| f.seen.len()).sum::<usize>(), 4);
    let cached = store.load_all_entry_caches().unwrap();
    assert_eq!(cached.iter().map(|(_, list)| list.len()).sum::<usize>(), 4);
}

/// A web server that answers `body` after `delay`, and counts how many requests
/// it had at the same time at most.
fn server(delay: Duration, body: Vec<u8>) -> (u16, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let counted = most.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (now, most, body) = (now.clone(), counted.clone(), body.clone());
            std::thread::spawn(move || {
                let _ = stream.read(&mut [0u8; 4096]);
                most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(delay);
                now.fetch_sub(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    (port, most)
}

#[test]
fn servers_are_asked_together_but_each_only_once_at_a_time() {
    let (port, most) = server(Duration::from_secs(1), b"ok".to_vec());
    let http = RealHttp::with_proxy(None).unwrap();
    // One server under two names, and an address nothing listens on.
    let urls = [
        format!("http://127.0.0.1:{port}/1"),
        format!("http://localhost:{port}/2"),
        "http://127.0.0.1:1/3".to_owned(),
        format!("http://127.0.0.1:{port}/4"),
        "not an address".to_owned(),
    ];
    let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
    let answers = http.fetch_many(&urls);
    let ok: Vec<bool> = answers.iter().map(Result::is_ok).collect();
    assert_eq!(ok, [true, true, false, true, false], "{answers:?}");
    assert_eq!(most.load(Ordering::SeqCst), 2, "one request for each name");
}

#[test]
fn a_torrent_file_may_be_larger_than_a_mebibyte() {
    let (port, _) = server(Duration::ZERO, vec![b'a'; 9 * MIB]);
    let url = format!("http://127.0.0.1:{port}/a.torrent");
    let http = RealHttp::with_proxy(None).unwrap();
    assert_eq!(http.fetch_torrent(&url).unwrap().len(), 9 * MIB);
    let refused = http.fetch(&url).unwrap_err();
    assert!(
        refused.contains("exceeds"),
        "a feed is not that large: {refused}"
    );
}

#[test]
fn torrent_files_of_different_hosts_are_fetched_together() {
    let delay = Duration::from_millis(500);
    let (port, _) = server(delay, b"torrent".to_vec());
    let a = format!("http://127.0.0.1:{port}/a.torrent");
    let b = format!("http://localhost:{port}/b.torrent");
    let http = RealHttp::with_proxy(None).unwrap();
    let start = std::time::Instant::now();
    let files = http.fetch_torrents(&[&a, &b]);
    assert!(start.elapsed() < delay * 2, "{:?}", start.elapsed());
    for url in [&a, &b] {
        assert_eq!(files[url].as_deref().unwrap(), b"torrent", "{url}");
    }
}
