use obscura_js::ObscuraJsRuntime;

#[test]
fn load_html_page() {
    let mut rt = ObscuraJsRuntime::new();
    let html = "<html><head><title>Example Domain</title></head><body><p>hi</p></body></html>";
    let result = rt.eval(format!(
        "document.title = 'x'; document.write({html:?}); document.title"
    ));
    eprintln!("eval result: {result}");
}
