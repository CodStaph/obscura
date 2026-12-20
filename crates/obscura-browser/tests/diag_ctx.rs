// Navigation + pending timers + in-flight fetch: both must make progress.
// The fetch continuation must run even while page timers are queued (SW
// register hits the same path: it awaits a script fetch while the page
// keeps scheduling timers).

use std::io::{Read, Write};
use std::net::TcpListener;

use obscura_browser::{BrowserContext, Page};

const PAGE: &str = r#"<!DOCTYPE html><html><body>
<script>
setTimeout(() => { document.title = 'T1'; }, 50);
(async () => {
  setTimeout(() => { document.title += '+T2'; }, 100);
  try {
    const r = await fetch('/data');
    document.body.setAttribute('data-fetch', 'FETCH:' + r.status);
  } catch (e) { document.body.setAttribute('data-fetch', 'ERR:' + String(e)); }
})();
</script></body></html>"#;

fn spawn_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut chunk = [0u8; 2048];
                let header_end = loop {
                    let read = stream.read(&mut chunk).unwrap();
                    if read == 0 { return; }
                    request.extend_from_slice(&chunk[..read]);
                    if let Some(end) = request.windows(4).position(|b| b == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let path = std::str::from_utf8(&request[..header_end])
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (content_type, body): (&str, &str) = if path == "/data" {
                    ("application/json", r#"{"ok":true}"#)
                } else {
                    ("text/html", PAGE)
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
        }
    });
    format!("http://{address}")
}

fn setup_page(label: &str) -> (String, Page) {
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let base = spawn_server();
    let mut context = BrowserContext::with_storage_full(
        label.to_string(),
        None,
        false,
        None,
        None,
    );
    context.stealth_platform = obscura_net::StealthPlatform::Windows;
    let context = std::sync::Arc::new(context);
    let mut page = Page::new(format!("{label}-page"), context);
    page.set_console_messages_enabled(true);
    (base, page)
}

#[tokio::test(flavor = "current_thread")]
async fn navigation_fetch_continuation_runs_while_timers_pending() {
    let (base, mut page) = setup_page("nav-timer-fetch");
    page.navigate(&base).await.unwrap();
    page.settle_for_duration(1500).await;
    let fetched = page.evaluate("document.body.getAttribute('data-fetch')");
    assert_eq!(
        fetched,
        serde_json::json!("FETCH:200"),
        "the fetch continuation must run even though timers were pending"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn navigation_fetch_continuation_runs_under_adaptive_settle() {
    let (base, mut page) = setup_page("nav-timer-fetch-adaptive");
    page.navigate(&base).await.unwrap();
    for _ in 0..15 {
        page.settle(100).await;
    }
    let fetched = page.evaluate("document.body.getAttribute('data-fetch')");
    assert_eq!(
        fetched,
        serde_json::json!("FETCH:200"),
        "the fetch continuation must run under adaptive settle too"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn navigation_timers_fire_after_navigation() {
    let (base, mut page) = setup_page("nav-timer-fires");
    page.navigate(&base).await.unwrap();
    page.settle_for_duration(800).await;
    let title = page.evaluate("document.title");
    assert_eq!(title, serde_json::json!("T1+T2"), "pending timers must fire");
}
