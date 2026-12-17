"""Discord voice wiring in the Hub (/ws discord messages) and /api/discord*.

Uses a fake voice backend with the tuxthing.discord interface; never touches Discord.
"""

import asyncio
import logging
import time
from urllib.parse import quote

import pytest
from aiohttp.test_utils import TestClient, TestServer

from tuxthing.art import ArtCache
from tuxthing.server import HUB_KEY, create_app
from tuxthing.settings import Settings
from tuxthing.volume import Volume

from test_server import TOKEN, FakeMpris, recv
from test_volume import FakeWpctl

try:
    from tuxthing.discord import DiscordError
except Exception:  # agent A's module not there yet: the API matches by class name

    class DiscordError(Exception):
        pass


NO_CAPS = {"selfMute": False, "deafen": False, "leave": False, "move": False}
OFF = {"type": "discord", "status": "off", "call": None, "caps": NO_CAPS}
AVATAR = "https://cdn.discordapp.com/avatars/1/abc.png?size=128"


class FakeVoice:
    def __init__(self, client_id, on_change, avatar_url):
        self.client_id = client_id
        self.on_change = on_change
        self.avatar_url = avatar_url
        self.state = "connected"
        self.call = None
        self.started = asyncio.Event()
        self.cancelled = False
        self.forgotten = False
        self.authorize_error = None
        self.authorize_delay = 0.0
        self.authorizing = 0
        self.max_authorizing = 0
        self.authorized = 0

    async def run(self):
        self.started.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            self.cancelled = True
            raise

    async def authorize(self, timeout=120.0):
        self.authorizing += 1
        self.max_authorizing = max(self.max_authorizing, self.authorizing)
        try:
            await asyncio.sleep(self.authorize_delay)
            if self.authorize_error is not None:
                raise self.authorize_error
            self.authorized += 1
        finally:
            self.authorizing -= 1

    async def forget(self):
        self.forgotten = True
        self.state = "needs_auth"
        self.call = None
        self.on_change()

    def status(self):
        return {"state": self.state, "inCall": self.call is not None, "error": None}

    def message(self):
        return {"type": "discord", "status": "connected" if self.call else "off", "call": self.call}

    def set_call(self, call):
        self.call = call
        self.on_change()


def a_call(speaking=False, avatar=None):
    return {
        "kind": "server", "channel": "General",
        "participants": [{"id": "1", "name": "Alex", "avatarUrl": avatar, "self": False,
                          "muted": False, "deafened": False, "speaking": speaking}],
    }


@pytest.fixture
async def denv(tmp_path):
    web = tmp_path / "web"
    web.mkdir()
    (web / "index.html").write_text("<html>hi</html>")
    voices = []
    factory_error = []

    def factory(client_id, on_change, avatar_url):
        if factory_error:
            raise factory_error[0]
        v = FakeVoice(client_id, on_change, avatar_url)
        voices.append(v)
        return v

    def mock_factory(on_change, avatar_url):
        v = FakeVoice("demo", on_change, avatar_url)
        voices.append(v)
        return v

    async def fake_fetch(url):
        return b"\x89PNG\r\n\x1a\navatar", "image/png"

    settings = Settings(path=tmp_path / "cfg/config.toml")
    volume = Volume(runner=FakeWpctl(0.40))
    app = create_app(
        FakeMpris(), volume, settings=settings, token=TOKEN, web_dir=web,
        art_cache=ArtCache(http_fetcher=fake_fetch),
        debounce=5.0, periodic=3600,  # state broadcasts are slow; discord must not wait for them
        discord_factory=factory, discord_mock_factory=mock_factory,
    )
    client = TestClient(TestServer(app))
    await client.start_server()
    try:
        yield dict(client=client, hub=app[HUB_KEY], settings=settings, voices=voices,
                   factory_error=factory_error)
    finally:
        await client.close()


async def connect_raw(client):
    """Connect and return (ws, [first messages in order])."""
    ws = await client.ws_connect("/ws")
    first = [await asyncio.wait_for(ws.receive_json(), 2) for _ in range(3)]
    return ws, first


async def drain(ws, wait=0.15):
    out = []
    while True:
        try:
            out.append(await asyncio.wait_for(ws.receive_json(), wait))
        except asyncio.TimeoutError:
            return out


async def enable(denv, client_id="123"):
    denv["settings"].update({"discord": {"enabled": True, "client_id": client_id}})
    v = denv["voices"][-1]
    await asyncio.wait_for(v.started.wait(), 1)
    return v


