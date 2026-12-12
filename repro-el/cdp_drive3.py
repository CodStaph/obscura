import json, asyncio, time, base64
import websockets

async def main():
    async with websockets.connect("ws://127.0.0.1:9222/devtools/browser",
                                  max_size=64*1024*1024, open_timeout=10) as ws:
        tid = [0]
        sessions = []
        async def call(method, params=None, session=None):
            tid[0] += 1
            p = dict(params or {})
            if session: p["sessionId"] = session
            await ws.send(json.dumps({"id": tid[0], "method": method, "params": p}))
            while True:
                msg = json.loads(await asyncio.wait_for(ws.recv(), 30))
                if msg.get("method") == "Target.attachedToTarget":
                    sessions.append(msg["params"]["sessionId"])
                if msg.get("id") == tid[0]:
                    return msg

        r = await call("Target.createTarget", {"url": "about:blank"})
        target_id = r["result"]["targetId"]
        session = sessions[-1]
        print("target:", target_id, "session:", session, flush=True)

        async def evals(js):
            r = await call("Runtime.evaluate", {"expression": js, "returnByValue": True}, session=session)
            if "error" in r: return f"ERR {r['error']}"
            return r.get("result", {}).get("result", {}).get("value")

        await call("Page.enable", {}, session=session)
        await call("Runtime.enable", {}, session=session)
        await call("Page.navigate", {"url": "http://127.0.0.1:8123/big.html"}, session=session)
        time.sleep(12)
        print("state:", await evals("JSON.stringify({rows:document.querySelectorAll('.el-table__row').length})"), flush=True)

        async def center(sel):
            return await evals(
                "(function(){var e=document.querySelector(%s);if(!e)return null;"
                "var r=e.getBoundingClientRect();return [Math.round(r.x+r.width/2),Math.round(r.y+r.height/2)];})()" % json.dumps(sel))

        async def click(x, y):
            await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1}, session=session)
            await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1}, session=session)

        for name, sel in [("date-picker", ".el-date-editor input"),
                          ("select", ".el-select .el-input__inner"),
                          ("cascader", ".el-cascader .el-input__inner")]:
            c = await center(sel)
            print(name, "at", c, flush=True)
            if c and isinstance(c, list):
                await click(c[0], c[1])
                await asyncio.sleep(1.5)
                counts = await evals(
                    "(function(){return JSON.stringify({panel:document.querySelectorAll('.el-picker-panel').length,"
                    "items:document.querySelectorAll('.el-select-dropdown__item').length,"
                    "cascader:document.querySelectorAll('.el-cascader-node').length})})()")
                print(name, "counts:", counts, flush=True)

        r = await evals(
            "(function(){var n=document.querySelector('.el-cascader-node__label');"
            "if(n){n.dispatchEvent(new MouseEvent('click',{bubbles:true}));}"
            "return document.querySelectorAll('.el-cascader-node').length;})()")
        print("cascader after expand:", r, flush=True)
        await asyncio.sleep(1)

        r = await call("Page.captureScreenshot", {"format": "png"}, session=session)
        data = r.get("result", {}).get("data")
        print("screenshot bytes:", len(data or ""), flush=True)
        if data:
            open("cdp-big.png", "wb").write(base64.b64decode(data))
            print("saved cdp-big.png", flush=True)

asyncio.run(main())
