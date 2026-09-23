"""A FastAPI dev server, for checking what jiyu carries to and from one.

Three things it does that a proxy can get wrong: a page, a WebSocket that
stays open and echoes, and a stream of server-sent events that must arrive
as they are written rather than all at the end.
"""

import asyncio
import itertools

from fastapi import FastAPI, WebSocket, WebSocketDisconnect
from fastapi.responses import HTMLResponse, StreamingResponse

app = FastAPI()

PAGE = """<!doctype html>
<meta charset="utf-8">
<title>FastAPI through jiyu</title>
<h1>FastAPI through jiyu</h1>
<p id="ws">websocket: connecting</p>
<p id="sse">events: waiting</p>
<script type="module">
  const ws = new WebSocket(`wss://${location.host}/ws`)
  ws.onopen = () => ws.send("hello")
  ws.onmessage = (e) => { document.querySelector("#ws").textContent = `websocket: ${e.data}` }
  const events = new EventSource("/events")
  events.onmessage = (e) => { document.querySelector("#sse").textContent = `events: ${e.data}` }
</script>
"""


@app.get("/", response_class=HTMLResponse)
async def page() -> str:
    return PAGE


@app.websocket("/ws")
async def echo(socket: WebSocket) -> None:
    await socket.accept()
    try:
        while True:
            said = await socket.receive_text()
            await socket.send_text(f"echo {said}")
    except WebSocketDisconnect:
        pass


@app.get("/events")
async def events() -> StreamingResponse:
    async def ticks():
        for n in itertools.count(1):
            yield f"data: tick {n}\n\n"
            await asyncio.sleep(1)

    # Nothing may hold these back: the point of the endpoint is that each
    # one reaches the browser when it is written.
    return StreamingResponse(ticks(), media_type="text/event-stream")
