"""Settings page + JSON API (/settings, /api/*) on the local server.

Security (mandatory, every /api request and the token-bearing /settings page):
- ``Host`` must be ``127.0.0.1:<port>`` or ``localhost:<port>`` (anti DNS-rebinding),
- /api: ``X-TuxThing-Token`` (second offered subprotocol on the mirror WebSocket)
  must equal the per-process token (constant time),
- if an ``Origin`` header is present it must be ``http://127.0.0.1:<port>`` or
  ``http://localhost:<port>``,
- never any CORS headers. Anything else -> 403.
"""

from __future__ import annotations

import asyncio
import collections
import hmac
import html
import logging
import secrets
import time
from typing import Any

from aiohttp import web

from .version import full_version

log = logging.getLogger(__name__)

TOKEN_HEADER = "X-TuxThing-Token"
SCREENSHOT_CACHE_S = 1.0
MACRO_TEST_WAIT_S = 2.0

TOKEN_KEY = web.AppKey("api_token", str)
LOGS_KEY = web.AppKey("api_logs", object)
STATE_KEY = web.AppKey("api_state", dict)

PLACEHOLDER_PAGE = """<!doctype html>
<html><head><meta charset="utf-8"><title>TuxThing settings</title></head>
<body style="font-family:sans-serif;background:#111;color:#eee;padding:2em">
<h1>TuxThing</h1><p>The settings UI isn't installed (web/settings/index.html is missing).</p>
</body></html>
"""

SECURITY_HEADERS = {
    "Cache-Control": "no-store",
    "X-Frame-Options": "DENY",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    "Content-Security-Policy": "frame-ancestors 'none'",
}


# ------------------------------------------------------------------ log ring
class LogBuffer(logging.Handler):
    """Keeps the last ``capacity`` formatted log lines in memory."""

    def __init__(self, capacity: int = 1000) -> None:
        super().__init__(level=logging.DEBUG)
        self.lines: collections.deque[str] = collections.deque(maxlen=capacity)
        self.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(name)s: %(message)s"))

    def emit(self, record: logging.LogRecord) -> None:
        try:
            self.lines.append(self.format(record))
        except Exception:
            self.handleError(record)

    def tail(self, n: int) -> list[str]:
        n = max(0, min(n, len(self.lines)))
        return list(self.lines)[-n:] if n else []


LOG_BUFFER = LogBuffer()


def install_log_buffer(level: int = logging.INFO) -> LogBuffer:
    """Attach the global ring buffer to the root logger (idempotent)."""
    root = logging.getLogger()
    if LOG_BUFFER not in root.handlers:
        LOG_BUFFER.setLevel(level)
        root.addHandler(LOG_BUFFER)
    return LOG_BUFFER


# ------------------------------------------------------------------ security
def _server_port(request: web.Request) -> int | None:
    transport = request.transport
    sock = transport.get_extra_info("sockname") if transport is not None else None
    if isinstance(sock, (tuple, list)) and len(sock) >= 2:
        return int(sock[1])
    return None


def host_ok(request: web.Request) -> bool:
    port = _server_port(request)
    host = request.headers.get("Host", "")
    return port is not None and host in (f"127.0.0.1:{port}", f"localhost:{port}")


def origin_ok(request: web.Request) -> bool:
    origin = request.headers.get("Origin")
    if origin is None:
        return True
    port = _server_port(request)
    return port is not None and origin in (f"http://127.0.0.1:{port}", f"http://localhost:{port}")


def token_ok(request: web.Request) -> bool:
    given = request.headers.get(TOKEN_HEADER, "")
    if request.path == "/api/device/mirror":
        # Browser WebSockets cannot set custom headers. Never put credentials in URLs
        # or echo them as the selected protocol.
        protocol, _, given = request.headers.get("Sec-WebSocket-Protocol", "").partition(",")
        if protocol != "tuxthing":
            return False
        given = given.strip()
    return hmac.compare_digest(given.encode(), request.app[TOKEN_KEY].encode())


