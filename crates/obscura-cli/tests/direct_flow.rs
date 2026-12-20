use obscura_browser::{BrowserContext, Page};
use obscura_browser::lifecycle::WaitUntil;

#[tokio::test(flavor = "current_thread")]
async fn direct_page_flow() {
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let body = b"<html><head><title>Example Domain</title></head><body>hi</body></html>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
        sock.flush().await.unwrap();
    });
    let mut context = BrowserContext::with_storage_full("test".into(), None, false, None, None);
    let ctx = std::sync::Arc::new(context);
    let mut page = Page::new("test-page".into(), ctx);
    page.set_console_messages_enabled(true);
    page.resume_js();
    let url = format!("http://{addr}/");
    page.navigate_with_wait(&url, WaitUntil::Load).await.expect("navigate");
    eprintln!("navigated: {}", page.url_string());
}
