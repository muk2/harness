import asyncio, json, sys, urllib.request, websockets

BASE = sys.argv[1]          # http://127.0.0.1:PORT
WS = BASE.replace("http", "ws") + "/v1/ws"

def rest_post(path, body):
    req = urllib.request.Request(BASE + path, data=json.dumps(body).encode(),
        headers={"content-type": "application/json"}, method="POST")
    return json.load(urllib.request.urlopen(req))

async def recv_until(ws, pred, timeout=10):
    got = []
    async def loop():
        async for raw in ws:
            m = json.loads(raw)
            got.append(m)
            if pred(m):
                return m
    return await asyncio.wait_for(loop(), timeout), got

async def main():
    # 1) Create a session via REST (what the TUI now does on launch / Ctrl-N).
    sid = rest_post("/v1/sessions", {"title": "live"})["id"]
    print("created session", sid)

    async with websockets.connect(WS) as ws:
        await ws.send(json.dumps({"type": "hello", "protocol": 1, "client": "verify/1"}))
        # welcome
        hi = json.loads(await ws.recv()); assert hi["type"] == "welcome", hi
        await ws.send(json.dumps({"type": "subscribe", "session": sid, "from_seq": 0}))

        # 2) Plain chat turn (mock provider streams a reply).
        await ws.send(json.dumps({"type": "send_message", "session": sid, "content": "hello"}))
        seen = set()
        async def collect(pred, timeout=10):
            async def loop():
                async for raw in ws:
                    m = json.loads(raw)
                    if m.get("type") == "event":
                        seen.add(m["event"]["type"])
                        if pred(m["event"]): return m["event"]
            return await asyncio.wait_for(loop(), timeout)
        await collect(lambda e: e["type"] == "assistant.message")
        assert {"user.message","assistant.delta","assistant.message","usage.updated"} <= seen, seen
        print("chat OK:", sorted(seen))

        # 3) Tool approval gate: request fs.write, expect approval_required, approve, expect finished.
        await ws.send(json.dumps({"type":"send_message","session":sid,
            "content": '/tool fs.write {"path":"live.txt","content":"from-live-test"}'}))
        appr = await collect(lambda e: e["type"] == "tool.approval_required")
        call_id = appr["call_id"]
        print("approval_required for", call_id)
        await ws.send(json.dumps({"type":"approve","session":sid,"call_id":call_id}))
        fin = await collect(lambda e: e["type"] == "tool.finished")
        assert fin["status"] == "ok", fin
        assert "tool.approved" in seen and "tool.started" in seen, seen
        print("tool approve->execute OK:", fin.get("status"))

    print("ALL LIVE CHECKS PASSED")

asyncio.run(main())