def _forbidden(why: str) -> web.Response:
    log.warning("api: forbidden (%s)", why)
    return web.json_response({"error": "forbidden"}, status=403)


@web.middleware
async def security_middleware(request: web.Request, handler):
    path = request.path
    if path.startswith("/api/") or path == "/api":
        if not host_ok(request):
            return _forbidden("bad Host")
        if not origin_ok(request):
            return _forbidden("foreign Origin")
        if not token_ok(request):
            return _forbidden("missing/wrong token")
    elif path == "/settings" or path == "/settings/":
        # The page embeds the token: never hand it to a rebinding hostname or a framing origin.
        if not host_ok(request) or not origin_ok(request):
            return _forbidden("bad Host/Origin for /settings")
    resp = await handler(request)
    # Belt and braces: no CORS, ever.
    for h in [h for h in resp.headers if h.lower().startswith("access-control-")]:
        if path.startswith("/api") or path.startswith("/settings"):
            del resp.headers[h]
    return resp


# ------------------------------------------------------------------ helpers
def _hub(request: web.Request):
    from .server import HUB_KEY

    return request.app[HUB_KEY]


async def _json_body(request: web.Request) -> Any:
    try:
        return await request.json()
    except Exception:
        raise web.HTTPBadRequest(
            text='{"error": "invalid JSON"}', content_type="application/json"
        ) from None


def _device_status(hub) -> dict:
    dm = hub.device
    out: dict[str, Any] = {"connected": False, "serial": None, "transport": None}
    if dm is None:
        return out
    status_fn = getattr(dm, "status", None)
    if callable(status_fn):
        try:
            st = status_fn()
            if isinstance(st, dict):
                out.update(st)
                out["connected"] = bool(out.get("connected", getattr(dm, "connected", False)))
                return out
        except Exception as e:
            log.debug("device status failed: %s", e)
    out["connected"] = bool(getattr(dm, "connected", False))
    for attr in ("serial", "transport", "brightness"):
        v = getattr(dm, attr, None)
        if v is not None and not callable(v):
            out[attr] = v
    return out


async def _maybe_await(v):
    if asyncio.iscoroutine(v) or isinstance(v, asyncio.Future):
        return await v
    return v


# ------------------------------------------------------------------ handlers
async def settings_page(request: web.Request) -> web.Response:
    from .server import WEB_DIR_KEY

    token = request.app[TOKEN_KEY]
    path = request.app[WEB_DIR_KEY] / "settings" / "index.html"
    try:
        page = path.read_text(errors="replace")
    except OSError:
        page = PLACEHOLDER_PAGE
    meta = f'<meta name="tuxthing-token" content="{html.escape(token, quote=True)}">'
    safe = html.escape(token, quote=True)
    if 'content="__TUXTHING_TOKEN__"' in page:  # web/settings/index.html's placeholder meta
        page = page.replace('content="__TUXTHING_TOKEN__"', f'content="{safe}"', 1)
    elif "{{TUXTHING_TOKEN}}" in page:
        page = page.replace("{{TUXTHING_TOKEN}}", safe)
    elif "<head>" in page:
        page = page.replace("<head>", "<head>\n" + meta, 1)
    else:
        page = meta + page
    return web.Response(text=page, content_type="text/html", headers=SECURITY_HEADERS)


async def api_status(request: web.Request) -> web.Response:
    hub = _hub(request)
    state = hub.build_state()
    return web.json_response(
        {
            "version": full_version(),
            "uptime_s": int(time.monotonic() - hub.started_at),
            "device": _device_status(hub),
            "players": state["players"],
            "current_player": state["player"],
            "pinned": state["pinned"],
            "volume": state["volume"],
            "mic": state["mic"],
            "clients": len(hub.conns),
        }
    )


async def api_get_config(request: web.Request) -> web.Response:
    return web.json_response(_hub(request).settings.data)


