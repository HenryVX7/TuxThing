"""aiohttp app: static web client, /ws protocol, /art proxy, /icon, /health.

Backends are duck-typed so tests can inject fakes:

- ``mpris``: ``.players: dict[str, PlayerState-like]``, ``.on_change`` attribute,
  async ``play_pause(id)``, ``next(id)``, ``previous(id)``, ``seek_to(id, ms)``,
  ``refresh_all()``.
- ``volume``: ``tuxthing.volume.Volume`` (its runner can be faked).
- ``device``: optional, async ``set_backlight(on: bool)``.
- ``mic`` (mic.Mic), ``macros`` (macros.Macros), ``lyrics`` (lyrics.Lyrics),
  ``stats`` (stats.Stats): optional; ``None`` disables the feature.
"""

from __future__ import annotations

import asyncio
import json
import logging
import math
import time
from pathlib import Path
from typing import Any
from urllib.parse import quote

from aiohttp import WSCloseCode, WSMsgType, web

from . import config
from .art import ArtCache
from .icons import IconResolver, content_type_for
from .selection import Selector
from .settings import Settings
from .volume import PLAYER, RESYNC, PlayerRef, Volume

log = logging.getLogger(__name__)

HUB_KEY = web.AppKey("hub", object)
DISCORD_CAPS = ("selfMute", "deafen", "leave", "move")  # v7.2 call controls
WEB_DIR_KEY = web.AppKey("web_dir", Path)


def call_kwargs(fn, wanted: dict) -> dict:
    """The subset of ``wanted`` that ``fn`` accepts (all of it if it takes **kwargs)."""
    import inspect

    try:
        params = inspect.signature(fn).parameters
    except (TypeError, ValueError):
        return {}
    if any(p.kind == p.VAR_KEYWORD for p in params.values()):
        return dict(wanted)
    return {k: v for k, v in wanted.items() if k in params}


def now_ms() -> int:
    return int(time.time() * 1000)


