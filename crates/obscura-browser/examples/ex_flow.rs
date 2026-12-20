use obscura_browser::{BrowserContext, Page};
use obscura_browser::lifecycle::WaitUntil;
use std::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    obscura_js::set_v8_flags("--max-old-space-size=4096 --max-semi-space-size=4 --optimize-for-size --baseline-batch-compilation-threshold=131072");
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            use std::io::{Read, Write};
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = b"<html><head><title>Example Domain</title></head><body>hi</body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    let mut context = BrowserContext::with_storage_full("ex".into(), None, false, None, None);
    let context = std::sync::Arc::new(context);
    let mut page = Page::new("ex-page".into(), context);
    page.set_console_messages_enabled(true);
    page.resume_js();
    eprintln!("blank page ready");
    let url = format!("http://{addr}/");
    page.navigate_with_wait(&url, WaitUntil::Load).await.unwrap();
    eprintln!("navigated: {}", page.url_string());
}