def H(**extra):
    return {"X-TuxThing-Token": TOKEN, **extra}


# ------------------------------------------------------------------ websocket
async def test_disabled_sends_off_right_after_hello(denv):
    ws, first = await connect_raw(denv["client"])
    assert [m["type"] for m in first] == ["hello", "discord", "state"]
    assert first[1] == OFF
    assert denv["voices"] == [] and denv["hub"].discord is None
    # enabled but no client id: still off, factory not called
    denv["settings"].update({"discord": {"enabled": True}})
    msgs = await drain(ws)
    assert denv["voices"] == []
    assert [m for m in msgs if m["type"] == "discord"] == [OFF]  # re-sent after the new hello only
    await ws.close()


async def test_enable_starts_run_and_broadcasts_immediately_coalesced(denv):
    ws, _ = await connect_raw(denv["client"])
    ws2, _ = await connect_raw(denv["client"])
    v = await enable(denv, "987654321")
    assert v.client_id == "987654321" and denv["hub"].discord is v
    await drain(ws), await drain(ws2)

    loop = asyncio.get_running_loop()
    t0 = loop.time()
    v.call = a_call(speaking=False)
    v.on_change()
    v.call = a_call(speaking=True)
    v.on_change()
    v.on_change()  # three changes in one iteration -> one message
    for w in (ws, ws2):
        msg = await recv(w, "discord", timeout=1)
        assert msg == {"type": "discord", "status": "connected", "call": a_call(speaking=True), "caps": NO_CAPS}
    assert loop.time() - t0 < 0.25  # no broadcast debounce (debounce is 5 s here)
    assert [m for m in await drain(ws) if m["type"] == "discord"] == []
    # unchanged message is not re-broadcast
    v.on_change()
    assert [m for m in await drain(ws) if m["type"] == "discord"] == []
    # a new client gets the current call right after hello
    ws3, first = await connect_raw(denv["client"])
    assert first[0]["type"] == "hello" and first[1]["call"] == a_call(speaking=True)
    for w in (ws, ws2, ws3):
        await w.close()


async def test_restart_on_client_id_change_and_stop_on_disable(denv):
    ws, _ = await connect_raw(denv["client"])
    v1 = await enable(denv, "111")
    v1.set_call(a_call())
    assert (await recv(ws, "discord", pred=lambda m: m["call"]))["status"] == "connected"

    # unrelated settings change: same instance keeps running
    denv["settings"].update({"knob": {"volume_step": 4}})
    await asyncio.sleep(0.02)
    assert denv["voices"] == [v1] and not v1.cancelled

    v2 = await enable(denv, "222")
    await asyncio.sleep(0.02)
    assert v1.cancelled and denv["hub"].discord is v2 and v2.client_id == "222"
    # the old instance's late change is ignored
    await drain(ws)
    v1.set_call(a_call(speaking=True))
    assert [m for m in await drain(ws) if m["type"] == "discord" and m["call"]] == []

    v2.set_call(a_call())
    await recv(ws, "discord", pred=lambda m: m["call"])
    denv["settings"].update({"discord": {"enabled": False}})
    msgs = await drain(ws)
    assert v2.cancelled and denv["hub"].discord is None
    discord = [m for m in msgs if m["type"] == "discord"]
    # one off broadcast + the one that follows the fresh hello
    assert discord == [OFF, OFF]
    await ws.close()


async def test_factory_failure_keeps_feature_off(denv):
    denv["factory_error"].append(ImportError("no module"))
    ws, _ = await connect_raw(denv["client"])
    denv["settings"].update({"discord": {"enabled": True, "client_id": "5"}})
    msgs = await drain(ws)
    assert denv["hub"].discord is None
    assert all(m == OFF for m in msgs if m["type"] == "discord")
    await ws.close()


async def test_avatar_url_allowed_and_proxied(denv):
    v = await enable(denv)
    url = v.avatar_url(AVATAR)
    assert url == "/art?u=" + quote(AVATAR, safe="")
    assert denv["hub"].art.is_allowed(AVATAR)
    r = await denv["client"].get(url)
    assert r.status == 200 and (await r.read()).startswith(b"\x89PNG")
    r = await denv["client"].get("/art?u=" + quote("https://cdn.discordapp.com/avatars/2/x.png", safe=""))
    assert r.status == 404  # never allowed


