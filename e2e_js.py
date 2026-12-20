import subprocess, threading, socket, json, time, os

PAGE = "<html><head><title>Example Domain</title></head><body><h1>Hello Obscura</h1><p id='para'>content-123</p><script>window.__mark = 42;</script></body></html>"

srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0)); srv.listen(1); PORT = srv.getsockname()[1]
def serve():
    while True:
        try:
            c, _ = srv.accept(); c.recv(65536)
            body = PAGE.encode()
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: " + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
            c.close()
        except Exception: break
threading.Thread(target=serve, daemon=True).start(); time.sleep(0.2)

msgs = [
    {"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}},
    {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"browser_navigate","arguments":{"url":"http://127.0.0.1:%d/" % PORT}}},
    {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_evaluate","arguments":{"expression":"JSON.stringify({mark: window.__mark, para: document.getElementById('para').textContent, h1: document.querySelector('h1').textContent})"}}},
]
env = dict(os.environ); env["OBSCURA_ALLOW_PRIVATE_NETWORK"] = "1"
p = subprocess.run(["./target/debug/obscura.exe","mcp"], input=("\n".join(json.dumps(m) for m in msgs) + "\n").encode(), capture_output=True, timeout=60, env=env, cwd="D:/systool/obscura")
srv.close()
print("exit:", p.returncode)
out = p.stdout.decode(errors="replace")
for line in out.splitlines():
    try:
        d = json.loads(line)
    except Exception:
        continue
    if d.get("id") == 2:
        r = d.get("result", {})
        texts = [c.get("text","") for c in r.get("content", [])]
        print("JS RESULT:", " | ".join(texts)[:300])
        break
