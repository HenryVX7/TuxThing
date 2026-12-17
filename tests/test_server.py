import asyncio
import json
import time
from urllib.parse import quote

import pytest
from aiohttp.test_utils import TestClient, TestServer

from tuxthing.art import ArtCache
from tuxthing.icons import IconResolver
from tuxthing.mpris import PlayerState, now_ms
from tuxthing.server import HUB_KEY, create_app
from tuxthing.volume import Volume

from tuxthing.api import LogBuffer
from tuxthing.lyrics import Lyrics
from tuxthing.settings import Settings
from tuxthing.macros import Macros
from tuxthing.mic import Mic
from tuxthing.stats import NvidiaSmi, Stats

from test_lyrics import FakeApi
from test_mic import FakePactl
from test_stats import FakeNvProc, nv_spawner
from test_volume import FakeWpctl, sink_input

SPOTIFY = "org.mpris.MediaPlayer2.spotify"
VLC = "org.mpris.MediaPlayer2.vlc"
ART = "https://i.example/abc"


class FakeMpris:
    def __init__(self):
        self.on_change = None
        self.players = {}
        self.calls = []
        self.pids = {}  # player id -> owner pid
        self.pid_lookups = 0

    async def owner_pid(self, pid):
        self.pid_lookups += 1
        return self.pids.get(pid)

    def add(self, p):
        self.players[p.id] = p
        if self.on_change:
            self.on_change()

    def remove(self, pid):
        self.players.pop(pid, None)
        if self.on_change:
            self.on_change()

    async def play_pause(self, pid):
        self.calls.append(("play_pause", pid))

    async def next(self, pid):
        self.calls.append(("next", pid))

    async def previous(self, pid):
        self.calls.append(("previous", pid))

    async def seek_to(self, pid, ms):
        self.calls.append(("seek_to", pid, ms))

    async def refresh_all(self):
        pass


class FakeDevice:
    def __init__(self):
        self.calls = []
        self.connected = True
        self.serial = "SB0000000001"

    async def set_backlight(self, on):
        self.calls.append(on)


TOKEN = "test-token"


class FakeDeviceModule:
    """Stands in for tuxthing.device (agent B's functions). Records calls."""

    def __init__(self):
        self.calls = []
        self.png = b"\x89PNG\r\n\x1a\nscreen"
        self.fail = None

    async def install_sleepd(self, port, sleep_after_s=1800, wake_for_s=30):
        self.calls.append(("install_sleepd", port, sleep_after_s, wake_for_s))

    async def install_loader(self, port, sleep_after_s=1800, wake_for_s=30):
        self.calls.append(("install_loader", port, sleep_after_s, wake_for_s))
        if self.fail:
            raise RuntimeError(self.fail)

    async def restore_stock_daemons(self):
        self.calls.append(("restore_stock_daemons",))

    async def disable_stock_daemons(self):
        self.calls.append(("disable_stock_daemons",))

    async def reboot(self):
        self.calls.append(("reboot",))

    async def screenshot(self, serial=None):
        self.calls.append(("screenshot",))
        return self.png


def spotify(**kw):
    d = dict(
        id=SPOTIFY,
        owner=":1.5",
        identity="Spotify",
        desktop_entry="spotify",
        status="Playing",
        title="Love Affair",
        artist="UMI",
        album="Love Language",
        art_url=ART,
        length_us=190_960_000,
        track_id="/com/spotify/track/x",
        position_us=10_000_000,
        position_at=now_ms(),
        rate=1.0,
        can_seek=True,
        can_go_next=True,
        can_go_previous=True,
        can_play_pause=True,
    )
    d.update(kw)
    return PlayerState(**d)


