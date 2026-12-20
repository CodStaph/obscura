use obscura_browser::{BrowserContext, Page};
use obscura_browser::lifecycle::WaitUntil;

#[tokio::test]
async fn blank_then_navigate() {
    obscura_js::set_v8_flags("--max-old-space-size=4096 --max-semi-space-size=4 --optimize-for-size --baseline-batch-compilation-threshold=131072");
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let mut context = BrowserContext::with_storage_full("diag".into(), None, false, None, None);
    let context = std::sync::Arc::new(context);
    let mut page = Page::new("diag-page".into(), context);
    // MCP's activate() path: resume_js inits JS at about:blank first.
    page.resume_js();
    page.set_console_messages_enabled(true);
    eprintln!("blank runtime created");
    // now navigate like the MCP tool does
    // need a live server
    let listener = std::sync::Mutex::new(None);
    let addr = {
        use tokio::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        *listener.lock().unwrap() = Some(l);
        a
    };
    let page_ref = &mut page;
    let addr = addr;
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut listener = listener.lock().unwrap().take().unwrap();
        let (mut sock, _) = listener.accept().await.unwrap();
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
    let url = format!("http://{addr}/");
    page.navigate_with_wait(&url, WaitUntil::Load).await.expect("navigate");
    eprintln!("navigated ok: {}", page.url_string());
}