async def api_put_config(request: web.Request) -> web.Response:
    hub = _hub(request)
    body = await _json_body(request)
    if not isinstance(body, dict):
        return web.json_response({"error": "expected a JSON object"}, status=400)
    try:
        cfg, warnings = hub.settings.update(body)
    except OSError as e:
        return web.json_response({"error": f"cannot save config: {e}"}, status=500)
    for w in warnings:
        log.info("config PUT: %s", w)
    return web.json_response(cfg)


async def api_get_macros(request: web.Request) -> web.Response:
    hub = _hub(request)
    if hub.macros is None:
        return web.json_response({"error": "macros unavailable"}, status=501)
    return web.json_response(hub.macros.to_api())


async def api_put_macros(request: web.Request) -> web.Response:
    hub = _hub(request)
    if hub.macros is None:
        return web.json_response({"error": "macros unavailable"}, status=501)
    body = await _json_body(request)
    try:
        return web.json_response(hub.macros.save_api(body))
    except ValueError as e:
        return web.json_response({"error": str(e)}, status=400)
    except OSError as e:
        return web.json_response({"error": f"cannot save macros: {e}"}, status=500)


async def api_test_macro(request: web.Request) -> web.Response:
    hub = _hub(request)
    if hub.macros is None:
        return web.json_response({"error": "macros unavailable"}, status=501)
    try:
        slot = int(request.match_info["slot"])
    except ValueError:
        return web.json_response({"error": "bad slot"}, status=400)
    msgs: list[dict] = []
    failed = asyncio.Event()

    async def report(msg: dict) -> None:
        msgs.append(msg)
        if msg.get("phase") == "failed" or msg.get("type") == "toast":
            failed.set()

    if request.can_read_body:
        body = await _json_body(request)
        if not isinstance(body, dict) or not isinstance(body.get("expected"), str):
            return web.json_response({"error": "expected a saved command"}, status=400)
        try:
            started = await hub.macros.run(slot, report, expected=body["expected"])
        except ValueError as e:
            return web.json_response({"error": str(e)}, status=409)
    else:
        started = await hub.macros.run(slot, report)
    if started:
        # Give quick failures (typo, missing binary) a moment to show up.
        try:
            await asyncio.wait_for(failed.wait(), MACRO_TEST_WAIT_S)
        except asyncio.TimeoutError:
            pass
    last = msgs[-1] if msgs else {"type": "toast", "text": f"Macro {slot} not set"}
    if last.get("type") == "toast":
        return web.json_response({"phase": "not_set", "message": last.get("text", "")})
    out = {"phase": last["phase"]}
    if "code" in last:
        out["code"] = last["code"]
    return web.json_response(out)


async def api_mics(request: web.Request) -> web.Response:
    hub = _hub(request)
    if hub.mic is None or not hasattr(hub.mic, "list_sources"):
        return web.json_response([])
    try:
        return web.json_response(await hub.mic.list_sources())
    except Exception as e:
        log.warning("listing mics failed: %s", e)
        return web.json_response({"error": str(e)}, status=500)


async def api_logs(request: web.Request) -> web.Response:
    buf = request.app[LOGS_KEY]
    try:
        n = int(request.query.get("n", "200"))
    except ValueError:
        n = 200
    n = max(1, min(1000, n))
    return web.json_response({"lines": buf.tail(n)})


async def api_screenshot(request: web.Request) -> web.Response:
    hub = _hub(request)
    fn = getattr(hub.device_module, "screenshot", None)
    if fn is None:
        return web.json_response({"error": "screenshots unavailable"}, status=501)
    if hub.device is None or not getattr(hub.device, "connected", False):
        return web.json_response({"error": "no device connected"}, status=404)
    st = request.app[STATE_KEY]
    async with st["shot_lock"]:
        if st["shot"] is None or time.monotonic() - st["shot_at"] >= SCREENSHOT_CACHE_S:
            try:
                png = await _maybe_await(fn())
            except Exception as e:
                log.warning("screenshot failed: %s", e)
                png = None
            st["shot"], st["shot_at"] = png, time.monotonic()
        png = st["shot"]
    if not png:
        return web.json_response({"error": "no screenshot"}, status=404)
    return web.Response(body=png, content_type="image/png", headers={"Cache-Control": "no-store"})


