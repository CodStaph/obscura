import json, asyncio, websockets

async def main():
    async with websockets.connect("ws://127.0.0.1:9222/devtools/page/page-1",
                                  max_size=64*1024*1024, open_timeout=10) as ws:
        for i in range(3):
            try:
                msg = json.loads(await asyncio.wait_for(ws.recv(), 8))
                print(f"msg{i}:", json.dumps(msg)[:200], flush=True)
            except asyncio.TimeoutError:
                print(f"msg{i}: TIMEOUT", flush=True)
                break
        await ws.send(json.dumps({"id": 99, "method": "Runtime.evaluate",
                                  "params": {"expression": "1+1", "returnByValue": True}}))
        try:
            print("resp:", json.dumps(json.loads(await asyncio.wait_for(ws.recv(), 8)))[:200], flush=True)
        except asyncio.TimeoutError:
            print("resp: TIMEOUT", flush=True)

asyncio.run(main())
