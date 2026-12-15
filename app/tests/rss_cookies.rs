use pixeltorrent::rss::{Http, RealHttp};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

const RSS: &str = "<rss version=\"2.0\"><channel><title>t</title></channel></rss>";

fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn has_challenge_cookie(req: &str) -> bool {
    req.lines()
        .any(|l| l.to_ascii_lowercase().starts_with("cookie:") && l.contains("__ddg1_=abc"))
}

fn respond(stream: &mut TcpStream, status: &str, extra_headers: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).unwrap();
}

#[test]
fn challenge_cookie_retry_and_persistence() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_server = seen.clone();
    // Three hits: bare request (403 + cookie), retry with cookie (200),
    // next poll sends the stored cookie on its first try (200).
    let handle = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_request(&mut stream);
            let ok = has_challenge_cookie(&req);
            seen_server.lock().unwrap().push(ok);
            if ok {
                respond(&mut stream, "200 OK", "", RSS);
            } else {
                respond(
                    &mut stream,
                    "403 Forbidden",
                    "Set-Cookie: __ddg1_=abc; Path=/\r\n",
                    "blocked",
                );
            }
        }
    });
    let http = RealHttp::new().unwrap();
    let url = format!("http://{addr}/feed.xml");
    assert!(http.fetch(&url).unwrap().contains("<rss"));
    assert!(http.fetch(&url).unwrap().contains("<rss"));
    handle.join().unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![false, true, true]);
}

#[test]
fn persistent_403_reports_refused_message() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Initial try plus exactly one retry, both refused.
    let handle = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            respond(&mut stream, "403 Forbidden", "", "blocked");
        }
    });
    let http = RealHttp::new().unwrap();
    let url = format!("http://{addr}/feed.xml");
    let err = http.fetch(&url).unwrap_err();
    assert_eq!(
        err,
        format!("feed refused the request (HTTP 403) for {url}")
    );
    handle.join().unwrap();
}
