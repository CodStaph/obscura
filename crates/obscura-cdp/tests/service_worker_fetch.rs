// Service worker P1: register() runs the install/activate lifecycle, the
// activated worker answers fetch()/XHR within its scope before any network
// request is made, out-of-scope requests still hit the network, and a
// non-JavaScript MIME type is rejected.

use obscura_cdp::dispatch::{dispatch, CdpContext};
use obscura_cdp::types::CdpRequest;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PAGE: &str = r#"<html><head></head><body>
<div id="r">stage1</div>
<script>
window.__results = {};
window.__done = (async function () {
  try {
    const reg = await navigator.serviceWorker.register('/api/sw.js', { scope: '/api/' });
    window.__results.state = reg.state;
    window.__results.controller = !!navigator.serviceWorker.controller;
    window.__results.registrations = (await navigator.serviceWorker.getRegistrations()).length;
    window.__results.ready = (await navigator.serviceWorker.ready).scope;
    window.__results.first = await (await fetch('/api/data.json')).text();
    window.__results.second = await (await fetch('/api/data.json')).text();
    window.__results.miss = await (await fetch('/plain.json')).text();
    window.__results.xhr = await new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('GET', '/api/xhr.json');
      xhr.onload = () => resolve(xhr.responseText);
      xhr.onerror = () => reject(new Error('xhr failed'));
      xhr.send();
    });
  } catch (e) { window.__results.error = String(e && e.message || e); }
})();
</script>
</body></html>"#;

const BAD_PAGE: &str = r#"<html><body>
<script>
window.__bad = 'no-error';
navigator.serviceWorker.register('/badsw.js').then(() => {}, (e) => { window.__bad = String(e && e.message || e); });
</script>
</body></html>"#;

async fn serve() -> String {
    let api_hits = Arc::new(AtomicUsize::new(0));
    let plain_hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for _ in 0..32 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let api_hits = api_hits.clone();
            let plain_hits = plain_hits.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, ct, body): (&str, &str, String) = if req.starts_with("GET /api/sw.js") {
                    ("200 OK", "application/javascript", "self.addEventListener('fetch', function (event) { const u = new URL(event.request.url); if (u.pathname === '/api/data.json' || u.pathname === '/api/xhr.json') { event.respondWith(new Response('sw:' + self.__n++, { status: 200, headers: { 'content-type': 'text/plain' } })); } }); self.__n = 0;".into())
                } else if req.starts_with("GET /badsw.js") {
                    ("200 OK", "text/plain", "self.addEventListener('fetch', function () {});".into())
                } else if req.starts_with("GET /api/data.json") || req.starts_with("GET /api/xhr.json") {
                    api_hits.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "application/json", r#"{"network":true}"#.into())
                } else if req.starts_with("GET /hits") {
                    let body = format!(
                        r#"{{"api":{},"plain":{}}}"#,
                        api_hits.load(Ordering::SeqCst),
                        plain_hits.load(Ordering::SeqCst)
                    );
                    ("200 OK", "application/json", body)
                } else if req.starts_with("GET /plain.json") {
                    plain_hits.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "application/json", r#"{"network":true}"#.into())
                } else if req.starts_with("GET /api/ ") || req.starts_with("GET /api\r") || req == "GET /api" {
                    // The document lives inside the scope so the registering
                    // page legitimately gets a controller.
                    ("200 OK", "text/html", PAGE.to_string())
                } else if req.starts_with("GET /bad") {
                    ("200 OK", "text/html", BAD_PAGE.to_string())
                } else {
                    ("200 OK", "text/html", PAGE.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/")
}

async fn cdp(ctx: &mut CdpContext, id: u64, method: &str, params: Value, session_id: &str) -> Value {
    let resp = dispatch(
        &CdpRequest {
            id,
            method: method.to_string(),
            params,
            session_id: Some(session_id.to_string()),
        },
        ctx,
    )
    .await;
    assert!(resp.error.is_none(), "CDP {method} failed: {:?}", resp.error);
    resp.result.unwrap_or_else(|| json!({}))
}

async fn evaluate(ctx: &mut CdpContext, session_id: &str, expr: Value) -> Value {
    cdp(
        ctx,
        900,
        "Runtime.evaluate",
        expr,
        session_id,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn service_worker_intercepts_fetch_and_xhr_within_scope() {
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let base = serve().await;
    let mut ctx = CdpContext::new();
    let page_id = ctx.create_page();
    let session_id = "session-1";
    ctx.sessions.insert(session_id.to_string(), page_id.clone());

    cdp(
        &mut ctx,
        1,
        "Page.navigate",
        json!({"url": format!("{base}api/"), "waitUntil": "networkidle0"}),
        session_id,
    )
    .await;

    let results = evaluate(
        &mut ctx,
        session_id,
        json!({
            "expression": "(async () => { await window.__done; return window.__results; })()",
            "awaitPromise": true,
            "returnByValue": true,
        }),
    )
    .await;
    let results = &results["result"]["value"];
    assert_eq!(results["error"], json!(null), "SW flow must not throw; got {:?}", results);
    assert_eq!(results["state"], "activated", "install must complete and activate");
    assert_eq!(results["controller"], true, "registering page gets the controller");
    assert_eq!(results["registrations"], 1);
    assert!(results["ready"].as_str().unwrap().ends_with("/api/"), "ready resolves the controlling registration");
    assert_eq!(results["first"], "sw:0", "first fetch served by the worker");
    assert_eq!(results["second"], "sw:1", "second fetch served by the worker again");
    assert_eq!(results["miss"], "{\"network\":true}", "out-of-scope fetch still hits the network");
    assert_eq!(results["xhr"], "sw:2", "XHR inside the scope is intercepted too");

    // The intercepted URLs must never have reached the server; the out-of-scope
    // one must have.
    let hits = evaluate(
        &mut ctx,
        session_id,
        json!({
            "expression": "(async () => await (await fetch('/hits')).json())()",
            "awaitPromise": true,
            "returnByValue": true,
        }),
    )
    .await;
    assert_eq!(hits["result"]["value"]["api"], 0, "no /api/ request may hit the network once the worker controls the scope");
    assert_eq!(hits["result"]["value"]["plain"], 1, "the out-of-scope request must still reach the network");
}

#[tokio::test(flavor = "current_thread")]
async fn service_worker_rejects_non_javascript_mime() {
    std::env::set_var("OBSCURA_ALLOW_PRIVATE_NETWORK", "1");
    let base = serve().await;
    let mut ctx = CdpContext::new();
    let page_id = ctx.create_page();
    let session_id = "session-1";
    ctx.sessions.insert(session_id.to_string(), page_id.clone());

    cdp(
        &mut ctx,
        1,
        "Page.navigate",
        json!({"url": format!("{base}bad"), "waitUntil": "networkidle0"}),
        session_id,
    )
    .await;

    // Give the rejected registration a tick to settle, then read the result.
    let result = evaluate(
        &mut ctx,
        session_id,
        json!({
            "expression": "new Promise(r => setTimeout(() => r(window.__bad), 300))",
            "awaitPromise": true,
            "returnByValue": true,
        }),
    )
    .await;
    let value = result["result"]["value"].as_str().unwrap();
    assert!(
        value.contains("MIME"),
        "register() must reject a non-JavaScript MIME type; got {value}"
    );
}

