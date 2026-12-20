use obscura_js::runtime::ObscuraJsRuntime;

#[test]
fn blank_then_real_url_runtime() {
    eprintln!("creating A (about:blank)...");
    let a = ObscuraJsRuntime::with_base_url_and_proxy("about:blank", None);
    eprintln!("A ok");
    drop(a);
    eprintln!("creating B (http url)...");
    let b = ObscuraJsRuntime::with_base_url_and_proxy("http://127.0.0.1:1234/", None);
    eprintln!("B ok");
}
