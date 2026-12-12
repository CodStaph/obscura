import json, asyncio, websockets

async def main():
    async with websockets.connect("ws://127.0.0.1:9222/devtools/page/page-1",
                                  max_size=64*1024*1024, open_timeout=10) as ws:
        init = json.loads(await asyncio.wait_for(ws.recv(), 10))
        print("INIT:", init, flush=True)
        sid = init.get("sessionId")
        await ws.send(json.dumps({"id": 1, "method": "Runtime.evaluate",
                                  "params": {"expression": "1+1", "returnByValue": True},
                                  "sessionId": sid}))
        try:
            resp = json.loads(await asyncio.wait_for(ws.recv(), 15))
            print("RESP:", json.dumps(resp)[:300], flush=True)
        except asyncio.TimeoutError:
            print("TIMEOUT waiting for response", flush=True)

asyncio.run(main())