async def test_fixed_instance_runs_regardless_of_settings(tmp_path):
    web = tmp_path / "web"
    web.mkdir()
    holder = {}

    def factory(*a):  # must not be used while a fixed instance is set
        raise AssertionError("factory called")

    settings = Settings()
    app = create_app(FakeMpris(), Volume(runner=FakeWpctl(0.4)), settings=settings, token=TOKEN,
                     web_dir=web, debounce=5.0, periodic=3600, discord_factory=factory)
    hub = app[HUB_KEY]
    mock = FakeVoice("0", hub.schedule_discord, hub.discord_avatar_url)
    mock.call = a_call()
    hub.use_discord(mock)
    client = TestClient(TestServer(app))
    await client.start_server()
    try:
        await asyncio.wait_for(mock.started.wait(), 1)
        ws, first = await connect_raw(client)
        assert first[1]["call"] == a_call()
        settings.update({"discord": {"enabled": True, "client_id": "9"}})
        settings.update({"discord": {"enabled": False}})
        await asyncio.sleep(0.02)
        assert hub.discord is mock and not mock.cancelled
        r = await client.get("/api/discord", headers=H())
        assert (await r.json())["configured"] is True
        await ws.close()
    finally:
        await client.close()
    assert mock.cancelled  # stopped on shutdown


# ------------------------------------------------------------------ API
async def test_api_discord_requires_auth(denv):
    c = denv["client"]
    p = c.server.port
    for method, path in [("GET", "/api/discord"), ("POST", "/api/discord/connect"),
                         ("POST", "/api/discord/disconnect")]:
        for headers in ({}, {"X-TuxThing-Token": "nope"}, H(Origin="http://evil.example"),
                        H(Host=f"evil.example:{p}")):
            r = await c.request(method, path, headers=headers)
            assert r.status == 403, (method, path, headers)
            assert not [k for k in r.headers if k.lower().startswith("access-control-")]
    v = await enable(denv)
    assert v.authorized == 0 and not v.forgotten


async def test_api_discord_status(denv, monkeypatch):
    import shutil

    monkeypatch.setattr(shutil, "which", lambda name: "/usr/bin/secret-tool" if name == "secret-tool" else None)
    c = denv["client"]
    r = await c.get("/api/discord", headers=H())
    assert await r.json() == {"state": "off", "inCall": False, "error": None,
                              "enabled": False, "configured": False, "keyring": True,
                              "demo": False}
    v = await enable(denv)
    v.call = a_call()
    v.keyring = False
    r = await c.get("/api/discord", headers=H())
    assert await r.json() == {"state": "connected", "inCall": True, "error": None,
                              "enabled": True, "configured": True, "keyring": False,
                              "demo": False}


async def test_api_connect_and_disconnect(denv):
    c = denv["client"]
    r = await c.post("/api/discord/connect", headers=H())
    body = await r.json()
    assert r.status == 200 and body["ok"] is False and body["message"]
    r = await c.post("/api/discord/disconnect", headers=H())
    assert (await r.json())["ok"] is False

    v = await enable(denv)
    r = await c.post("/api/discord/connect", headers=H())
    assert await r.json() == {"ok": True, "message": "Connected to Discord"}
    assert v.authorized == 1

    v.authorize_error = DiscordError("You declined in Discord")
    r = await c.post("/api/discord/connect", headers=H())
    assert await r.json() == {"ok": False, "message": "You declined in Discord"}

    v.authorize_error = RuntimeError("secret-ish internals")
    r = await c.post("/api/discord/connect", headers=H())
    body = await r.json()
    assert body["ok"] is False and "secret-ish" not in body["message"]

    ws, _ = await connect_raw(c)
    r = await c.post("/api/discord/disconnect", headers=H())
    assert (await r.json())["ok"] is True and v.forgotten
    await ws.close()


async def test_api_connects_are_serialized(denv):
    c = denv["client"]
    v = await enable(denv)
    v.authorize_delay = 0.1
    rs = await asyncio.gather(*(c.post("/api/discord/connect", headers=H()) for _ in range(3)))
    assert [(await r.json())["ok"] for r in rs] == [True, True, True]
    assert v.max_authorizing == 1 and v.authorized == 3


