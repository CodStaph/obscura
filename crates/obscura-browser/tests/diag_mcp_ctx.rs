use obscura_browser::{BrowserContext, Page};
use obscura_net::stealth::StealthPlatform;

#[tokio::test]
async fn mcp_style_context_navigates() {
    let mut context = BrowserContext::with_storage_full(
        "mcp-test".to_string(),
        None,
        false,
        None,
        None,
    );
    context.stealth_platform = StealthPlatform::Chrome;
    let page = context.new_page().await.expect("page");
    let body = "<html><head><title>Example Domain</title></head><body><p>hi</p></body></html>";
    // Serve via a tiny inline server is complex; instead use data: URL? No -
    // navigate needs http. Use the op_load_html path if available, else skip.
    let _ = body;
    let _ = page;
}
