use obscura_browser::{BrowserContext, Page};

#[tokio::test]
async fn mcp_style_context_navigates() {
    let context = BrowserContext::with_storage_full(
        "mcp-test".to_string(),
        None,
        false,
        None,
        None,
    );
    let mut page = Page::new("mcp-test-page".to_string(), std::sync::Arc::new(context));
    let body = "<html><head><title>Example Domain</title></head><body><p>hi</p></body></html>";
    page.navigate(&format!("data:text/html,{body}"))
        .await
        .expect("navigate");
    let title = page.evaluate("document.title");
    assert_eq!(title.as_str(), Some("Example Domain"));
}