async def test_demo_call_replaces_discord_and_back(denv):
    ws, _ = await connect_raw(denv["client"])
    real = await enable(denv, "123")
    denv["settings"].update({"discord": {"demo": True}})
    await asyncio.sleep(0.02)
    demo = denv["voices"][-1]
    assert real.cancelled and denv["hub"].discord is demo and demo.client_id == "demo"
    demo.set_call(a_call(speaking=True))
    assert (await recv(ws, "discord", pred=lambda m: m["call"]))["call"] == a_call(speaking=True)
    r = await denv["client"].get("/api/discord", headers=H())
    assert (await r.json())["demo"] is True
    # demo works without enabling the real page or an application id
    denv["settings"].update({"discord": {"enabled": False, "client_id": ""}})
    await asyncio.sleep(0.02)
    assert denv["hub"].discord is demo and not demo.cancelled
    denv["settings"].update({"discord": {"demo": False}})
    await asyncio.sleep(0.02)
    assert demo.cancelled and denv["hub"].discord is None
    await ws.close()


# ------------------------------------------------------------------ v7.1 discord_user
ME, ALEX, SAM = "70001", "70002", "70003"


def vol_call():
    def person(pid, name, self_=False):
        return {"id": pid, "name": name, "avatarUrl": None, "self": self_, "muted": False,
                "deafened": False, "speaking": False, "volume": 100, "localMute": False}
    return {"kind": "server", "channel": "General",
            "participants": [person(ME, "Myself Here", True), person(ALEX, "Alex Ample"),
                             person(SAM, "Sam Sample")]}


class VolVoice(FakeVoice):
    def __init__(self, *a):
        super().__init__(*a)
        self.calls = []  # (id, kwargs)
        self.delay = 0.0
        self.error = None
        self.inflight = {}
        self.max_inflight = 0

    async def set_user(self, user_id, *, volume=None, mute=None):
        kw = {k: v for k, v in (("volume", volume), ("mute", mute)) if v is not None}
        self.calls.append((user_id, kw))
        self.inflight[user_id] = self.inflight.get(user_id, 0) + 1
        self.max_inflight = max(self.max_inflight, self.inflight[user_id])
        try:
            await asyncio.sleep(self.delay)
            if self.error is not None:
                raise self.error
        finally:
            self.inflight[user_id] -= 1


@pytest.fixture
async def venv(denv):
    hub = denv["hub"]
    v = VolVoice("123", hub.schedule_discord, hub.discord_avatar_url)
    v.call = vol_call()
    hub.use_discord(v)
    hub.start_discord()
    await asyncio.wait_for(v.started.wait(), 1)
    denv["v"] = v
    return denv


async def wait_for(pred, timeout=2.0):
    deadline = time.monotonic() + timeout
    while not pred():
        assert time.monotonic() < deadline, "condition not met in time"
        await asyncio.sleep(0.01)


async def test_discord_user_validates_and_clamps(venv):
    v = venv["v"]
    ws, _ = await connect_raw(venv["client"])
    bad = [
        {"id": ALEX},                                   # nothing to change
        {"id": ALEX, "volume": "50"}, {"id": ALEX, "volume": True}, {"id": ALEX, "volume": None, "mute": 1},
        {"id": ALEX, "mute": "yes"}, {"id": 70002, "volume": 50}, {"id": "", "volume": 50},
        {"id": ME, "volume": 50}, {"id": ME, "mute": True},  # yourself
        {"id": "99999", "volume": 50},                    # not in the call
    ]
    for m in bad:
        await ws.send_json({"type": "discord_user", **m})
    await ws.send_str('{"type": "discord_user", "id": "70002", "volume": NaN}')
    await asyncio.sleep(0.15)
    assert v.calls == []

    await ws.send_json({"type": "discord_user", "id": ALEX, "volume": 250})
    await wait_for(lambda: len(v.calls) == 1)
    await ws.send_json({"type": "discord_user", "id": ALEX, "volume": -20})
    await wait_for(lambda: len(v.calls) == 2)
    await ws.send_json({"type": "discord_user", "id": SAM, "volume": 72.6, "mute": True})
    await wait_for(lambda: len(v.calls) == 3)
    assert v.calls == [(ALEX, {"volume": 200}), (ALEX, {"volume": 0}), (SAM, {"volume": 73, "mute": True})]
    assert [m for m in await drain(ws) if m["type"] == "toast"] == []
    await ws.close()


async def test_discord_user_ignored_without_call_or_backend(denv):
    ws, _ = await connect_raw(denv["client"])
    await ws.send_json({"type": "discord_user", "id": ALEX, "volume": 50})  # feature off
    await enable(denv)
    await ws.send_json({"type": "discord_user", "id": ALEX, "volume": 50})  # FakeVoice has no set_user, no call
    assert [m for m in await drain(ws) if m["type"] == "toast"] == []
    await ws.close()


