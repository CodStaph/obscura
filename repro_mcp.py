import subprocess, threading, time, socket, json, os

srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
srv.listen(1)
addr = srv.getsockname()
page = "<html><head><title>Example Domain</title></head><body>hi</body></html>"

def serve():
    while True:
        try:
            c, _ = srv.accept()
            data = c.recv(65536)
            body = page.encode()
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: "
                     + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
            c.close()
        except Exception:
            break

threading.Thread(target=serve, daemon=True).start()
time.sleep(0.2)

env = dict(os.environ)
env["OBSCURA_ALLOW_PRIVATE_NETWORK"] = "1"
p = subprocess.Popen(["./target/debug/obscura.exe", "mcp"],
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE, env=env)

def send(o):
    p.stdin.write((json.dumps(o) + "\n").encode())
    p.stdin.flush()

send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
send({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
      "params": {"name": "browser_navigate", "arguments": {"url": "http://%s/" % addr[0]}}})
send({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
      "params": {"name": "browser_evaluate", "arguments": {"expression": "document.title"}}})
try:
    out, err = p.communicate(timeout=20)
except subprocess.TimeoutExpired:
    p.kill()
    out, err = p.communicate()
print("STDOUT:", out.decode(errors="replace")[:800])
print("STDERR:", err.decode(errors="replace")[:1200])
print("RC:", p.returncode)
