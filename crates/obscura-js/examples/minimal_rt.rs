use obscura_js::runtime::ObscuraJsRuntime;

fn main() {
    let url = std::env::args().nth(1).unwrap_or_else(|| "http://127.0.0.1:1234/".into());
    eprintln!("creating runtime with {url}...");
    let rt = ObscuraJsRuntime::with_base_url_and_proxy(&url, None);
    eprintln!("OK");
}