class Mirror:
    """One device stream, with a single pending frame per viewer."""

    def __init__(self, hub):
        self.hub = hub
        self.viewers = {}
        self.latest = None
        self.task = None

    def publish(self, frame):
        self.latest = frame
        for queue in self.viewers.values():
            if queue.full():
                queue.get_nowait()
            queue.put_nowait(frame)

    async def capture(self):
        try:
            await self.hub.device_module.screencast(self.publish)
        except Exception as exc:
            log.debug("mirror unavailable: %s", exc)
        self.publish(None)

    async def send(self, ws, queue):
        try:
            while (frame := await queue.get()) is not None:
                await ws.send_bytes(frame)
                await asyncio.sleep(0.2)
        finally:
            await ws.close()

    async def watch(self, request):
        ws = web.WebSocketResponse(protocols=("tuxthing",), heartbeat=15)
        await ws.prepare(request)
        if not getattr(self.hub.device, "connected", False):
            await ws.close(code=4004)
            return ws
        queue = asyncio.Queue(maxsize=1)
        self.viewers[ws] = queue
        if self.task is None or self.task.done():
            self.task = asyncio.create_task(self.capture())
        elif self.latest is not None:
            queue.put_nowait(self.latest)
        sender = asyncio.create_task(self.send(ws, queue))
        try:
            async for _ in ws:
                break  # receive-only for clients
        finally:
            del self.viewers[ws]
            sender.cancel()
            pending = [sender]
            if not self.viewers and self.task is not None:
                task, self.task = self.task, None
                self.latest = None
                task.cancel()
                pending.append(task)
            await asyncio.shield(asyncio.gather(*pending, return_exceptions=True))
        return ws

    async def shutdown(self, app):
        await asyncio.gather(*(ws.close() for ws in list(self.viewers)))


DEVICE_ACTIONS = {
    "reinstall": ("install_loader", "Loader re-installed"),
    "restore-stock": ("restore_stock_daemons", "Stock daemons restored"),
    "disable-stock": ("disable_stock_daemons", "Stock daemons disabled"),
    "reboot": ("reboot", "Rebooting the Car Thing"),
}


async def api_device_action(request: web.Request) -> web.Response:
    from .server import call_kwargs

    hub = _hub(request)
    action = request.match_info["action"]
    if action not in DEVICE_ACTIONS:
        return web.json_response({"error": "unknown action"}, status=404)
    fname, ok_msg = DEVICE_ACTIONS[action]
    fn = getattr(hub.device_module, fname, None)
    if fn is None:
        return web.json_response({"ok": False, "message": f"device.{fname} is unavailable"}, status=501)
    args: list = []
    kwargs: dict = {}
    if action == "reinstall":
        args = [hub.port]
        d = hub.settings.data["device"]
        kwargs = call_kwargs(fn, {"sleep_after_s": d["sleep_after_min"] * 60, "wake_for_s": d["wake_for_s"]})
    log.info("api: device %s", action)
    async with hub.device_lock:
        try:
            await _maybe_await(fn(*args, **kwargs))
        except Exception as e:
            log.warning("device %s failed: %s", action, e)
            return web.json_response({"ok": False, "message": str(e) or type(e).__name__})
    return web.json_response({"ok": True, "message": ok_msg})


# ------------------------------------------------------------------ discord
DISCORD_NOT_CONFIGURED = "Discord is not enabled or has no client id"


def _is_discord_error(e: BaseException) -> bool:
    try:
        from .discord import DiscordError
    except Exception:  # module missing/broken: match by name
        return any(c.__name__ == "DiscordError" for c in type(e).__mro__)
    return isinstance(e, DiscordError)


