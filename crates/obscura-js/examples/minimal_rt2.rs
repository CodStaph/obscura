use obscura_js::runtime::ObscuraJsRuntime;

fn main() {
    let a = ObscuraJsRuntime::with_base_url_and_proxy("about:blank", None);
    eprintln!("A ok");
    let b = ObscuraJsRuntime::with_base_url_and_proxy("http://127.0.0.1:1234/", None);
    eprintln!("B ok");
}
