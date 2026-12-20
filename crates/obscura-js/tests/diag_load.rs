use obscura_dom::parse_html;
use obscura_js::runtime::ObscuraJsRuntime;

#[tokio::test(flavor = "current_thread")]
async fn load_html_page() {
    let mut rt = ObscuraJsRuntime::new();
    rt.set_dom(parse_html("<html><head></head><body></body></html>"));
    rt.set_url("http://example.com/");
    let html = "<html><head><title>Example Domain</title></head><body><p>hi</p></body></html>";
    let result = rt.evaluate(&format!(
        "document.title = 'x'; document.write({html:?}); document.title"
    ));
    eprintln!("eval result: {result:?}");
    assert!(result.is_ok());
}