async def test_discord_user_coalesces_per_person(venv):
    v = venv["v"]
    v.delay = 0.2
    ws, _ = await connect_raw(venv["client"])
    await ws.send_json({"type": "discord_user", "id": ALEX, "volume": 105})
    await wait_for(lambda: len(v.calls) == 1)
    for vol in (110, 115, 120):  # while the first one is in flight
        await ws.send_json({"type": "discord_user", "id": ALEX, "volume": vol})
    await ws.send_json({"type": "discord_user", "id": ALEX, "mute": True})
    await ws.send_json({"type": "discord_user", "id": SAM, "volume": 90})  # other people are not held up
    await wait_for(lambda: len(v.calls) == 3)
    assert v.calls[1] == (SAM, {"volume": 90})
    await asyncio.sleep(0.35)
    assert v.calls == [(ALEX, {"volume": 105}), (SAM, {"volume": 90}), (ALEX, {"volume": 120, "mute": True})]
    assert v.max_inflight == 1
    await ws.close()


async def test_discord_user_failure_toasts_only_the_sender(venv, caplog):
    caplog.set_level(logging.DEBUG)
    v = venv["v"]
    v.error = DiscordError("That person is not in the call.")
    ws1, _ = await connect_raw(venv["client"])
    ws2, _ = await connect_raw(venv["client"])
    await ws1.send_json({"type": "discord_user", "id": ALEX, "volume": 80})
    toasts1 = [m for m in await drain(ws1, 0.3) if m["type"] == "toast"]
    toasts2 = [m for m in await drain(ws2, 0.1) if m["type"] == "toast"]
    assert toasts1 == [{"type": "toast", "text": "Couldn't change their volume"}]
    assert toasts2 == []

    v.error = RuntimeError(f"boom {ALEX} Alex Ample")
    await ws2.send_json({"type": "discord_user", "id": SAM, "mute": True})
    assert [m for m in await drain(ws2, 0.3) if m["type"] == "toast"] == [
        {"type": "toast", "text": "Couldn't change their volume"}]
    assert [m for m in await drain(ws1, 0.1) if m["type"] == "toast"] == []

    text = caplog.text
    assert "DiscordError" in text and "RuntimeError" in text
    for s in (ME, ALEX, SAM, "Alex Ample", "Sam Sample", "Myself Here", "boom", "not in the call"):
        assert s not in text, s
    await ws1.close()
    await ws2.close()


# ------------------------------------------------------------------ v7.2 call controls
ALL_CAPS = {"selfMute": True, "deafen": True, "leave": True, "move": True}


class CtlVoice(VolVoice):
    def __init__(self, *a):
        super().__init__(*a)
        self.caps = dict(ALL_CAPS)
        self.actions = []
        self.action_error = None
        self.action_delay = 0.0
        self.running = 0
        self.max_running = 0
        self.channels = [{"id": "c2", "name": "Back Room"}, {"id": "c3", "name": "Quiet Corner"}]

    async def _act(self, name, **kw):
        self.actions.append((name, kw))
        self.running += 1
        self.max_running = max(self.max_running, self.running)
        try:
            await asyncio.sleep(self.action_delay)
            if self.action_error is not None:
                raise self.action_error
        finally:
            self.running -= 1

    async def self_voice(self, *, mute=None, deaf=None):
        await self._act("self_voice", **{k: v for k, v in (("mute", mute), ("deaf", deaf)) if v is not None})

    async def leave(self):
        await self._act("leave")

    async def voice_channels(self):
        await self._act("voice_channels")
        return self.channels

    async def move(self, channel_id):
        await self._act("move", channel_id=channel_id)


@pytest.fixture
async def cenv(denv):
    hub = denv["hub"]
    v = CtlVoice("123", hub.schedule_discord, hub.discord_avatar_url)
    v.call = vol_call()
    hub.use_discord(v)
    hub.start_discord()
    await asyncio.wait_for(v.started.wait(), 1)
    denv["v"] = v
    return denv


async def test_caps_in_every_discord_message(cenv):
    v = cenv["v"]
    ws, first = await connect_raw(cenv["client"])
    assert first[1]["caps"] == ALL_CAPS
    v.caps = {"selfMute": 1, "deafen": "yes", "leave": True}  # only literal True counts
    v.set_call(vol_call())
    v.call["channel"] = "Other"
    v.on_change()
    msg = await recv(ws, "discord", pred=lambda m: m["call"] and m["call"]["channel"] == "Other")
    assert msg["caps"] == {"selfMute": False, "deafen": False, "leave": True, "move": False}
    await ws.close()


