import json, sys, time
import urllib.request
import websockets

PORT = 9222
BASE = f"http://127.0.0.1:{PORT}"

def targets():
    return json.load(urllib.request.urlopen(f"{BASE}/json"))

async def main():
    # Existing blank page target
    t = json.load(urllib.request.urlopen(f"{BASE}/json"))[0]
    ws_url = t["webSocketDebuggerUrl"]
    async with websockets.connect(ws_url, max_size=64 * 1024 * 1024) as ws:
        init = json.loads(await ws.recv())
        session_id[0] = init.get("sessionId")
        print("init:", init, flush=True)
        tid = [0]
        session_id = [None]
        async def call(method, params=None):
            tid[0] += 1
            p = dict(params or {})
            if session_id[0]:
                p["sessionId"] = session_id[0]
            await ws.send(json.dumps({"id": tid[0], "method": method, "params": p}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("method") == "Target.attachedToTarget":
                    session_id[0] = msg["params"]["sessionId"]
                if msg.get("id") == tid[0]:
                    return msg

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Page.navigate", {"url": "http://127.0.0.1:8123/big.html"})
        time.sleep(10)

        async def click(x, y):
            await call("Input.dispatchMouseEvent", {
                "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1,
            })
            await call("Input.dispatchMouseEvent", {
                "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1,
            })

        async def evals(js):
            r = await call("Runtime.evaluate", {"expression": js, "returnByValue": True})
            return r.get("result", {}).get("result", {}).get("value")

        # element bounding boxes via DOM.getBoxForNode-ish: use Runtime.evaluate
        async def center(sel):
            r = await evals(
                "(function(){var e=document.querySelector(%s);if(!e)return null;"
                "var r=e.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2];})()" % json.dumps(sel))
            return r

        print("raw:", json.dumps(await call("Runtime.evaluate", {"expression": "1+1", "returnByValue": True}), default=str)[:400], flush=True)
        print("state:", await evals("JSON.stringify({url:location.href,rows:document.querySelectorAll('.el-table__row').length,vue:!!document.querySelector('#app').__vue__})"), flush=True)

        # 1. date picker
        c = await center(".el-date-editor input")
        print("date picker at", c, flush=True)
        if c:
            await click(c[0], c[1])
            time.sleep(1)
            print("panel:", await evals("document.querySelectorAll('.el-picker-panel').length"), flush=True)

        # 2. single select dropdown
        c = await center(".el-select")
        print("select at", c, flush=True)
        if c:
            await click(c[0], c[1])
            time.sleep(1)
            print("dropdown items:", await evals("document.querySelectorAll('.el-select-dropdown__item').length"), flush=True)

        # 3. cascader
        c = await center(".el-cascader")
        print("cascader at", c, flush=True)
        if c:
            await click(c[0], c[1])
            time.sleep(1)
            print("cascader nodes:", await evals("document.querySelectorAll('.el-cascader-node').length"), flush=True)

        # 4. expand tree nodes in cascader
        r = await evals(
            "(function(){var nodes=document.querySelectorAll('.el-cascader-node');"
            "nodes[0].dispatchEvent(new MouseEvent('click',{bubbles:true}));"
            "nodes[0].querySelector('.el-cascader-node__label').dispatchEvent(new MouseEvent('click',{bubbles:true}));"
            "return document.querySelectorAll('.el-cascader-node').length;})()")
        print("cascader after expand:", r, flush=True)
        time.sleep(1)

        # 5. screenshot
        r = await call("Page.captureScreenshot", {"format": "png"})
        data = r.get("result", {}).get("data")
        print("screenshot bytes:", len(data or ""), flush=True)
        import base64
        if data:
            open("/tmp/cdp-big.png", "wb").write(base64.b64decode(data))
            print("saved /tmp/cdp-big.png", flush=True)

asyncio_run = None
import asyncio
asyncio.run(main())