def tz_offset_minutes() -> int:
    """PC's current UTC offset in minutes east of UTC (DST-aware). The Car Thing's own TZ is UTC."""
    return int(time.localtime().tm_gmtoff // 60)


class Conn:
    def __init__(self, ws: web.WebSocketResponse) -> None:
        self.ws = ws
        self.device = False
        self.volume_ack = 0
        self.topics: set[str] = set()


class _Coalesced:
    """Run an async refresh; calls while it runs collapse into one re-run."""

    def __init__(self, hub: "Hub", fn) -> None:
        self.hub, self.fn = hub, fn
        self.running = False
        self.again = False

    def request(self) -> None:
        if self.running:
            self.again = True
            return
        self.running = True
        self.hub.spawn(self._loop())

    async def _loop(self) -> None:
        try:
            while True:
                self.again = False
                try:
                    await self.fn()
                except Exception as e:
                    log.debug("refresh failed: %s", e)
                if not self.again:
                    return
        finally:
            self.running = False


class Hub:
    def __init__(
        self,
        mpris: Any,
        volume: Volume,
        device: Any = None,
        art: ArtCache | None = None,
        icons: IconResolver | None = None,
        debounce: float = config.BROADCAST_DEBOUNCE_S,
        periodic: float = config.PERIODIC_STATE_S,
        mic: Any = None,
        macros: Any = None,
        lyrics: Any = None,
        stats: Any = None,
        lyrics_debounce: float = config.LYRICS_DEBOUNCE_S,
        stats_interval: float = config.STATS_INTERVAL_S,
        settings: Settings | None = None,
        device_module: Any = None,
        port: int = config.DEFAULT_PORT,
        sleepd_debounce: float = 1.5,
        discord_factory: Any = None,
        discord_mock_factory: Any = None,
        discord: Any = None,
    ) -> None:
        self.settings = settings if settings is not None else Settings()
        # Discord voice: a fixed instance (``--discord-mock``) runs regardless of settings;
        # otherwise ``discord_factory(client_id, on_change, avatar_url)`` builds one per
        # configured client id while [discord] enabled = true.
        self.discord_factory = discord_factory
        # ``discord_mock_factory(on_change, avatar_url)``: the [discord] demo = true fake call.
        self.discord_mock_factory = discord_mock_factory
        self._discord_fixed = discord
        self.discord: Any = None  # the running voice backend, or None (feature off)
        self._discord_client_id: str | None = None
        self._discord_task: asyncio.Task | None = None
        self._discord_handle: asyncio.Handle | None = None
        self._discord_last: dict | None = None  # last broadcast discord message
        self._discord_started = False
        self.discord_lock = asyncio.Lock()  # serializes authorize() (Settings -> Connect)
        # discord_user (per-person volume): latest wanted change per person + who asked;
        # one set_user() in flight per person (worker running while the id is in _dc_busy).
        self._dc_pending: dict[str, tuple[dict, set]] = {}
        self._dc_busy: set[str] = set()
        # v7.2 call controls (self mute/deafen, leave, channel list, move) run one at a time.
        self._dc_action_lock = asyncio.Lock()
        self.device_module = device_module
        self.port = port
        self.sleepd_debounce = sleepd_debounce
        self.device_lock = asyncio.Lock()  # serializes adb-heavy device operations
        self._sleepd_timer: asyncio.TimerHandle | None = None
        self.started_at = time.monotonic()
        self.mpris = mpris
        self.volume = volume
        self.device = device
        if device is not None and hasattr(device, "on_attach"):
            device.on_attach = self.on_device_attach
        self.mic = mic
        self.macros = macros
        self.lyrics = lyrics
        self.stats = stats
        self.lyrics_debounce = lyrics_debounce
        self.stats_interval = stats_interval
        self.art = art or ArtCache()
        self.icons = icons or IconResolver()
        self.selector = Selector()
        self.conns: set[Conn] = set()
        self.debounce = debounce
        self.periodic = periodic
        self._broadcast_handle: asyncio.TimerHandle | None = None
        self._tasks: set[asyncio.Task] = set()
        self._icon_paths: dict[str, Path | None] = {}  # player id -> resolved icon
        self._icon_pending: set[tuple] = set()
        self._icon_keys: dict[str, tuple] = {}

        # lyrics: key of the current track being handled + last message sent for it
        self._lyrics_key: str | None = None
        self._lyrics_msg: dict | None = None
        self._lyrics_timer: asyncio.TimerHandle | None = None
        self._lyrics_task: asyncio.Task | None = None
        self._stats_task: asyncio.Task | None = None

        mpris.on_change = self.on_mpris_change
        volume.on_change = self.schedule_broadcast
        volume.on_applied = self.on_volume_applied
        self._volume_refresh = _Coalesced(self, volume.refresh)
        self._volume_player: str | None = None  # current player id last used for volume
        if volume.player_provider is None:
            volume.player_provider = self.volume_player_ref
        self._mic_refresh = _Coalesced(self, self._refresh_mic)
        if mic is not None:
            mic.on_change = self.schedule_broadcast
            mic.set_match(self.settings.get("mic", "match"))
        volume.step_percent = self.settings.get("knob", "volume_step")
        self.settings.subscribe(self.on_settings_change)

    # ----------------------------------------------------------- settings
    def lyrics_enabled(self) -> bool:
        return self.lyrics is not None and bool(self.settings.get("features", "lyrics"))

    def stats_enabled(self) -> bool:
        return self.stats is not None and bool(self.settings.get("features", "stats"))

    def on_settings_change(self, old: dict, new: dict) -> None:
        """Apply changed settings live (called synchronously by Settings)."""
        log.info("settings changed")
        self.volume.step_percent = new["knob"]["volume_step"]
        if old["knob"]["target"] != new["knob"]["target"]:
            self._volume_refresh.request()
        if self.mic is not None and self.mic.set_match(new["mic"]["match"]):
            self._mic_refresh.request()
        if old["features"]["lyrics"] != new["features"]["lyrics"]:
            self._lyrics_reset()
            self.lyrics_check()
        if old["features"]["stats"] != new["features"]["stats"]:
            self.update_stats_sampler()
        timing = ("sleep_after_min", "wake_for_s")
        if any(old["device"].get(k) != new["device"].get(k) for k in timing):
            self.schedule_sleepd_push()
        if old.get("discord") != new.get("discord"):
            self.update_discord()
        # Clients get the new client config by a fresh hello (+ discord, + state).
        hello = self.hello()
        for c in list(self.conns):
            self.spawn(self.send_hello(c, hello))
        self.schedule_broadcast()

    # ------------------------------------------------------------ discord
    def discord_wanted(self) -> str | None:
        """Client id the settings ask for (None = feature off)."""
        d = self.settings.data.get("discord") or {}
        if d.get("demo") and self.discord_mock_factory is not None:
            return "demo"
        if self.discord_factory is None or not d.get("enabled") or not d.get("client_id"):
            return None
        return d["client_id"]

    def discord_configured(self) -> bool:
        return self._discord_fixed is not None or self.discord_wanted() is not None

    def discord_avatar_url(self, url: str) -> str:
        """CDN avatar URL -> what the Car Thing loads (through the /art proxy)."""
        self.art.allow(url)
        return "/art?u=" + quote(url, safe="")

    def use_discord(self, voice) -> None:
        """Use ``voice`` regardless of settings (``serve --discord-mock``)."""
        self._discord_stop()
        self._discord_fixed = voice
        self.update_discord()

    def start_discord(self) -> None:
        """Called once the event loop runs (app startup)."""
        self._discord_started = True
        self.update_discord()

    def update_discord(self) -> None:
        """Start/stop/restart the voice backend to match the settings."""
        if not self._discord_started:
            return
        if self._discord_fixed is not None:
            if self.discord is None:
                self._discord_run(self._discord_fixed, None)
            return
        want = self.discord_wanted()
        if self.discord is not None and want == self._discord_client_id:
            return
        self._discord_stop()
        if want is not None:
            voice = None
            holder: list = []

            def on_change() -> None:
                if holder and holder[0] is self.discord:
                    self.schedule_discord()

            try:
                if want == "demo":
                    voice = self.discord_mock_factory(on_change, self.discord_avatar_url)
                else:
                    voice = self.discord_factory(want, on_change, self.discord_avatar_url)
            except Exception as e:
                log.warning("discord: cannot start: %s", type(e).__name__)
            if voice is not None:
                holder.append(voice)
                self._discord_run(voice, want)
                log.info("discord: started%s", " (demo call)" if want == "demo" else "")
        self.schedule_discord()

    def _discord_run(self, voice, client_id: str | None) -> None:
        self.discord = voice
        self._discord_client_id = client_id
        if voice is self._discord_fixed and getattr(voice, "on_change", None) is None:
            voice.on_change = self.schedule_discord
        self._discord_task = self.spawn(self._discord_loop(voice))
        self.schedule_discord()

    async def _discord_loop(self, voice) -> None:
        try:
            await voice.run()
        except asyncio.CancelledError:
            raise
        except Exception as e:
            log.warning("discord: stopped (%s)", type(e).__name__)

    def _discord_stop(self) -> None:
        if self.discord is None:
            return
        log.info("discord: stopped")
        if self._discord_task is not None:
            self._discord_task.cancel()
        self.discord = None
        self._discord_client_id = None
        self._discord_task = None
        self._dc_pending.clear()  # queued volume/mute requests belong to the old backend

    def discord_caps(self) -> dict:
        """The running backend's call-control capabilities (only literal True counts)."""
        caps = getattr(self.discord, "caps", None) if self.discord is not None else None
        if not isinstance(caps, dict):
            caps = {}
        return {k: caps.get(k) is True for k in DISCORD_CAPS}

    def discord_message(self) -> dict:
        off = {"type": "discord", "status": "off", "call": None, "caps": self.discord_caps()}
        if self.discord is None:
            return off
        try:
            msg = self.discord.message()
        except Exception as e:
            log.debug("discord message failed: %s", type(e).__name__)
            return off
        if not isinstance(msg, dict):
            return off
        return {**msg, "caps": off["caps"]}

    def schedule_discord(self) -> None:
        """Broadcast the discord message on the next loop iteration (coalesced, no debounce)."""
        if self._discord_handle is not None:
            return
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return
        self._discord_handle = loop.call_soon(self._fire_discord)

    def _fire_discord(self) -> None:
        self._discord_handle = None
        msg = self.discord_message()
        if msg == self._discord_last:
            return
        self._discord_last = msg
        conns = [c for c in self.conns if not c.ws.closed]
        if conns:
            self.spawn(asyncio.gather(*(self.send(c, msg) for c in conns)))

    def discord_user(self, conn: "Conn", data: dict) -> None:
        """``{"type": "discord_user", "id", "volume"?, "mute"?}``: your volume/mute for one person.

        Clamped to 0..200; unknown ids and your own are ignored; coalesced per person (latest
        value wins, one request in flight). Never logs names or ids."""
        voice = self.discord
        if voice is None or not hasattr(voice, "set_user"):
            return
        uid = data.get("id")
        if not isinstance(uid, str) or not uid or len(uid) > 64:
            return
        req: dict[str, Any] = {}
        vol = data.get("volume")
        if vol is not None:
            if isinstance(vol, bool) or not isinstance(vol, (int, float)) or not math.isfinite(vol):
                return
            req["volume"] = max(0, min(200, int(round(vol))))
        mute = data.get("mute")
        if mute is not None:
            if not isinstance(mute, bool):
                return
            req["mute"] = mute
        if not req:
            return
        call = self.discord_message().get("call")
        people = call.get("participants") if isinstance(call, dict) else None
        person = next((p for p in people or () if isinstance(p, dict) and p.get("id") == uid), None)
        if person is None or person.get("self"):
            return
        if uid in self._dc_pending:
            want, askers = self._dc_pending[uid]
            want.update(req)
            askers.add(conn)
        else:
            self._dc_pending[uid] = (req, {conn})
        if uid not in self._dc_busy:
            self._dc_busy.add(uid)
            self.spawn(self._discord_user_worker(uid))

    async def _discord_user_worker(self, uid: str) -> None:
        try:
            while uid in self._dc_pending:
                want, askers = self._dc_pending.pop(uid)
                voice = self.discord
                if voice is None:
                    continue
                try:
                    await voice.set_user(uid, **want)
                except asyncio.CancelledError:
                    raise
                except Exception as e:
                    log.warning("discord: volume change failed (%s)", type(e).__name__)
                    for c in askers:
                        if not c.ws.closed:
                            await self.send(c, {"type": "toast", "text": "Couldn't change their volume"})
        finally:
            self._dc_busy.discard(uid)

    # ---------------------------------------------------- call controls (v7.2)
    def _discord_call_for(self, cap: str) -> tuple[Any, dict] | None:
        """(backend, call) when ``cap`` is on and there is a call, else None."""
        voice = self.discord
        if voice is None or not self.discord_caps().get(cap):
            return None
        msg = self.discord_message()
        call = msg.get("call")
        if msg.get("status") != "connected" or not isinstance(call, dict):
            return None
        return voice, call

    def discord_control(self, conn: "Conn", data: dict) -> None:
        """discord_self / discord_leave / discord_channels / discord_move (validated here)."""
        t = data.get("type")
        if t == "discord_self":
            kw: dict[str, bool] = {}
            for key, cap in (("mute", "selfMute"), ("deaf", "deafen")):
                val = data.get(key)
                if val is None:
                    continue
                if not isinstance(val, bool) or self._discord_call_for(cap) is None:
                    return
                kw[key] = val
            if not kw:
                return
            text = "Couldn't change Discord deafen" if "deaf" in kw else "Couldn't change Discord mute"
            self.spawn(self._discord_action(conn, "self_voice", kw, text))
        elif t == "discord_leave":
            if self._discord_call_for("leave") is not None:
                self.spawn(self._discord_action(conn, "leave", {}, "Couldn't leave the call"))
        elif t == "discord_channels":
            got = self._discord_call_for("move")
            if got is not None and got[1].get("kind") == "server":
                self.spawn(self._discord_action(conn, "voice_channels", {}, "Couldn't load channels"))
        elif t == "discord_move":
            cid = data.get("id")
            if not isinstance(cid, str) or not cid or len(cid) > 64:
                return
            got = self._discord_call_for("move")
            if got is not None and got[1].get("kind") == "server":
                self.spawn(self._discord_action(conn, "move", {"channel_id": cid}, "Couldn't move"))

    async def _discord_action(self, conn: "Conn", name: str, kw: dict, fail_text: str) -> None:
        async with self._dc_action_lock:
            voice = self.discord
            fn = getattr(voice, name, None) if voice is not None else None
            if fn is None:
                return
            try:
                result = await fn(**kw)
            except asyncio.CancelledError:
                raise
            except Exception as e:
                log.warning("discord: %s failed (%s)", name, type(e).__name__)
                if not conn.ws.closed:
                    await self.send(conn, {"type": "toast", "text": fail_text})
                return
        if name == "voice_channels" and not conn.ws.closed:
            channels = []
            for ch in result if isinstance(result, list) else []:
                if isinstance(ch, dict) and isinstance(ch.get("id"), str) and ch["id"] and len(ch["id"]) <= 64:
                    name_ = ch.get("name")
                    channels.append({"id": ch["id"],
                                     "name": str(name_)[:100] if name_ else "Voice channel"})
                if len(channels) >= 50:
                    break
            await self.send(conn, {"type": "discord_channels", "channels": channels})

    async def send_hello(self, conn: "Conn", hello: dict | None = None) -> None:
        await self.send(conn, hello if hello is not None else self.hello())
        await self.send(conn, self.discord_message())

    def schedule_sleepd_push(self) -> None:
        """Debounced re-install of the device sleep daemon with the new [device] values."""
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return
        if self._sleepd_timer is not None:
            self._sleepd_timer.cancel()
        self._sleepd_timer = loop.call_later(
            self.sleepd_debounce, lambda: self.spawn(self.push_sleepd())
        )

    def sleepd_kwargs(self, fn) -> dict:
        d = self.settings.data["device"]
        wanted = {"sleep_after_s": d["sleep_after_min"] * 60, "wake_for_s": d["wake_for_s"]}
        return call_kwargs(fn, wanted)

    async def push_sleepd(self) -> bool:
        self._sleepd_timer = None
        fn = getattr(self.device_module, "install_sleepd", None)
        if fn is None:
            log.info("device settings changed, but device.install_sleepd is unavailable")
            return False
        if self.device is None or not getattr(self.device, "connected", False):
            log.info("device settings changed; no Car Thing connected (applied on next setup)")
            return False
        kwargs = self.sleepd_kwargs(fn)
        if not kwargs:
            log.warning("device.install_sleepd doesn't take sleep_after_s/wake_for_s; pushing defaults")
        async with self.device_lock:
            try:
                await fn(self.port, **kwargs)
                log.info("sleep daemon re-installed (%s)", kwargs)
                return True
            except Exception as e:
                log.warning("re-installing the sleep daemon failed: %s", e)
                return False

    # ------------------------------------------------------- auto repair (v8)
    def on_device_attach(self, serial: str) -> None:
        """DeviceManager callback: a Car Thing attached and its reverse rule is in place."""
        self.spawn(self.check_device(serial))

    async def check_device(self, serial: str) -> str:
        """One read-only probe; reinstall if a set-up device is back on stock software.

        Returns what happened (for tests/logs): "off", "unavailable", "unknown",
        "ok", "not-set-up", "repaired" or "failed". Runs at most one install.
        """
        if not self.settings.get("device", "auto_repair"):
            return "off"
        mod = self.device_module
        probe = getattr(self.device, "probe_install", None)
        install = getattr(mod, "install_loader", None)
        known = getattr(mod, "is_known_device", None)
        remember = getattr(mod, "remember_device", None)
        if None in (probe, install, known, remember):
            return "unavailable"
        async with self.device_lock:
            try:
                state = await asyncio.wait_for(probe(serial), 15)
            except asyncio.CancelledError:
                raise
            except Exception as e:
                log.debug("install check on %s failed: %s", serial, type(e).__name__)
                state = None
            if not isinstance(state, dict) or not isinstance(state.get("loader"), bool):
                log.debug("couldn't tell whether TuxThing is installed on %s", serial)
                return "unknown"
            if state["loader"]:
                if state.get("sleepd"):   # a full install: remember it (migrates old setups)
                    await asyncio.to_thread(remember, serial)
                return "ok"
            if not await asyncio.to_thread(known, serial):
                log.info("Car Thing %s has no TuxThing loader and wasn't set up on this PC; "
                         "run `tuxthing setup --device-only` to install it", serial)
                return "not-set-up"
            log.info("Car Thing %s is missing the TuxThing loader; reinstalling", serial)
            d = self.settings.data["device"]
            kwargs = call_kwargs(install, {"sleep_after_s": d["sleep_after_min"] * 60,
                                           "wake_for_s": d["wake_for_s"], "serial": serial})
            try:
                await install(self.port, **kwargs)
            except asyncio.CancelledError:
                raise
            except Exception as e:
                log.warning("reinstalling TuxThing on the Car Thing failed (%s); "
                            "will try again the next time it is plugged in", type(e).__name__)
                return "failed"
            await asyncio.to_thread(remember, serial)
        log.info("Car Thing was back on its stock software (it may have switched system "
                 "slots); TuxThing reinstalled it")
        return "repaired"

    # ------------------------------------------------------------ helpers
    def spawn(self, coro) -> asyncio.Task:
        t = asyncio.ensure_future(coro)
        self._tasks.add(t)
        t.add_done_callback(self._task_done)
        return t

    def _task_done(self, t: asyncio.Task) -> None:
        self._tasks.discard(t)
        if not t.cancelled() and t.exception() is not None:
            log.error("background task failed", exc_info=t.exception())

    def sync_selection(self) -> None:
        self.selector.sync(
            [(p.id, p.name, p.status, p.has_metadata) for p in self.mpris.players.values()]
        )

    def on_mpris_change(self) -> None:
        self.sync_selection()
        self.check_volume_player()
        self.schedule_broadcast()
        self.lyrics_check()

    def on_volume_applied(self, acks: list[tuple[Any, int]]) -> None:
        for conn, ack_id in acks:
            if isinstance(conn, Conn) and ack_id > conn.volume_ack:
                conn.volume_ack = ack_id
        self.schedule_broadcast()

    def current_player(self):
        pid = self.selector.current()
        return self.mpris.players.get(pid) if pid else None

    # -------------------------------------------------------------- volume
    async def volume_player_ref(self) -> PlayerRef | None:
        """Current player for the volume target (resolved at execution time).
        None (-> system sink) when settings say knob.target = "system"."""
        if self.settings.get("knob", "target") == "system":
            return None
        self.sync_selection()
        p = self.current_player()
        if p is None:
            return None
        pid = None
        owner_pid = getattr(self.mpris, "owner_pid", None)
        if owner_pid is not None:
            try:
                pid = await asyncio.wait_for(owner_pid(p.id), 2)
            except Exception as e:
                log.debug("owner pid lookup for %s failed: %s", p.id, e)
        return PlayerRef(id=p.id, name=p.name, identity=getattr(p, "identity", ""), owner_pid=pid)

    def check_volume_player(self) -> None:
        """Current player changed -> re-resolve the volume target."""
        pid = self.selector.current()
        if pid != self._volume_player:
            self._volume_player = pid
            self._volume_refresh.request()

    def volume_json(self) -> dict:
        v = self.volume.state_json()
        icon_url = None
        if v["target"] == PLAYER and v["playerId"]:
            p = self.mpris.players.get(v["playerId"])
            if p is not None and self.icon_path(p):
                icon_url = "/icon/" + quote(p.id, safe="")
        v["iconUrl"] = icon_url
        return v

    # -------------------------------------------------------------- icons
    def icon_path(self, player) -> Path | None:
        """Cached icon path; schedules a background resolve on first sight."""
        key = (player.id, getattr(player, "desktop_entry", ""), getattr(player, "identity", ""))
        if self._icon_keys.get(player.id) == key:
            return self._icon_paths.get(player.id)
        if key not in self._icon_pending:
            self._icon_pending.add(key)
            self.spawn(self._resolve_icon(key))
        return self._icon_paths.get(player.id)

    async def _resolve_icon(self, key: tuple) -> None:
        try:
            path = await asyncio.to_thread(self.icons.resolve, *key)
        finally:
            self._icon_pending.discard(key)
        self._icon_paths[key[0]] = path
        self._icon_keys[key[0]] = key
        if path is not None:
            self.schedule_broadcast()

    # -------------------------------------------------------------- state
    def player_json(self, p, at: int) -> dict:
        art_url = None
        if p.art_url:
            self.art.allow(p.art_url)
            art_url = "/art?u=" + quote(p.art_url, safe="")
        icon = self.icon_path(p)
        return {
            "id": p.id,
            "name": p.name,
            "status": p.status,
            "title": p.title,
            "artist": p.artist,
            "album": p.album,
            "artUrl": art_url,
            "iconUrl": "/icon/" + quote(p.id, safe="") if icon else None,
            "lengthMs": int(p.length_us // 1000) if p.length_us else None,
            "positionMs": p.position_now_ms(at),
            "positionAt": at,
            "rate": float(p.rate),
            "canSeek": bool(p.can_seek),
            "canGoNext": bool(p.can_go_next),
            "canGoPrevious": bool(p.can_go_previous),
            "canPlayPause": bool(p.can_play_pause),
        }

    def build_state(self) -> dict:
        at = now_ms()
        players = []
        for pid in self.selector.eligible():
            p = self.mpris.players.get(pid)
            if p is not None:
                players.append({"id": p.id, "name": p.name})
        cur = self.current_player()
        return {
            "type": "state",
            "serverTime": at,
            "tzOffsetMinutes": tz_offset_minutes(),
            "volume": self.volume_json(),
            "volumeAck": 0,
            "players": players,
            "pinned": self.selector.pinned,
            "player": self.player_json(cur, at) if cur is not None else None,
            "mic": self.mic_json(),
        }

    def mic_json(self) -> dict:
        if self.mic is None:
            return {"present": False, "muted": False, "name": self.settings.get("mic", "match") or "Microphone"}
        return self.mic.to_json()

    def hello(self) -> dict:
        return {
            "type": "hello",
            "serverTime": now_ms(),
            "tzOffsetMinutes": tz_offset_minutes(),
            "config": self.settings.client_config(),
        }

    async def send(self, conn: Conn, msg: dict) -> None:
        if conn.ws.closed:
            return
        try:
            await conn.ws.send_str(json.dumps(msg, separators=(",", ":")))
        except Exception as e:  # connection reset etc.
            log.debug("send failed: %s", e)

    async def send_state(self, conn: Conn, state: dict | None = None, ack: int | None = None) -> None:
        # volumeAck must describe the same moment as state["volume"]: a newer ack paired with an
        # older level makes the client drop its pending knob steps and show a stale volume.
        if state is None:
            state, ack = self.build_state(), conn.volume_ack
        state = dict(state)
        state["volumeAck"] = conn.volume_ack if ack is None else ack
        await self.send(conn, state)

    def schedule_broadcast(self) -> None:
        if self._broadcast_handle is not None:
            return
        loop = asyncio.get_running_loop()
        self._broadcast_handle = loop.call_later(self.debounce, self._fire_broadcast)

    def _fire_broadcast(self) -> None:
        self._broadcast_handle = None
        self.spawn(self.broadcast())

    async def broadcast(self) -> None:
        if not self.conns:
            return
        # Snapshot the state and every connection's ack together (no await in between).
        state = self.build_state()
        snapshot = [(c, c.volume_ack) for c in list(self.conns)]
        await asyncio.gather(*(self.send_state(c, state, ack) for c, ack in snapshot))

    async def periodic_loop(self) -> None:
        while True:
            await asyncio.sleep(self.periodic)
            try:
                await asyncio.wait_for(self.mpris.refresh_all(), 3)
            except Exception as e:
                log.debug("periodic mpris refresh failed: %s", e)
            self.sync_selection()
            self.lyrics_check()
            try:
                await self.volume.refresh()
            except Exception as e:
                log.debug("periodic volume refresh failed: %s", e)
            await self.broadcast()

    def on_pactl_event(self, kind: str = RESYNC) -> None:
        """pactl subscribe event -> re-read volume (sink/sink-input/server) and/or mic (source/server).
        Refreshes broadcast on change."""
        if kind in ("sink", "sink-input", "server", RESYNC):
            self._volume_refresh.request()
        if kind in ("source", "server", RESYNC) and self.mic is not None:
            self._mic_refresh.request()

    # Backwards-compatible name (v1).
    def on_volume_event(self, kind: str = RESYNC) -> None:
        self.on_pactl_event(kind)

    async def _refresh_mic(self) -> None:
        if self.mic is not None:
            await self.mic.refresh()

    # ------------------------------------------------------ subscriptions
    def subscribers(self, topic: str) -> list[Conn]:
        return [c for c in self.conns if topic in c.topics and not c.ws.closed]

    def set_topics(self, conn: Conn, topics: set[str]) -> None:
        added = topics - conn.topics
        conn.topics = topics
        if "lyrics" in added:
            self.lyrics_on_subscribe(conn)
        self.update_stats_sampler()

    def conn_closed(self, conn: Conn) -> None:
        self.conns.discard(conn)
        conn.topics = set()
        self.update_stats_sampler()

    # -------------------------------------------------------------- lyrics
    def current_track(self) -> tuple[str | None, Any]:
        p = self.current_player()
        if p is None or not p.has_metadata:
            return None, None
        return f"{p.id}|{p.title}|{p.artist}", p

    @staticmethod
    def _track_meta(p) -> tuple:
        duration = p.length_us / 1_000_000 if p.length_us else None
        return (p.title, p.artist, p.album or "", duration)

    def _lyrics_message(self, key: str | None, status: str, lines: list | None = None) -> dict:
        msg = {"type": "lyrics", "trackKey": key, "status": status}
        if status == "ok":
            msg["lines"] = lines or []
        return msg

    def _lyrics_publish(self, msg: dict) -> None:
        self._lyrics_msg = msg
        for c in self.subscribers("lyrics"):
            self.spawn(self.send(c, msg))

    def _lyrics_reset(self) -> None:
        if self._lyrics_timer is not None:
            self._lyrics_timer.cancel()
            self._lyrics_timer = None
        if self._lyrics_task is not None and not self._lyrics_task.done():
            self._lyrics_task.cancel()
        self._lyrics_key = self._lyrics_msg = None

    def lyrics_check(self) -> None:
        """Start handling a new current track if someone wants lyrics."""
        if self.lyrics is None or not self.subscribers("lyrics"):
            return
        key, p = self.current_track()
        if not self.lyrics_enabled():
            msg = self._lyrics_message(key, "disabled")
            if msg != self._lyrics_msg:
                self._lyrics_reset()
                self._lyrics_publish(msg)
            return
        if key == self._lyrics_key and self._lyrics_msg is not None:
            return
        self._lyrics_key = key
        if self._lyrics_timer is not None:
            self._lyrics_timer.cancel()
            self._lyrics_timer = None
        if self._lyrics_task is not None and not self._lyrics_task.done():
            self._lyrics_task.cancel()  # Lyrics.get shields the lookup; it still lands in the cache
        if key is None:
            self._lyrics_publish(self._lyrics_message(None, "none"))
            return
        cached = self.lyrics.peek(*self._track_meta(p))
        if cached is not None:
            self._lyrics_publish(self._lyrics_message(key, cached[0], cached[1]))
            return
        self._lyrics_publish(self._lyrics_message(key, "loading"))
        # Debounce rapid track skipping before hitting the network.
        self._lyrics_timer = asyncio.get_running_loop().call_later(
            self.lyrics_debounce, self._lyrics_fire, key, self._track_meta(p)
        )

    def _lyrics_fire(self, key: str, meta: tuple) -> None:
        self._lyrics_timer = None
        if key != self._lyrics_key:
            return
        if not self.subscribers("lyrics"):
            # Nobody is looking anymore; start over on the next subscribe.
            self._lyrics_key = self._lyrics_msg = None
            return
        self._lyrics_task = self.spawn(self._lyrics_fetch(key, meta))

    async def _lyrics_fetch(self, key: str, meta: tuple) -> None:
        status, lines = await self.lyrics.get(*meta)
        if key == self._lyrics_key:
            log.info("lyrics for %s: %s%s", key, status, f" ({len(lines)} lines)" if lines else "")
            self._lyrics_publish(self._lyrics_message(key, status, lines))

    def lyrics_on_subscribe(self, conn: Conn) -> None:
        if self.lyrics is None:
            self.spawn(self.send(conn, self._lyrics_message(self.current_track()[0], "none")))
            return
        if not self.lyrics_enabled():
            self.spawn(self.send(conn, self._lyrics_message(self.current_track()[0], "disabled")))
            return
        key, _ = self.current_track()
        if key == self._lyrics_key and self._lyrics_msg is not None:
            if self._lyrics_msg["status"] == "error":
                self._lyrics_key = self._lyrics_msg = None  # retry errors on re-subscribe
                self.lyrics_check()
                return
            if self._lyrics_msg["status"] == "loading" and self._lyrics_timer is None and (
                self._lyrics_task is None or self._lyrics_task.done()
            ):
                self._lyrics_key = self._lyrics_msg = None  # stale "loading" (fetch was dropped)
                self.lyrics_check()
                return
            self.spawn(self.send(conn, self._lyrics_msg))
        else:
            self.lyrics_check()

    # --------------------------------------------------------------- stats
    def update_stats_sampler(self) -> None:
        if self.stats is None:
            return
        want = self.stats_enabled() and bool(self.subscribers("stats"))
        running = self._stats_task is not None and not self._stats_task.done()
        if want and not running:
            log.info("stats sampler started")
            self._stats_task = self.spawn(self._stats_loop())
        elif not want and running:
            log.info("stats sampler stopped")
            self._stats_task.cancel()
            self._stats_task = None

    async def _stats_loop(self) -> None:
        self.stats.start()
        try:
            while True:
                await asyncio.sleep(self.stats_interval)
                subs = self.subscribers("stats")
                if not subs or not self.stats_enabled():
                    return
                msg = self.stats.sample()
                await asyncio.gather(*(self.send(c, msg) for c in subs))
        finally:
            await self.stats.stop()

    async def close(self) -> None:
        """Stop background features quickly (shutdown)."""
        if self._lyrics_timer is not None:
            self._lyrics_timer.cancel()
        if self._sleepd_timer is not None:
            self._sleepd_timer.cancel()
        if self._discord_handle is not None:
            self._discord_handle.cancel()
            self._discord_handle = None
        self._discord_started = False
        task = self._discord_task
        self._discord_stop()
        if task is not None:
            await asyncio.gather(task, return_exceptions=True)
        if self._stats_task is not None:
            self._stats_task.cancel()
            await asyncio.gather(self._stats_task, return_exceptions=True)
        if self.stats is not None:
            await self.stats.stop()
        if self.macros is not None:
            await self.macros.stop()
        if self.lyrics is not None:
            await self.lyrics.close()

    # ------------------------------------------------------------- mic/macro
    async def _mic_toggle(self, conn: Conn) -> None:
        ok = False
        if self.mic is not None:
            try:
                ok = await self.mic.toggle()
            except Exception as e:
                log.warning("mic toggle failed: %s", e)
        if not ok:
            await self.send(conn, {"type": "toast", "text": "Mic not connected"})
        self.schedule_broadcast()

    async def _macro(self, conn: Conn, slot: int) -> None:
        async def report(msg: dict) -> None:
            await self.send(conn, msg)

        if self.macros is None:
            await report({"type": "toast", "text": f"Macro {slot} not set"})
            return
        await self.macros.run(slot, report)

    # ------------------------------------------------------------ actions
    async def _player_action(self, name: str, *args) -> None:
        pid = self.selector.current()
        if not pid:
            return
        try:
            await asyncio.wait_for(getattr(self.mpris, name)(pid, *args), 5)
        except Exception as e:
            log.warning("%s on %s failed: %s", name, pid, e)

    async def handle_message(self, conn: Conn, data: dict) -> None:
        t = data.get("type")
        if t == "hello":
            conn.device = data.get("device") is True
            log.info("client hello (device=%s)", conn.device)
            await self.send_state(conn)
        elif t == "volume_step":
            try:
                ack_id = int(data.get("id", 0))
                steps = max(-50, min(50, int(data.get("steps", 0))))
            except (TypeError, ValueError):
                return
            self.volume.enqueue_step(conn, ack_id, steps)
        elif t == "mute_toggle":
            self.volume.enqueue_mute_toggle()
        elif t == "play_pause":
            self.spawn(self._player_action("play_pause"))
        elif t == "next":
            self.spawn(self._player_action("next"))
        elif t == "previous":
            self.spawn(self._player_action("previous"))
        elif t == "seek_to":
            try:
                pos = max(0, int(data.get("position_ms")))
            except (TypeError, ValueError):
                return
            self.spawn(self._player_action("seek_to", pos))
        elif t == "cycle_player":
            self.sync_selection()
            pinned = self.selector.cycle()
            log.info("pinned player: %s", pinned)
            self.schedule_broadcast()
        elif t == "subscribe":
            topics = data.get("topics")
            if not isinstance(topics, list):
                return
            self.set_topics(conn, {x for x in topics if isinstance(x, str) and x in config.TOPICS})
        elif t == "mic_toggle":
            self.spawn(self._mic_toggle(conn))
        elif t == "macro":
            slot = data.get("slot")
            if isinstance(slot, bool) or not isinstance(slot, (int, str)):
                return
            try:
                slot = int(slot)
            except ValueError:
                return
            if not 1 <= slot <= 9:
                return
            self.spawn(self._macro(conn, slot))
        elif t == "discord_user":
            self.discord_user(conn, data)
        elif t in ("discord_self", "discord_leave", "discord_channels", "discord_move"):
            self.discord_control(conn, data)
        elif t == "backlight":
            if not conn.device:
                log.debug("ignoring backlight from non-device client")
                return
            if self.device is None:
                return
            on = data.get("on")
            if not isinstance(on, bool):
                return
            try:
                await self.device.set_backlight(on)
            except Exception as e:
                log.warning("set_backlight failed: %s", e)
        else:
            log.debug("unknown message type: %r", t)


# ------------------------------------------------------------------ handlers
async def ws_handler(request: web.Request) -> web.WebSocketResponse:
    hub: Hub = request.app[HUB_KEY]
    from .api import host_ok, origin_ok

    # /ws carries the Discord roster and accepts call controls: like /settings, refuse other
    # websites (a foreign Origin) and DNS rebinding (a foreign Host). The Car Thing and the
    # desktop preview load from http://127.0.0.1:<port>, so they pass.
    if not host_ok(request) or not origin_ok(request):
        log.warning("ws: forbidden (bad Host/Origin)")
        raise web.HTTPForbidden()
    ws = web.WebSocketResponse(heartbeat=20)
    await ws.prepare(request)
    conn = Conn(ws)
    hub.conns.add(conn)
    log.info("ws connected (%d clients)", len(hub.conns))
    try:
        await hub.send_hello(conn)
        await hub.send_state(conn)
        async for msg in ws:
            if msg.type == WSMsgType.TEXT:
                try:
                    data = json.loads(msg.data)
                except ValueError:
                    continue
                if not isinstance(data, dict):
                    continue
                try:
                    await hub.handle_message(conn, data)
                except Exception as e:
                    t = data.get("type")
                    if isinstance(t, str) and t.startswith("discord"):
                        # discord messages carry participant ids: log the type and error class only
                        log.warning("error handling ws message %r: %s", t, type(e).__name__)
                    else:
                        log.exception("error handling ws message %r", data)
            elif msg.type == WSMsgType.ERROR:
                break
    finally:
        hub.conn_closed(conn)
        log.info("ws disconnected (%d clients)", len(hub.conns))
    return ws


async def health(_request: web.Request) -> web.Response:
    return web.Response(text="ok", headers={"Cache-Control": "no-store", "Access-Control-Allow-Origin": "*"})


def _safe_file(base: Path, rel: str) -> Path | None:
    try:
        base = base.resolve()
        p = (base / rel).resolve()
    except (OSError, ValueError):
        return None
    if base != p and base not in p.parents:
        return None
    return p if p.is_file() else None


NO_CACHE = {"Cache-Control": "no-cache"}


async def index(request: web.Request) -> web.StreamResponse:
    p = _safe_file(request.app[WEB_DIR_KEY], "index.html")
    if p is None:
        raise web.HTTPNotFound(text="web/index.html missing")
    return web.FileResponse(p, headers=NO_CACHE)


async def static(request: web.Request) -> web.StreamResponse:
    p = _safe_file(request.app[WEB_DIR_KEY], request.match_info["path"])
    if p is None:
        raise web.HTTPNotFound()
    return web.FileResponse(p, headers=NO_CACHE)


async def art(request: web.Request) -> web.Response:
    hub: Hub = request.app[HUB_KEY]
    url = request.query.get("u", "")
    if not url or not hub.art.is_allowed(url):
        raise web.HTTPNotFound()
    result = await hub.art.get(url)
    if result is None:
        raise web.HTTPNotFound()
    body, ctype = result
    return web.Response(body=body, content_type=ctype, headers={"Cache-Control": "max-age=86400"})


async def icon(request: web.Request) -> web.StreamResponse:
    hub: Hub = request.app[HUB_KEY]
    pid = request.match_info["id"]
    p = hub.mpris.players.get(pid)
    if p is not None:
        path = await asyncio.to_thread(hub.icons.resolve, p.id, p.desktop_entry, p.identity)
    else:
        path = hub._icon_paths.get(pid)
    if path is None or not path.is_file():
        raise web.HTTPNotFound()
    return web.FileResponse(
        path, headers={"Content-Type": content_type_for(path), "Cache-Control": "max-age=3600"}
    )


def create_app(
    mpris: Any,
    volume: Volume,
    device: Any = None,
    web_dir: Path | None = None,
    art_cache: ArtCache | None = None,
    icons: IconResolver | None = None,
    start_background: bool = True,
    mic: Any = None,
    macros: Any = None,
    lyrics: Any = None,
    stats: Any = None,
    settings: Settings | None = None,
    device_module: Any = None,
    port: int = config.DEFAULT_PORT,
    log_buffer: Any = None,
    token: str | None = None,
    **hub_kwargs,
) -> web.Application:
    """Build the app. With ``start_background`` the volume queue worker and the
    periodic state loop run for the app's lifetime (mpris/pactl/device tasks are
    started by ``__main__``)."""
    app = web.Application()
    hub = Hub(
        mpris, volume, device=device, art=art_cache, icons=icons,
        mic=mic, macros=macros, lyrics=lyrics, stats=stats,
        settings=settings, device_module=device_module, port=port, **hub_kwargs,
    )
    app[HUB_KEY] = hub
    app[WEB_DIR_KEY] = Path(web_dir) if web_dir is not None else config.web_dir()
    app.router.add_get("/", index)
    app.router.add_get("/health", health)
    app.router.add_get("/ws", ws_handler)
    app.router.add_get("/art", art)
    app.router.add_get("/icon/{id}", icon)
    app.router.add_get("/static/{path:.*}", static)
    from . import api

    api.setup(app, hub, token=token, log_buffer=log_buffer)

    async def background(app_: web.Application):
        tasks = []
        if start_background:
            tasks.append(asyncio.ensure_future(volume.run_queue()))
            tasks.append(asyncio.ensure_future(hub.periodic_loop()))
            if macros is not None:
                tasks.append(asyncio.ensure_future(macros.watch()))
            if hub.settings.path is not None:
                tasks.append(asyncio.ensure_future(hub.settings.watch()))
        hub.sync_selection()
        hub.start_discord()
        yield
        await hub.close()
        for t in tasks + list(hub._tasks):
            t.cancel()
        await asyncio.gather(*tasks, *list(hub._tasks), return_exceptions=True)
        for c in list(hub.conns):
            await c.ws.close()
        await hub.art.close()

    async def close_websockets(app_: web.Application) -> None:
        # Runs before aiohttp waits for in-flight handlers; open /ws handlers would
        # otherwise block shutdown (the Car Thing reconnects on its own).
        await asyncio.gather(
            *(c.ws.close(code=WSCloseCode.GOING_AWAY, message=b"server shutdown") for c in list(hub.conns)),
            return_exceptions=True,
        )

    app.on_shutdown.append(close_websockets)
    app.cleanup_ctx.append(background)
    return app