def _keyring_available(voice) -> bool:
    v = getattr(voice, "keyring", None) if voice is not None else None
    if callable(v):
        try:
            v = v()
        except Exception:
            v = None
    if isinstance(v, bool):
        return v
    import shutil

    return shutil.which("secret-tool") is not None


async def api_discord(request: web.Request) -> web.Response:
    hub = _hub(request)
    voice = hub.discord
    out: dict[str, Any] = {"state": "off", "inCall": False, "error": None}
    if voice is not None:
        try:
            st = voice.status()
            if isinstance(st, dict):
                out.update(st)
        except Exception as e:
            log.debug("discord status failed: %s", type(e).__name__)
    d = hub.settings.data.get("discord") or {}
    out.update(
        enabled=bool(d.get("enabled")),
        demo=bool(d.get("demo")),
        configured=hub.discord_configured(),
        keyring=_keyring_available(voice),
    )
    return web.json_response(out)


async def api_discord_connect(request: web.Request) -> web.Response:
    hub = _hub(request)
    async with hub.discord_lock:
        voice = hub.discord
        if voice is None:
            return web.json_response({"ok": False, "message": DISCORD_NOT_CONFIGURED})
        log.info("api: discord connect")
        try:
            await voice.authorize()
        except Exception as e:
            if _is_discord_error(e):
                return web.json_response({"ok": False, "message": str(e) or "Discord refused"})
            log.warning("discord authorize failed (%s)", type(e).__name__)
            return web.json_response({"ok": False, "message": "Connecting to Discord failed"})
    return web.json_response({"ok": True, "message": "Connected to Discord"})


async def api_discord_disconnect(request: web.Request) -> web.Response:
    hub = _hub(request)
    voice = hub.discord
    if voice is None:
        return web.json_response({"ok": False, "message": DISCORD_NOT_CONFIGURED})
    log.info("api: discord disconnect")
    try:
        async with hub.discord_lock:  # a running authorize() must not save a token after forget()
            await _maybe_await(voice.forget())
    except Exception as e:
        if _is_discord_error(e):
            return web.json_response({"ok": False, "message": str(e) or "Discord refused"})
        log.warning("discord forget failed (%s)", type(e).__name__)
        return web.json_response({"ok": False, "message": "Disconnecting failed"})
    return web.json_response({"ok": True, "message": "Disconnected; the saved Discord login was removed"})


def setup(app: web.Application, hub, token: str | None = None, log_buffer: LogBuffer | None = None) -> str:
    """Register /settings and /api/* on ``app``. Returns the token."""
    token = token or secrets.token_urlsafe(32)
    app[TOKEN_KEY] = token
    app[LOGS_KEY] = log_buffer if log_buffer is not None else LOG_BUFFER
    app[STATE_KEY] = {"shot": None, "shot_at": 0.0, "shot_lock": asyncio.Lock()}
    app.middlewares.append(security_middleware)
    r = app.router
    r.add_get("/settings", settings_page)
    r.add_get("/settings/", settings_page)
    r.add_get("/api/status", api_status)
    r.add_get("/api/config", api_get_config)
    r.add_put("/api/config", api_put_config)
    r.add_get("/api/macros", api_get_macros)
    r.add_put("/api/macros", api_put_macros)
    r.add_post("/api/macros/test/{slot}", api_test_macro)
    r.add_get("/api/mics", api_mics)
    r.add_get("/api/logs", api_logs)
    r.add_get("/api/discord", api_discord)
    r.add_post("/api/discord/connect", api_discord_connect)
    r.add_post("/api/discord/disconnect", api_discord_disconnect)
    r.add_get("/api/device/screenshot", api_screenshot)
    mirror = Mirror(hub)
    r.add_get("/api/device/mirror", mirror.watch)
    app.on_shutdown.append(mirror.shutdown)
    r.add_post("/api/device/{action}", api_device_action)
    return token
