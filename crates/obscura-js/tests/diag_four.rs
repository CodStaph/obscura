use obscura_js::runtime::ObscuraJsRuntime;
use std::time::Duration;

#[test]
fn blank_init_async_then_real() {
    eprintln!("creating A (about:blank)...");
    let mut a = ObscuraJsRuntime::with_base_url_and_proxy("about:blank", None);
    eprintln!("A ok, running page init...");
    let _ = a.evaluate("globalThis.__obscura_init();");
    eprintln!("A init returned; pumping timers 1s...");
    std::thread::sleep(Duration::from_millis(1000));
    eprintln!("creating B (http url)...");
    let b = ObscuraJsRuntime::with_base_url_and_proxy("http://127.0.0.1:1234/", None);
    eprintln!("B ok");
}
