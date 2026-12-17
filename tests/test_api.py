"""Settings API (/settings, /api/*) and live apply of settings."""

import asyncio
import logging
import tomllib

import pytest
from aiohttp import WSServerHandshakeError

from tuxthing import __version__
from tuxthing.api import LogBuffer

from test_server import SPOTIFY, TOKEN, connect, env, recv  # noqa: F401  (fixture)


def hdr(client, token=TOKEN, host=None, origin=None):
    h = {}
    if token is not None:
        h["X-TuxThing-Token"] = token
    if host is not None:
        h["Host"] = host
    if origin is not None:
        h["Origin"] = origin
    return h


def port(client):
    return client.server.port


def no_cors(resp):
    return not [k for k in resp.headers if k.lower().startswith("access-control-")]


# ------------------------------------------------------------------ security
async def test_security_matrix(env):
    c = env["client"]
    p = port(c)
    cases = [
        (hdr(c, token=None), 403),
        (hdr(c, token="wrong-token"), 403),
        (hdr(c, token=""), 403),
        (hdr(c, host=f"evil.example:{p}"), 403),
        (hdr(c, host="127.0.0.1:1"), 403),
        (hdr(c, host=f"127.0.0.1.nip.io:{p}"), 403),
        (hdr(c, origin="http://evil.example"), 403),
        (hdr(c, origin=f"http://127.0.0.1:{p}.evil.example"), 403),
        (hdr(c, origin="null"), 403),
        (hdr(c), 200),
        (hdr(c, host=f"localhost:{p}"), 200),
        (hdr(c, origin=f"http://127.0.0.1:{p}"), 200),
        (hdr(c, host=f"localhost:{p}", origin=f"http://localhost:{p}"), 200),
    ]
    for headers, status in cases:
        r = await c.get("/api/status", headers=headers)
        assert r.status == status, (headers, r.status)
        assert no_cors(r)
    # preflight / other methods are refused too, still without CORS headers
    r = await c.options("/api/config", headers={"Origin": "http://evil.example",
                                                 "Access-Control-Request-Method": "PUT"})
    assert r.status == 403 and no_cors(r)
    r = await c.put("/api/config", json={"knob": {"volume_step": 9}}, headers=hdr(c, token=None))
    assert r.status == 403
    assert env["settings"].data["knob"]["volume_step"] == 2
    r = await c.get("/api/nope", headers=hdr(c, token=None))
    assert r.status == 403  # unknown paths don't leak either


async def test_settings_page_token_and_host_check(env):
    c = env["client"]
    p = port(c)
    r = await c.get("/settings")
    assert r.status == 200
    text = await r.text()
    assert f'<meta name="tuxthing-token" content="{TOKEN}">' in text
    assert "isn't installed" in text  # placeholder: web/settings/index.html missing
    assert r.headers["Cache-Control"] == "no-store" and r.headers["X-Frame-Options"] == "DENY"
    assert no_cors(r)
    r = await c.get("/settings", headers={"Host": f"evil.example:{p}"})
    assert r.status == 403 and TOKEN not in await r.text()
    r = await c.get("/settings", headers={"Origin": "http://evil.example"})
    assert r.status == 403

    settings_dir = env["web"] / "settings"
    settings_dir.mkdir()
    (settings_dir / "index.html").write_text("<!doctype html><html><head><title>S</title></head><body>ui</body></html>")
    (settings_dir / "app.js").write_text("console.log(1)")
    text = await (await c.get("/settings")).text()
    assert text.startswith('<!doctype html><html><head>\n<meta name="tuxthing-token"')
    r = await c.get("/static/settings/app.js")
    assert r.status == 200 and await r.text() == "console.log(1)"


# ------------------------------------------------------------------ endpoints
async def test_status(env):
    c = env["client"]
    ws, _ = await connect(c)
    r = await c.get("/api/status", headers=hdr(c))
    st = await r.json()
    assert st["version"] == __version__
    assert isinstance(st["uptime_s"], int)
    assert st["device"] == {"connected": True, "serial": "SB0000000001", "transport": None}
    assert st["players"] == [{"id": SPOTIFY, "name": "Spotify"}]
    assert st["current_player"]["id"] == SPOTIFY
    assert set(st["volume"]) == {"level", "muted", "target", "playerId", "name", "iconUrl"}
    assert st["mic"] == {"present": True, "muted": False, "name": "USBMIC+"}
    assert st["clients"] == 1
    await ws.close()


