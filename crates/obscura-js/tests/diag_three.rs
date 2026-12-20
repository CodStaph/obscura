use obscura_js::runtime::ObscuraJsRuntime;

#[test]
fn blank_init_then_real() {
    eprintln!("creating A (about:blank)...");
    let mut a = ObscuraJsRuntime::with_base_url_and_proxy("about:blank", None);
    eprintln!("A ok, running page init...");
    let _ = a.evaluate("globalThis.__obscura_init();");
    eprintln!("A init done");
    drop(a);
    eprintln!("creating B (http url)...");
    let b = ObscuraJsRuntime::with_base_url_and_proxy("http://127.0.0.1:1234/", None);
    eprintln!("B ok");
}
