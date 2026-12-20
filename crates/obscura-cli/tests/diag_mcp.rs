use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn diag_mcp_child() {
    let bin = std::env::var("OBSCURA_BIN").expect("set OBSCURA_BIN");
    let mut child = Command::new(&bin)
        .args(["mcp"])
        .env("OBSCURA_ALLOW_PRIVATE_NETWORK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();

    let msg = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
    stdin.write_all(msg.as_bytes()).unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let mut out = String::new();
    let mut err = String::new();
    let mut so = BufReader::new(stdout);
    let mut se = BufReader::new(stderr);
    so.read_line(&mut out).unwrap();
    se.read_to_string(&mut err).unwrap();

    eprintln!("STDOUT: {out}");
    eprintln!("STDERR: {err}");
    eprintln!("EXIT: {:?}", child.try_wait().unwrap());
}
