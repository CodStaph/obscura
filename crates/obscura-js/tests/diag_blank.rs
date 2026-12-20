use obscura_js::runtime::ObscuraJsRuntime;

#[test]
fn init_about_blank() {
    eprintln!("creating runtime with about:blank...");
    let mut rt = ObscuraJsRuntime::with_base_url_and_proxy("about:blank", None);
    eprintln!("OK: title={:?}", rt.evaluate("typeof document").ok());
}