async def test_call_controls_validate_and_run(cenv):
    v = cenv["v"]
    ws, _ = await connect_raw(cenv["client"])
    for m in [{"type": "discord_self"}, {"type": "discord_self", "mute": 1},
              {"type": "discord_self", "deaf": "yes"}, {"type": "discord_self", "mute": True, "deaf": None, "x": 1},
              {"type": "discord_move"}, {"type": "discord_move", "id": 5},
              {"type": "discord_move", "id": ""}, {"type": "discord_move", "id": "x" * 65}]:
        await ws.send_json(m)
    await wait_for(lambda: len(v.actions) == 1)
    await asyncio.sleep(0.1)
    assert v.actions == [("self_voice", {"mute": True})]

    await ws.send_json({"type": "discord_self", "deaf": False})
    await ws.send_json({"type": "discord_leave"})
    await ws.send_json({"type": "discord_move", "id": "c2"})
    await ws.send_json({"type": "discord_channels"})
    got = await recv(ws, "discord_channels")
    assert got == {"type": "discord_channels", "channels": v.channels}
    assert v.actions[1:] == [("self_voice", {"deaf": False}), ("leave", {}), ("move", {"channel_id": "c2"}),
                             ("voice_channels", {})]
    assert v.max_running == 1  # one at a time
    assert [m for m in await drain(ws) if m["type"] == "toast"] == []
    await ws.close()


async def test_call_controls_need_caps_call_and_server(cenv):
    v = cenv["v"]
    ws, _ = await connect_raw(cenv["client"])
    v.caps = {"selfMute": False, "deafen": False, "leave": False, "move": False}
    for m in [{"type": "discord_self", "mute": True}, {"type": "discord_self", "deaf": True},
              {"type": "discord_leave"}, {"type": "discord_channels"}, {"type": "discord_move", "id": "c2"}]:
        await ws.send_json(m)
    v.caps = {"selfMute": True, "deafen": False, "leave": True, "move": True}
    await ws.send_json({"type": "discord_self", "mute": True, "deaf": True})  # deaf without its cap: all ignored
    dm = vol_call()
    dm["kind"], dm["channel"] = "dm", None
    v.set_call(dm)
    await ws.send_json({"type": "discord_channels"})       # DMs: no move
    await ws.send_json({"type": "discord_move", "id": "c2"})
    v.set_call(None)
    await ws.send_json({"type": "discord_leave"})          # no call
    await ws.send_json({"type": "discord_self", "mute": True})
    await asyncio.sleep(0.2)
    assert v.actions == []
    msgs = await drain(ws)
    assert [m for m in msgs if m["type"] in ("toast", "discord_channels")] == []
    await ws.close()


async def test_call_control_failures_toast_only_the_sender(cenv, caplog):
    caplog.set_level(logging.DEBUG)
    v = cenv["v"]
    v.action_error = RuntimeError(f"boom {ALEX} Back Room")
    ws1, _ = await connect_raw(cenv["client"])
    ws2, _ = await connect_raw(cenv["client"])
    cases = [({"type": "discord_self", "mute": True}, "Couldn't change Discord mute"),
             ({"type": "discord_self", "deaf": True}, "Couldn't change Discord deafen"),
             ({"type": "discord_leave"}, "Couldn't leave the call"),
             ({"type": "discord_channels"}, "Couldn't load channels"),
             ({"type": "discord_move", "id": "c3"}, "Couldn't move")]
    for m, text in cases:
        await ws1.send_json(m)
        msgs = await drain(ws1, 0.3)
        assert [x for x in msgs if x["type"] in ("toast", "discord_channels")] == [{"type": "toast", "text": text}]
    assert [m for m in await drain(ws2, 0.1) if m["type"] == "toast"] == []
    text = caplog.text
    assert "RuntimeError" in text
    for s in (ALEX, "Back Room", "boom", "c3", "Alex Ample"):
        assert s not in text, s
    await ws1.close()
    await ws2.close()


async def test_call_controls_ignored_without_backend_methods(denv):
    ws, _ = await connect_raw(denv["client"])
    v = await enable(denv)  # FakeVoice: no caps, no methods
    v.set_call(vol_call())
    for m in [{"type": "discord_self", "mute": True}, {"type": "discord_leave"},
              {"type": "discord_channels"}, {"type": "discord_move", "id": "c2"}]:
        await ws.send_json(m)
    assert [m for m in await drain(ws, 0.2) if m["type"] in ("toast", "discord_channels")] == []
    await ws.close()