async def test_get_put_config(env):
    c = env["client"]
    r = await c.get("/api/config", headers=hdr(c))
    assert (await r.json())["knob"] == {"volume_step": 2, "target": "player"}
    r = await c.put("/api/config", json={"knob": {"volume_step": 99}, "junk": 1}, headers=hdr(c))
    assert r.status == 200
    cfg = await r.json()
    assert cfg["knob"]["volume_step"] == 10 and cfg["mic"]["match"] == "USBMIC+"
    saved = tomllib.loads(env["settings"].path.read_text())
    assert saved["knob"]["volume_step"] == 10
    r = await c.put("/api/config", data="not json", headers=hdr(c))
    assert r.status == 400
    r = await c.put("/api/config", json=[1, 2], headers=hdr(c))
    assert r.status == 400


async def test_macros_get_put_test(env):
    c = env["client"]
    r = await c.get("/api/macros", headers=hdr(c))
    assert await r.json() == {
        "1": {"label": "Fail", "command": "exit 2"},
        "3": {"label": "", "command": ""},
        "4": {"label": "", "command": ""},
    }
    r = await c.put("/api/macros", headers=hdr(c), json={
        "1": {"label": "", "command": ""},  # unset
        "3": {"label": 'Say "hi"', "command": "true"},
        "4": {"label": "Oops", "command": "exit 7"},
    })
    assert r.status == 200
    got = await r.json()
    assert got["1"] == {"label": "", "command": ""}
    assert got["3"] == {"label": 'Say "hi"', "command": "true"}
    on_disk = tomllib.loads(env["macros_path"].read_text())["macros"]
    assert set(on_disk) == {"3", "4"}

    r = await c.post("/api/macros/test/4", headers=hdr(c), json={"expected": "true"})
    assert r.status == 409
    r = await c.post("/api/macros/test/4", headers=hdr(c), json={"expected": "exit 7"})
    assert await r.json() == {"phase": "failed", "code": 7}
    r = await c.post("/api/macros/test/1", headers=hdr(c))
    assert (await r.json())["phase"] == "not_set"
    r = await c.put("/api/macros", headers=hdr(c), json={"2": {"command": "x"}})
    assert r.status == 400
    r = await c.put("/api/macros", headers=hdr(c), json={"3": {"command": 5}})
    assert r.status == 400


async def test_macro_test_started(env):
    c = env["client"]
    env["macros_path"].write_text('[macros.3]\nlabel = "ok"\ncommand = "sleep 3"\n')
    import os

    os.utime(env["macros_path"], ns=(1, 2_000_000_000_000))
    r = await c.post("/api/macros/test/3", headers=hdr(c))
    assert await r.json() == {"phase": "started"}


async def test_mics(env):
    c = env["client"]
    r = await c.get("/api/mics", headers=hdr(c))
    mics = await r.json()
    assert [m["description"] for m in mics] == [
        "Webcam Analog Stereo", "USBMIC+ Analog Stereo",
        "Onboard HD Audio Controller Analog Stereo",
    ]
    assert [m["is_default"] for m in mics] == [False, True, False]
    assert set(mics[0]) == {"name", "description", "is_default", "muted"}


async def test_logs_ring_buffer(env):
    c = env["client"]
    buf: LogBuffer = env["log_buffer"]
    logger = logging.getLogger("tuxthing.testlogs")
    logger.addHandler(buf)
    logger.setLevel(logging.INFO)
    try:
        for i in range(80):
            logger.info("line %d", i)
    finally:
        logger.removeHandler(buf)
    assert len(buf.lines) == 50  # capacity
    r = await c.get("/api/logs?n=3", headers=hdr(c))
    lines = (await r.json())["lines"]
    assert [l.split(": ", 1)[1] for l in lines] == ["line 77", "line 78", "line 79"]
    assert "INFO tuxthing.testlogs" in lines[0]
    r = await c.get("/api/logs?n=bogus", headers=hdr(c))
    assert len((await r.json())["lines"]) == 50


def test_log_buffer_capacity():
    b = LogBuffer(capacity=1000)
    for i in range(1500):
        b.emit(logging.LogRecord("x", logging.INFO, __file__, 1, "m%d", (i,), None))
    assert len(b.lines) == 1000 and b.tail(1)[0].endswith("m1499")
    assert b.tail(0) == []


async def test_screenshot_cached_and_404(env):
    c = env["client"]
    dm = env["device_module"]
    r1 = await c.get("/api/device/screenshot", headers=hdr(c))
    r2 = await c.get("/api/device/screenshot", headers=hdr(c))
    assert r1.status == r2.status == 200
    assert r1.headers["Content-Type"] == "image/png" and await r1.read() == dm.png
    assert dm.calls.count(("screenshot",)) == 1  # cached for >= 1 s
    env["device"].connected = False
    r = await c.get("/api/device/screenshot", headers=hdr(c))
    assert r.status == 404


