//! Service Worker smoke test: register a SW script from a loopback origin,
//! assert it reaches `activated`, then assert the controlling registration is
//! visible to the page afterwards. Driven through the real fetch op behind
//! `navigator.serviceWorker.register()`.

#![cfg(feature = "service-worker")]

use obscura_js::runtime::ObscuraJsRuntime;
use obscura_net::{CookieJar, ObscuraHttpClient};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Serve the SW script (with a Service-Worker-Allowed header wide enough for
/// the scope) and count how many times the SW script itself was fetched
/// (a controller `fetch` handler intercepting its own script would re-enter).
async fn serve_sw(listener: TcpListener, served: Arc<AtomicU64>) -> u64 {
    let (mut stream, _addr) = listener.accept().await.unwrap();
    let mut request = String::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        request.push_str(&String::from_utf8_lossy(&chunk[..n]));
        if request.contains("\r\n\r\n") {
            break;
        }
    }
    let request_line = request.lines().next().unwrap_or("");
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");
    let mut response = String::new();
    if path == "/sw.js" {
        served.fetch_add(1, Ordering::SeqCst);
        let body = "self.addEventListener('fetch', () => {});\n";
        response.push_str(&format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/javascript\r\nservice-worker-allowed: http://127.0.0.1/\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        ));
    } else {
        response
            .push_str("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    }
    stream.write_all(response.as_bytes()).await.unwrap();
    // Keep the connection usable for the SW script's own subresource only when
    // needed; the SW script here registers no clients, so one request is enough.
    let _ = stream.flush().await;
    served.load(Ordering::SeqCst)
}

#[tokio::test(flavor = "current_thread")]
async fn service_worker_registers_activates_and_controls_the_page() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicU64::new(0));
    let served_clone = served.clone();
    let server = tokio::spawn(async move {
        serve_sw(listener, served_clone).await;
    });

    // Loopback is SSRF-gated; the runtime's client opts in per the browser
    // context policy.
    let mut runtime = ObscuraJsRuntime::with_base_url(&base);
    runtime.set_http_client(Arc::new(ObscuraHttpClient::with_full_options(
        Arc::new(CookieJar::new()),
        None,
        true,
    )));

    let script = format!(
        r#"(async () => {{
        const results = {{}};
        try {{
          const reg = await navigator.serviceWorker.register('{base}/sw.js?v=1');
          results.scope = reg.scope;
          results.state = reg.state;
          results.activeWorker = !!(reg.activeWorker || reg.installing || reg.waiting);
          while (reg.state !== 'activated' && reg.state !== 'redundant') {{
            await new Promise(r => setTimeout(r, 10));
            results.state = reg.state;
          }}
          results.registeredState = reg.state;
          const controlled = await navigator.serviceWorker.getRegistration();
          results.controlledAfter = !!(controlled && controlled.activeWorker);
        }} catch (e) {{
          return {{ error: String(e), steps: results }};
        }}
        return results;
      }})()"#,
        base = base
    );

    let response = runtime.evaluate_for_cdp(&script, true, true).await.unwrap();
    eprintln!("SW RESULT: {response:?}");
    let value = response.value.unwrap();

    assert_eq!(
        value,
        json!({
            "scope": format!("{base}/"),
            "state": "activated",
            "activeWorker": true,
            "registeredState": "activated",
            "controlledAfter": true,
        })
    );
    assert_eq!(served.load(Ordering::SeqCst), 1);
    server.abort();
}