@pytest.fixture
async def env(tmp_path):
    web = tmp_path / "web"
    (web / "css").mkdir(parents=True)
    (web / "index.html").write_text("<html>hi</html>")
    (web / "css/app.css").write_text("body{}")
    (tmp_path / "secret.txt").write_text("nope")

    icon = tmp_path / "share/icons/hicolor/256x256/apps/spotify.png"
    icon.parent.mkdir(parents=True)
    icon.write_bytes(b"\x89PNG\r\n\x1a\nfake")

    fetched = []

    async def fake_fetch(url):
        fetched.append(url)
        return b"\xff\xd8\xffjpegdata", "image/jpeg"

    mpris = FakeMpris()
    mpris.players[SPOTIFY] = spotify()
    wp = FakeWpctl(0.40, delay=0.002)
    volume = Volume(runner=wp)
    await volume.refresh()
    device = FakeDevice()
    pactl = FakePactl()
    mic = Mic(match="USBMIC+", runner=pactl)
    await mic.refresh()
    macros_path = tmp_path / "cfg/macros.toml"
    macros_path.parent.mkdir()
    macros_path.write_text('[macros.1]\nlabel = "Fail"\ncommand = "exit 2"\n')
    macros = Macros(path=macros_path, fail_window=2.0, poll_interval=0.02)
    lyrics_api = FakeApi(get=(200, {"syncedLyrics": "[00:01.00]first\n[00:05.00]second"}), delay=0.02)
    lyrics = Lyrics(fetch_json=lyrics_api)
    proc = tmp_path / "proc"
    proc.mkdir()
    (proc / "stat").write_text("cpu  100 0 100 800 0 0 0 0\n")
    (proc / "meminfo").write_text("MemTotal: 2048000 kB\nMemAvailable: 1024000 kB\n")
    FakeNvProc.instances.clear()
    stats = Stats(proc_root=proc, hwmon_root=tmp_path / "nohwmon", nvidia=NvidiaSmi(spawn=nv_spawner()))
    settings = Settings(path=tmp_path / "cfg/config.toml", data={"mic": {"match": "USBMIC+"}})
    device_module = FakeDeviceModule()
    log_buffer = LogBuffer(capacity=50)
    app = create_app(
        mpris,
        volume,
        device=device,
        settings=settings,
        device_module=device_module,
        log_buffer=log_buffer,
        token=TOKEN,
        sleepd_debounce=0.05,
        web_dir=web,
        art_cache=ArtCache(http_fetcher=fake_fetch),
        icons=IconResolver(data_dirs=[tmp_path / "share"], themes=[], home=tmp_path),
        debounce=0.01,
        periodic=3600,
        mic=mic,
        macros=macros,
        lyrics=lyrics,
        stats=stats,
        lyrics_debounce=0.05,
        stats_interval=0.05,
    )
    client = TestClient(TestServer(app))
    await client.start_server()
    try:
        yield dict(
            client=client, mpris=mpris, wp=wp, volume=volume, device=device,
            hub=app[HUB_KEY], fetched=fetched, pactl=pactl, mic=mic, lyrics_api=lyrics_api,
            settings=settings, device_module=device_module, log_buffer=log_buffer, web=web,
            macros_path=macros_path,
        )
    finally:
        await client.close()


async def recv(ws, type_=None, timeout=2.0, pred=None):
    while True:
        msg = await asyncio.wait_for(ws.receive_json(), timeout)
        if type_ is None or msg["type"] == type_:
            if pred is None or pred(msg):
                return msg


async def connect(client, device=False):
    ws = await client.ws_connect("/ws")
    await ws.send_json({"type": "hello", "device": device})
    hello = await recv(ws, "hello")
    return ws, hello


async def test_health_index_static(env):
    c = env["client"]
    r = await c.get("/health")
    assert r.status == 200 and await r.text() == "ok"
    r = await c.get("/")
    assert r.status == 200 and "hi" in await r.text()
    r = await c.get("/static/css/app.css")
    assert r.status == 200 and await r.text() == "body{}"
    r = await c.get("/static/../secret.txt")
    assert r.status == 404
    r = await c.get("/static/%2e%2e/secret.txt")
    assert r.status == 404
    r = await c.get("/static/nope.js")
    assert r.status == 404