async def test_mirror_auth_and_disconnect(env):
    c = env["client"]
    path = "/api/device/mirror"
    for token, origin in [("invalid", None), (TOKEN, "http://evil.example")]:
        with pytest.raises(WSServerHandshakeError) as err:
            await c.ws_connect(path, protocols=("tuxthing", token), origin=origin)
        assert err.value.status == 403
    env["device"].connected = False
    ws = await c.ws_connect(path, protocols=("tuxthing", TOKEN))
    assert ws.protocol == "tuxthing"
    await ws.receive(timeout=1)
    assert ws.close_code == 4004


async def test_mirror_shares_capture_and_keeps_last_frame(env):
    c = env["client"]
    streams = []
    stopped = asyncio.Event()

    async def screencast(publish):
        streams.append(publish)
        try:
            publish(b"first")
            await asyncio.Future()
        finally:
            stopped.set()

    env["device_module"].screencast = screencast
    path = "/api/device/mirror"
    a = await c.ws_connect(path, protocols=("tuxthing", TOKEN))
    assert await a.receive_bytes(timeout=1) == b"first"
    b = await c.ws_connect(path, protocols=("tuxthing", TOKEN))
    assert await b.receive_bytes(timeout=1) == b"first"
    assert len(streams) == 1
    await a.close()
    streams[0](b"transient")
    streams[0](b"final")
    assert await b.receive_bytes(timeout=1) == b"final"
    assert not stopped.is_set()
    await b.close()
    await asyncio.wait_for(stopped.wait(), 1)


async def test_device_actions(env):
    c = env["client"]
    dm = env["device_module"]
    for action, call in [
        ("reboot", ("reboot",)),
        ("restore-stock", ("restore_stock_daemons",)),
        ("disable-stock", ("disable_stock_daemons",)),
        ("reinstall", ("install_loader", env["hub"].port, 1800, 30)),
    ]:
        r = await c.post(f"/api/device/{action}", headers=hdr(c))
        body = await r.json()
        assert r.status == 200 and body["ok"] is True and body["message"], action
        assert dm.calls[-1] == call
    dm.fail = "no Car Thing found"
    r = await c.post("/api/device/reinstall", headers=hdr(c))
    assert await r.json() == {"ok": False, "message": "no Car Thing found"}
    r = await c.post("/api/device/explode", headers=hdr(c))
    assert r.status == 404


async def test_device_endpoints_501_when_missing(env):
    c = env["client"]
    env["hub"].device_module = None
    r = await c.post("/api/device/reboot", headers=hdr(c))
    assert r.status == 501 and (await r.json())["ok"] is False
    r = await c.get("/api/device/screenshot", headers=hdr(c))
    assert r.status == 501


# ------------------------------------------------------------------ live apply
async def test_hello_resent_on_change_with_new_config(env):
    c = env["client"]
    ws, hello = await connect(c)
    assert hello["config"]["pages"] == ["nowplaying", "lyrics", "stats"]
    await c.put("/api/config", headers=hdr(c), json={
        "seek": {"step_s": 10}, "idle": {"dim_min": 0}, "features": {"stats": False},
    })
    h = await recv(ws, "hello")
    assert h["config"]["seekStepMs"] == 10000
    assert h["config"]["dimMs"] == 0
    assert h["config"]["pages"] == ["nowplaying", "lyrics"]
    await ws.close()


async def test_volume_step_size_live(env):
    c = env["client"]
    wp = env["wp"]
    env["settings"].update({"knob": {"volume_step": 5}})
    ws, _ = await connect(c)
    await ws.send_json({"type": "volume_step", "id": 1, "steps": 1})
    st = await recv(ws, "state", pred=lambda m: m["volumeAck"] == 1)
    assert st["volume"]["level"] == 45, wp.calls
    assert ["wpctl", "set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "5%+"] in wp.calls
    await ws.close()


async def test_knob_target_system_vs_player(env):
    from test_volume import sink_input

    c, wp, hub = env["client"], env["wp"], env["hub"]
    wp.sink_inputs = [sink_input(846, "Spotify", level=76)]
    ws, _ = await connect(c)
    hub.on_pactl_event("sink-input")
    await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "player")
    env["settings"].update({"knob": {"target": "system"}})
    st = await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "system")
    assert st["volume"]["level"] == 40
    wp.calls.clear()
    await ws.send_json({"type": "volume_step", "id": 1, "steps": 1})
    await recv(ws, "state", pred=lambda m: m["volumeAck"] == 1)
    assert not any(x[0] == "pactl" and x[1].startswith("set-sink-input") for x in wp.calls)
    assert wp.si_level(846) == 76
    env["settings"].update({"knob": {"target": "player"}})
    st = await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "player")
    assert st["volume"]["level"] == 76
    await ws.close()


async def test_lyrics_disabled_never_fetches(env):
    c, api = env["client"], env["lyrics_api"]
    env["settings"].update({"features": {"lyrics": False}})
    ws, _ = await connect(c)
    await ws.send_json({"type": "subscribe", "topics": ["lyrics"]})
    m = await recv(ws, "lyrics")
    assert m == {"type": "lyrics", "trackKey": SPOTIFY + "|Love Affair|UMI", "status": "disabled"}
    p = env["mpris"].players[SPOTIFY]
    p.title = "Other"
    env["mpris"].on_change()
    m = await recv(ws, "lyrics")
    assert m["status"] == "disabled" and m["trackKey"].endswith("|Other|UMI")
    await asyncio.sleep(0.15)
    assert api.calls == []
    # re-enabling fetches for the current track
    env["settings"].update({"features": {"lyrics": True}})
    m = await recv(ws, "lyrics", pred=lambda x: x["status"] == "ok")
    assert m["trackKey"].endswith("|Other|UMI") and len(api.calls) == 1
    # disabling while subscribed tells the client right away
    env["settings"].update({"features": {"lyrics": False}})
    m = await recv(ws, "lyrics")
    assert m["status"] == "disabled"
    await ws.close()


async def test_stats_disabled_never_samples(env):
    from test_stats import FakeNvProc

    c = env["client"]
    env["settings"].update({"features": {"stats": False}})
    ws, _ = await connect(c)
    await ws.send_json({"type": "subscribe", "topics": ["stats"]})
    with pytest.raises(asyncio.TimeoutError):
        await recv(ws, "stats", timeout=0.2)
    assert FakeNvProc.instances == []
    env["settings"].update({"features": {"stats": True}})
    await recv(ws, "stats")
    env["settings"].update({"features": {"stats": False}})
    await asyncio.sleep(0.15)
    assert all(p.killed for p in FakeNvProc.instances)
    assert env["hub"]._stats_task is None
    await ws.close()


async def test_mic_match_live(env):
    c, pactl = env["client"], env["pactl"]
    pactl.default = pactl.sources[0]["name"]  # the webcam is the system default
    ws, _ = await connect(c)
    env["settings"].update({"mic": {"match": ""}})
    st = await recv(ws, "state", pred=lambda m: m["mic"]["name"] == "Webcam Analog Stereo")
    assert st["mic"]["present"] is True
    await ws.close()


async def test_device_settings_push_sleepd_debounced(env):
    dm, hub = env["device_module"], env["hub"]
    for v in (40, 45, 50):
        env["settings"].update({"device": {"sleep_after_min": v, "wake_for_s": 20}})
    await asyncio.sleep(0.2)
    assert [x for x in dm.calls if x[0] == "install_sleepd"] == [("install_sleepd", hub.port, 3000, 20)]
    env["device"].connected = False
    env["settings"].update({"device": {"sleep_after_min": 60}})
    await asyncio.sleep(0.2)
    assert len([x for x in dm.calls if x[0] == "install_sleepd"]) == 1  # not connected -> skipped


async def test_device_settings_old_signature_still_pushes(env):
    calls = []

    async def install_sleepd(port):  # pre-v6 signature
        calls.append(port)

    class Mod:
        pass

    mod = Mod()
    mod.install_sleepd = install_sleepd
    env["hub"].device_module = mod
    env["settings"].update({"device": {"wake_for_s": 60}})
    await asyncio.sleep(0.2)
    assert calls == [env["hub"].port]


async def test_hand_edit_applies_live(env):
    import os

    ws, _ = await connect(env["client"])
    path = env["settings"].path
    path.parent.mkdir(exist_ok=True)
    path.write_text("[knob]\nvolume_step = 7\n")
    os.utime(path, ns=(1, 3_000_000_000_000))
    env["settings"].check_file()  # what the 2 s watcher does
    h = await recv(ws, "hello")
    assert h["config"]["volumeStep"] == 7
    assert env["volume"].step_percent == 7
    await ws.close()


async def test_real_settings_page_gets_exactly_one_real_token(env):
    """web/settings/index.html ships a placeholder meta; it must be filled in place, not duplicated."""
    import pathlib

    real = pathlib.Path(__file__).resolve().parent.parent / "web" / "settings" / "index.html"
    settings_dir = env["web"] / "settings"
    settings_dir.mkdir()
    (settings_dir / "index.html").write_text(real.read_text())
    text = await (await env["client"].get("/settings")).text()
    assert text.count('name="tuxthing-token"') == 1
    assert f'<meta name="tuxthing-token" content="{TOKEN}">' in text
    assert "__TUXTHING_TOKEN__" not in text