async def test_hello_and_state_shape(env):
    ws, hello = await connect(env["client"])
    assert hello["config"] == {
        "volumeStep": 2, "seekStepMs": 5000, "longPressMs": 600,
        "autoClockMs": 30000, "dimMs": 600000, "seekIdleMs": 5000,
        "pages": ["nowplaying", "lyrics", "stats"],
    }
    assert abs(hello["serverTime"] - now_ms()) < 5000
    st = await recv(ws, "state")
    assert set(st) == {
        "type", "serverTime", "tzOffsetMinutes", "volume", "volumeAck", "players", "pinned", "player", "mic",
    }
    assert st["mic"] == {"present": True, "muted": False, "name": "USBMIC+"}
    assert st["tzOffsetMinutes"] == hello["tzOffsetMinutes"] == time.localtime().tm_gmtoff // 60
    assert st["volume"] == {"level": 40, "muted": False, "target": "system", "playerId": None, "name": "System", "iconUrl": None}
    assert st["volumeAck"] == 0
    assert st["players"] == [{"id": SPOTIFY, "name": "Spotify"}]
    assert st["pinned"] is None
    p = st["player"]
    assert set(p) == {
        "id", "name", "status", "title", "artist", "album", "artUrl", "iconUrl", "lengthMs",
        "positionMs", "positionAt", "rate", "canSeek", "canGoNext", "canGoPrevious", "canPlayPause",
    }
    assert p["id"] == SPOTIFY and p["name"] == "Spotify" and p["status"] == "Playing"
    assert (p["title"], p["artist"], p["album"]) == ("Love Affair", "UMI", "Love Language")
    assert p["artUrl"] == "/art?u=" + quote(ART, safe="")
    assert p["lengthMs"] == 190960
    assert 10000 <= p["positionMs"] < 13000
    assert p["positionAt"] == st["serverTime"]
    assert p["rate"] == 1.0 and p["canSeek"] is True
    await ws.close()


async def test_icon_url_appears_and_icon_served(env):
    c = env["client"]
    ws, _ = await connect(c)
    st = await recv(ws, "state", pred=lambda m: m["player"] and m["player"]["iconUrl"])
    assert st["player"]["iconUrl"] == "/icon/" + SPOTIFY
    r = await c.get(st["player"]["iconUrl"])
    assert r.status == 200
    assert r.headers["Content-Type"] == "image/png"
    r = await c.get("/icon/org.mpris.MediaPlayer2.unknown")
    assert r.status == 404
    await ws.close()


async def test_art_allow_list(env):
    c = env["client"]
    r = await c.get("/art", params={"u": ART})
    assert r.status == 404  # not reported yet
    ws, _ = await connect(c)
    st = await recv(ws, "state")
    r = await c.get(st["player"]["artUrl"])
    assert r.status == 200 and r.headers["Content-Type"] == "image/jpeg"
    r = await c.get(st["player"]["artUrl"])
    assert env["fetched"] == [ART]  # cached
    r = await c.get("/art", params={"u": "file:///etc/passwd"})
    assert r.status == 404
    await ws.close()


async def test_volume_steps_ordered_acks(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    for i, s in enumerate([1, 1, 1, -1, 1], start=1):
        await ws.send_json({"type": "volume_step", "id": i, "steps": s})
    acks = []
    st = None
    while not acks or acks[-1] != 5:
        st = await recv(ws, "state")
        acks.append(st["volumeAck"])
    assert acks == sorted(acks)  # never goes backwards
    assert st["volume"]["level"] == 46
    sets = [c[-1] for c in env["wp"].calls if c[1] == "set-volume"]
    total = sum((int(x[:-2]) if x.endswith("+") else -int(x[:-2])) for x in sets)
    assert total == 6
    await ws.close()


async def test_volume_ack_is_per_connection(env):
    c = env["client"]
    ws1, _ = await connect(c)
    ws2, _ = await connect(c)
    await recv(ws1, "state")
    await recv(ws2, "state")
    await ws1.send_json({"type": "volume_step", "id": 7, "steps": -1})
    st1 = await recv(ws1, "state", pred=lambda m: m["volumeAck"] == 7)
    st2 = await recv(ws2, "state", pred=lambda m: m["volume"]["level"] == 38)
    assert st1["volume"]["level"] == 38
    assert st2["volumeAck"] == 0
    await ws1.close()
    await ws2.close()


async def test_mute_toggle(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    await ws.send_json({"type": "mute_toggle"})
    st = await recv(ws, "state", pred=lambda m: m["volume"]["muted"])
    assert st["volume"] == {"level": 40, "muted": True, "target": "system", "playerId": None, "name": "System", "iconUrl": None}
    await ws.send_json({"type": "volume_step", "id": 1, "steps": 1})
    st = await recv(ws, "state", pred=lambda m: m["volumeAck"] == 1)
    assert st["volume"] == {"level": 42, "muted": False, "target": "system", "playerId": None, "name": "System", "iconUrl": None}
    await ws.close()


async def test_media_commands_target_current_player(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    for t in ("play_pause", "next", "previous"):
        await ws.send_json({"type": t})
    await ws.send_json({"type": "seek_to", "position_ms": 63000})
    for _ in range(100):
        if len(env["mpris"].calls) == 4:
            break
        await asyncio.sleep(0.01)
    assert env["mpris"].calls == [
        ("play_pause", SPOTIFY), ("next", SPOTIFY), ("previous", SPOTIFY), ("seek_to", SPOTIFY, 63000),
    ]
    await ws.close()


async def test_cycle_player_and_pin_cleared(env):
    mpris = env["mpris"]
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    mpris.add(spotify(id=VLC, identity="VLC media player", status="Paused", title="Song"))
    st = await recv(ws, "state", pred=lambda m: len(m["players"]) == 2)
    assert st["player"]["id"] == SPOTIFY
    await ws.send_json({"type": "cycle_player"})
    st = await recv(ws, "state", pred=lambda m: m["pinned"] == VLC)
    assert st["player"]["id"] == VLC and st["player"]["name"] == "VLC media player"
    mpris.remove(VLC)
    st = await recv(ws, "state", pred=lambda m: len(m["players"]) == 1)
    assert st["pinned"] is None and st["player"]["id"] == SPOTIFY
    await ws.close()


async def test_player_without_metadata_is_ignored(env):
    mpris = env["mpris"]
    mpris.players.clear()
    mpris.add(spotify(title="", artist=""))
    ws, _ = await connect(env["client"])
    st = await recv(ws, "state")
    assert st["player"] is None and st["players"] == []
    await ws.close()


async def test_backlight_only_from_device_clients(env):
    c = env["client"]
    ws, _ = await connect(c, device=False)
    await recv(ws, "state")
    await ws.send_json({"type": "backlight", "on": False})
    await asyncio.sleep(0.05)
    assert env["device"].calls == []

    wsd, _ = await connect(c, device=True)
    await recv(wsd, "state")
    await wsd.send_json({"type": "backlight", "on": False})
    await wsd.send_json({"type": "backlight", "on": True})
    await wsd.send_json({"type": "backlight", "on": "yes"})  # invalid -> ignored
    for _ in range(100):
        if len(env["device"].calls) == 2:
            break
        await asyncio.sleep(0.01)
    await asyncio.sleep(0.02)
    assert env["device"].calls == [False, True]
    await ws.close()
    await wsd.close()


async def test_garbage_messages_do_not_break_connection(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    await ws.send_str("not json")
    await ws.send_json([1, 2])
    await ws.send_json({"type": "volume_step", "id": "x"})
    await ws.send_json({"type": "seek_to"})
    await ws.send_json({"type": "whatever"})
    await ws.send_json({"type": "cycle_player"})  # single player: no pin, but still answered
    st = await recv(ws, "state")
    assert st["player"]["id"] == SPOTIFY
    assert st["pinned"] is None
    await ws.close()


async def test_debounce_coalesces_bursts(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state", pred=lambda m: m["player"]["iconUrl"])
    with pytest.raises(asyncio.TimeoutError):  # drain initial states
        while True:
            await recv(ws, "state", timeout=0.1)
    hub = env["hub"]
    hub.debounce = 0.1
    for _ in range(20):
        hub.on_mpris_change()
    await recv(ws, "state")
    with pytest.raises(asyncio.TimeoutError):
        await recv(ws, "state", timeout=0.25)
    await ws.close()


# ------------------------------------------------------------------ v2


async def test_mic_toggle_and_absent_toast(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    await ws.send_json({"type": "mic_toggle"})
    st = await recv(ws, "state", pred=lambda m: m["mic"]["muted"])
    assert st["mic"] == {"present": True, "muted": True, "name": "USBMIC+"}
    toggles = [c for c in env["pactl"].calls if c[1] == "set-source-mute"]
    assert toggles == [["pactl", "set-source-mute", "alsa_input.usb-acme_USBMIC_-00.analog-stereo", "toggle"]]

    env["pactl"].unplug()
    env["hub"].on_pactl_event("source")
    st = await recv(ws, "state", pred=lambda m: not m["mic"]["present"])
    assert st["mic"] == {"present": False, "muted": False, "name": "USBMIC+"}
    await ws.send_json({"type": "mic_toggle"})
    assert await recv(ws, "toast") == {"type": "toast", "text": "Mic not connected"}
    await ws.close()


async def test_pactl_event_routing(env):
    hub, wp, pactl = env["hub"], env["wp"], env["pactl"]
    await asyncio.sleep(0.05)
    wp.calls.clear()
    pactl.calls.clear()
    hub.on_pactl_event("sink")
    await asyncio.sleep(0.05)
    assert wp.calls and not pactl.calls
    wp.calls.clear()
    hub.on_pactl_event("source")
    await asyncio.sleep(0.05)
    assert pactl.calls and not wp.calls
    pactl.calls.clear()
    for _ in range(10):
        hub.on_pactl_event("server")
    await asyncio.sleep(0.1)
    # bursts collapse: at most the running refresh + one re-run
    assert 1 <= len([c for c in wp.calls if c[1] == "get-volume"]) <= 2
    assert 1 <= len([c for c in pactl.calls if c[1] == "get-source-mute"]) <= 2


async def test_macro_messages(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    await ws.send_json({"type": "macro", "slot": 3})
    assert await recv(ws, "toast") == {"type": "toast", "text": "Macro 3 not set"}
    await ws.send_json({"type": "macro", "slot": 1})
    m1 = await recv(ws, "macro_result")
    m2 = await recv(ws, "macro_result")
    assert m1 == {"type": "macro_result", "slot": 1, "label": "Fail", "phase": "started"}
    assert m2 == {"type": "macro_result", "slot": 1, "label": "Fail", "phase": "failed", "code": 2}
    await ws.close()


async def test_macro_result_only_to_requesting_conn(env):
    c = env["client"]
    ws1, _ = await connect(c)
    ws2, _ = await connect(c)
    await ws1.send_json({"type": "macro", "slot": 4})
    await recv(ws1, "toast")
    with pytest.raises(asyncio.TimeoutError):
        await recv(ws2, "toast", timeout=0.2)
    await ws1.close()
    await ws2.close()


async def test_lyrics_on_subscribe_and_track_change(env):
    api, mpris = env["lyrics_api"], env["mpris"]
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    assert api.calls == []  # nothing fetched without subscribers
    await ws.send_json({"type": "subscribe", "topics": ["lyrics"]})
    key = SPOTIFY + "|Love Affair|UMI"
    m = await recv(ws, "lyrics")
    assert m == {"type": "lyrics", "trackKey": key, "status": "loading"}
    m = await recv(ws, "lyrics")
    assert m == {
        "type": "lyrics", "trackKey": key, "status": "ok",
        "lines": [{"t": 1000, "text": "first"}, {"t": 5000, "text": "second"}],
    }
    assert api.calls[0][1]["duration"] == "191"

    # re-subscribe: served from memory, no new request
    await ws.send_json({"type": "subscribe", "topics": []})
    await ws.send_json({"type": "subscribe", "topics": ["lyrics"]})
    m = await recv(ws, "lyrics")
    assert m["status"] == "ok" and len(api.calls) == 1

    # rapid track changes: only the last one is fetched (debounced)
    p = mpris.players[SPOTIFY]
    for title in ("T1", "T2", "T3"):
        p.title = title
        mpris.on_change()
        await asyncio.sleep(0.005)
    m = await recv(ws, "lyrics", pred=lambda x: x["status"] == "ok")
    assert m["trackKey"] == SPOTIFY + "|T3|UMI"
    assert [c[1]["track_name"] for c in api.calls] == ["Love Affair", "T3"]
    await ws.close()


async def test_lyrics_none_and_no_player(env):
    api, mpris = env["lyrics_api"], env["mpris"]
    api.get_resp = (404, None)
    api.search_resp = (200, [])
    ws, _ = await connect(env["client"])
    await ws.send_json({"type": "subscribe", "topics": ["lyrics", "bogus"]})
    m = await recv(ws, "lyrics", pred=lambda x: x["status"] != "loading")
    assert m == {"type": "lyrics", "trackKey": SPOTIFY + "|Love Affair|UMI", "status": "none"}
    mpris.remove(SPOTIFY)
    m = await recv(ws, "lyrics", pred=lambda x: x["trackKey"] is None)
    assert m == {"type": "lyrics", "trackKey": None, "status": "none"}
    await ws.close()


async def test_lyrics_not_fetched_for_unsubscribed_track_changes(env):
    api, mpris = env["lyrics_api"], env["mpris"]
    ws, _ = await connect(env["client"])
    await ws.send_json({"type": "subscribe", "topics": ["stats"]})
    p = mpris.players[SPOTIFY]
    p.title = "Other"
    mpris.on_change()
    await asyncio.sleep(0.15)
    assert api.calls == []
    await ws.close()


async def test_stats_only_while_subscribed(env):
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    with pytest.raises(asyncio.TimeoutError):
        await recv(ws, "stats", timeout=0.15)
    assert FakeNvProc.instances == []  # nvidia-smi not started without subscribers

    await ws.send_json({"type": "subscribe", "topics": ["stats"]})
    m = await recv(ws, "stats", pred=lambda x: x["gpu"] is not None)
    assert set(m) == {"type", "t", "cpu", "gpu", "ram"}
    assert m["ram"] == {"usedMb": 1000, "totalMb": 2000}
    assert m["cpu"]["temp"] is None
    assert m["gpu"] == {"load": 31, "temp": 62, "vramUsedMb": 1351, "vramTotalMb": 8192}
    assert len(FakeNvProc.instances) == 1

    await ws.send_json({"type": "subscribe", "topics": ["lyrics"]})
    await asyncio.sleep(0.15)
    assert FakeNvProc.instances[0].killed
    # drain, then nothing more arrives
    with pytest.raises(asyncio.TimeoutError):
        await recv(ws, "stats", timeout=0.2)
    await ws.close()


async def test_stats_stopped_when_subscriber_disconnects(env):
    ws, _ = await connect(env["client"])
    await ws.send_json({"type": "subscribe", "topics": ["stats"]})
    await recv(ws, "stats")
    await ws.close()
    for _ in range(50):
        if FakeNvProc.instances and FakeNvProc.instances[0].killed:
            break
        await asyncio.sleep(0.01)
    assert FakeNvProc.instances[0].killed
    assert env["hub"]._stats_task is None


async def test_shutdown_kills_nvidia_with_open_subscriber(env):
    ws, _ = await connect(env["client"])
    await ws.send_json({"type": "subscribe", "topics": ["stats"]})
    await recv(ws, "stats")
    await env["client"].close()
    assert FakeNvProc.instances and all(p.killed for p in FakeNvProc.instances)


# ------------------------------------------------------- v5: knob follows the player


async def test_state_volume_targets_player_stream(env):
    wp, hub = env["wp"], env["hub"]
    wp.sink_inputs = [sink_input(846, "Spotify", level=76)]
    ws, _ = await connect(env["client"])
    hub.on_pactl_event("sink-input")
    st = await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "player" and m["volume"]["iconUrl"])
    assert st["volume"] == {
        "level": 76, "muted": False, "target": "player", "playerId": SPOTIFY,
        "name": "Spotify", "iconUrl": "/icon/" + SPOTIFY,
    }
    await ws.close()


async def test_sink_input_events_trigger_refresh(env):
    wp, hub = env["wp"], env["hub"]
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    wp.sink_inputs = [sink_input(846, "Spotify", level=50)]
    hub.on_pactl_event("sink-input")  # stream appeared
    await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "player")
    wp.sink_inputs[0]["mute"] = True
    hub.on_pactl_event("sink-input")  # changed elsewhere (e.g. pavucontrol)
    st = await recv(ws, "state", pred=lambda m: m["volume"]["muted"])
    assert st["volume"]["level"] == 50
    wp.sink_inputs = []
    hub.on_pactl_event("sink-input")  # stream removed -> back to system
    st = await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "system")
    assert st["volume"]["level"] == 40 and st["volume"]["name"] == "System"
    await ws.close()


async def test_volume_steps_and_mute_apply_to_player_stream(env):
    wp, hub = env["wp"], env["hub"]
    wp.sink_inputs = [sink_input(846, "Spotify", level=76)]
    ws, _ = await connect(env["client"])
    hub.on_pactl_event("sink-input")
    await recv(ws, "state", pred=lambda m: m["volume"]["target"] == "player")
    wp.calls.clear()
    for i in (1, 2, 3):
        await ws.send_json({"type": "volume_step", "id": i, "steps": 1})
    st = await recv(ws, "state", pred=lambda m: m["volumeAck"] == 3)
    assert st["volume"]["level"] == 82 and st["volume"]["target"] == "player"
    assert wp.si_level(846) == 82
    assert not any(c[0] == "wpctl" and c[1] != "get-volume" for c in wp.calls)
    assert all(c[1:3] == ["set-sink-input-volume", "846"] for c in wp.calls if c[0] == "pactl" and c[1] != "-f")
    await ws.send_json({"type": "mute_toggle"})
    st = await recv(ws, "state", pred=lambda m: m["volume"]["muted"])
    assert ["pactl", "set-sink-input-mute", "846", "1"] in wp.calls
    assert wp.muted is False  # system sink untouched
    await ws.send_json({"type": "volume_step", "id": 4, "steps": 1})  # up while muted unmutes
    st = await recv(ws, "state", pred=lambda m: m["volumeAck"] == 4)
    assert st["volume"]["muted"] is False and st["volume"]["level"] == 84
    await ws.close()


async def test_pid_match_uses_owner_pid(env):
    wp, hub, mpris = env["wp"], env["hub"], env["mpris"]
    ff = "org.mpris.MediaPlayer2.firefox.instance_1_109"
    mpris.players.clear()
    mpris.pids[ff] = 2611
    wp.sink_inputs = [
        sink_input(900, "Firefox", pid=1111, level=10),  # another Firefox process
        sink_input(834, "Firefox", pid=2611, level=67),
    ]
    ws, _ = await connect(env["client"])
    mpris.add(spotify(id=ff, identity="Mozilla firefox", desktop_entry="firefox", title="Video"))
    st = await recv(ws, "state", pred=lambda m: m["volume"]["playerId"] == ff)
    assert st["volume"]["level"] == 67 and st["volume"]["name"] == "Mozilla firefox"
    await ws.close()


async def test_current_player_change_retargets_volume(env):
    wp, mpris = env["wp"], env["mpris"]
    vlc = "org.mpris.MediaPlayer2.vlc"
    wp.sink_inputs = [sink_input(846, "Spotify", level=76), sink_input(900, "VLC media player", level=30)]
    ws, _ = await connect(env["client"])
    env["hub"].on_pactl_event("sink-input")
    await recv(ws, "state", pred=lambda m: m["volume"]["playerId"] == SPOTIFY)
    # VLC starts playing -> becomes current -> volume follows without any pactl event
    mpris.add(spotify(id=vlc, identity="VLC media player", desktop_entry="vlc", title="Movie", status="Playing"))
    st = await recv(ws, "state", pred=lambda m: m["volume"]["playerId"] == vlc)
    assert st["volume"]["level"] == 30 and st["volume"]["iconUrl"] is None
    # VLC leaves -> back to Spotify's stream
    mpris.remove(vlc)
    st = await recv(ws, "state", pred=lambda m: m["volume"]["playerId"] == SPOTIFY)
    assert st["volume"]["level"] == 76
    await ws.close()


async def test_broadcast_pairs_ack_with_the_state_it_was_built_from(env):
    """Regression: the ack sent with a broadcast must be the one captured together with the
    state snapshot, not whatever the connection holds by the time the send runs. A newer ack
    paired with an older volume makes the client drop its pending knob steps and jump back."""
    hub = env["hub"]
    ws, _ = await connect(env["client"])
    await recv(ws, "state")
    conn = next(iter(hub.conns))
    conn.volume_ack = 7
    real_send_state = hub.send_state
    seen = []

    async def send_state_later(c, state=None, ack=None):
        c.volume_ack = 99               # a knob step gets acked before this send runs
        seen.append(ack)
        await real_send_state(c, state, ack)

    hub.send_state = send_state_later
    try:
        await hub.broadcast()
    finally:
        hub.send_state = real_send_state
    assert seen[0] == 7  # the broadcast call (later direct sends pass no snapshot)
    st = await recv(ws, "state", pred=lambda m: m["volumeAck"] in (7, 99))
    assert st["volumeAck"] == 7
    await ws.close()


async def test_ws_refuses_foreign_origin_and_host(env):
    """/ws carries the Discord roster and call controls: other websites and DNS rebinding are refused."""
    import aiohttp

    c = env["client"]
    p = c.server.port
    for headers in ({"Origin": "http://evil.example"}, {"Origin": "null"},
                    {"Host": f"evil.example:{p}"}, {"Host": f"127.0.0.1.nip.io:{p}"}):
        with pytest.raises(aiohttp.WSServerHandshakeError) as e:
            await c.ws_connect("/ws", headers=headers)
        assert e.value.status == 403
    # the Car Thing / desktop preview: same origin on 127.0.0.1 or localhost, or no Origin at all
    for headers in ({}, {"Origin": f"http://127.0.0.1:{p}"},
                    {"Host": f"localhost:{p}", "Origin": f"http://localhost:{p}"}):
        ws = await c.ws_connect("/ws", headers=headers)
        assert (await ws.receive_json(timeout=2))["type"] == "hello"
        await ws.close()
