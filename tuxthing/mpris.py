"""MPRIS watcher on the session bus (dbus-next, asyncio, low-level messages).

Keeps ``players`` (bus name -> PlayerState) up to date and calls ``on_change()``
(synchronously, no args) whenever anything a client would see changes.
Every D-Bus call is guarded: players vanishing mid-call never raise out.
"""

from __future__ import annotations

import asyncio
import logging
import time
from dataclasses import dataclass, field
from typing import Any, Callable

from dbus_next import BusType, Message, MessageType, Variant
from dbus_next.aio import MessageBus
from dbus_next.validators import is_object_path_valid

log = logging.getLogger(__name__)

MPRIS_PREFIX = "org.mpris.MediaPlayer2."
MPRIS_PATH = "/org/mpris/MediaPlayer2"
ROOT_IFACE = "org.mpris.MediaPlayer2"
PLAYER_IFACE = "org.mpris.MediaPlayer2.Player"
PROPS_IFACE = "org.freedesktop.DBus.Properties"
NO_TRACK = "/org/mpris/MediaPlayer2/TrackList/NoTrack"

CALL_TIMEOUT = 3.0


def now_ms() -> int:
    return int(time.time() * 1000)


@dataclass
class PlayerState:
    id: str  # well-known bus name
    owner: str = ""  # unique name
    identity: str = ""
    desktop_entry: str = ""
    status: str = "Stopped"
    title: str = ""
    artist: str = ""
    album: str = ""
    art_url: str | None = None
    length_us: int | None = None
    track_id: str | None = None
    position_us: int = 0
    position_at: int = field(default_factory=now_ms)  # ms epoch when position_us was valid
    rate: float = 1.0
    can_seek: bool = False
    can_go_next: bool = False
    can_go_previous: bool = False
    can_play_pause: bool = False
    _can_play: bool = field(default=False, repr=False)
    _can_pause: bool = field(default=False, repr=False)

    @property
    def name(self) -> str:
        if self.identity:
            return self.identity
        suffix = self.id[len(MPRIS_PREFIX):] if self.id.startswith(MPRIS_PREFIX) else self.id
        return suffix.split(".")[0].capitalize()

    @property
    def has_metadata(self) -> bool:
        return bool(self.title or self.artist)

    def position_now_ms(self, at_ms: int | None = None) -> int:
        """Extrapolated position in ms at ``at_ms`` (default now)."""
        at = now_ms() if at_ms is None else at_ms
        pos = self.position_us / 1000.0
        if self.status == "Playing":
            pos += max(0, at - self.position_at) * (self.rate or 0.0)
        if self.length_us:
            pos = min(pos, self.length_us / 1000.0)
        return max(0, int(pos))


# ----------------------------------------------------------- value helpers
def _unwrap(v: Any) -> Any:
    while isinstance(v, Variant):
        v = v.value
    return v


def _as_str(v: Any) -> str:
    v = _unwrap(v)
    if v is None:
        return ""
    if isinstance(v, (list, tuple)):
        return ", ".join(str(_unwrap(x)) for x in v if _unwrap(x))
    return str(v)


def _as_int(v: Any) -> int | None:
    v = _unwrap(v)
    if v is None or isinstance(v, bool):
        return None
    try:
        return int(float(v))
    except (TypeError, ValueError):
        return None


def apply_metadata(p: PlayerState, md: dict) -> None:
    md = {k: _unwrap(v) for k, v in (md or {}).items()}
    p.title = _as_str(md.get("xesam:title"))
    p.artist = _as_str(md.get("xesam:artist"))
    p.album = _as_str(md.get("xesam:album"))
    art = _as_str(md.get("mpris:artUrl")).strip()
    p.art_url = art or None
    length = _as_int(md.get("mpris:length"))
    p.length_us = length if length and length > 0 else None
    tid = _as_str(md.get("mpris:trackid"))
    p.track_id = tid or None


def apply_player_props(p: PlayerState, props: dict) -> None:
    """Apply a (partial) dict of org.mpris.MediaPlayer2.Player properties."""
    props = {k: _unwrap(v) for k, v in props.items()}
    if "PlaybackStatus" in props:
        st = str(props["PlaybackStatus"])
        p.status = st if st in ("Playing", "Paused", "Stopped") else "Stopped"
    if "Metadata" in props:
        apply_metadata(p, props["Metadata"] or {})
    if "Rate" in props:
        try:
            p.rate = float(props["Rate"])
        except (TypeError, ValueError):
            p.rate = 1.0
    if "Position" in props:
        pos = _as_int(props["Position"])
        if pos is not None:
            p.position_us = max(0, pos)
            p.position_at = now_ms()
    for key, attr in (
        ("CanSeek", "can_seek"),
        ("CanGoNext", "can_go_next"),
        ("CanGoPrevious", "can_go_previous"),
    ):
        if key in props:
            setattr(p, attr, bool(props[key]))
    # MPRIS has no CanPlayPause; PlayPause works if the player can play or pause.
    if "CanPause" in props or "CanPlay" in props:
        p._can_play = bool(props.get("CanPlay", p._can_play))
        p._can_pause = bool(props.get("CanPause", p._can_pause))
        p.can_play_pause = p._can_play or p._can_pause


class MprisWatcher:
    def __init__(self, on_change: Callable[[], None] | None = None) -> None:
        self.on_change = on_change
        self.players: dict[str, PlayerState] = {}
        self._bus: MessageBus | None = None
        self._tasks: set[asyncio.Task] = set()
        self._owners: dict[str, str] = {}  # latest known owner per MPRIS name
        self._pids: dict[str, int] = {}  # unique bus name -> process id (cache)

    # ------------------------------------------------------------ plumbing
    def _changed(self) -> None:
        if self.on_change:
            try:
                self.on_change()
            except Exception:
                log.exception("on_change callback failed")

    def _spawn(self, coro) -> None:
        t = asyncio.ensure_future(coro)
        self._tasks.add(t)
        t.add_done_callback(self._tasks.discard)

    async def _call(
        self, dest: str, path: str, iface: str, member: str, signature: str = "", body: list | None = None
    ) -> list | None:
        bus = self._bus
        if bus is None or not bus.connected:
            return None
        msg = Message(
            destination=dest, path=path, interface=iface, member=member, signature=signature, body=body or []
        )
        try:
            reply = await asyncio.wait_for(bus.call(msg), CALL_TIMEOUT)
        except asyncio.TimeoutError:
            log.debug("%s.%s on %s timed out", iface, member, dest)
            return None
        except Exception as e:  # bus errors, disconnects
            log.debug("%s.%s on %s failed: %s", iface, member, dest, e)
            return None
        if reply is None or reply.message_type == MessageType.ERROR:
            if reply is not None:
                log.debug("%s.%s on %s: %s %s", iface, member, dest, reply.error_name, reply.body)
            return None
        return reply.body

    async def _get_all(self, dest: str, iface: str) -> dict | None:
        body = await self._call(dest, MPRIS_PATH, PROPS_IFACE, "GetAll", "s", [iface])
        return body[0] if body else None

    async def _get(self, dest: str, iface: str, prop: str) -> Any:
        body = await self._call(dest, MPRIS_PATH, PROPS_IFACE, "Get", "ss", [iface, prop])
        return _unwrap(body[0]) if body else None

    # ---------------------------------------------------------- lifecycle
    async def run(self) -> None:
        """Connect and watch forever; reconnects if the bus goes away. Never raises."""
        while True:
            try:
                await self._connect_and_watch()
            except asyncio.CancelledError:
                raise
            except Exception as e:
                log.warning("MPRIS watcher error: %s", e)
            self._owners.clear()
            self._pids.clear()
            if self.players:
                self.players.clear()
                self._changed()
            self._bus = None
            await asyncio.sleep(5)

    async def _connect_and_watch(self) -> None:
        bus = await MessageBus(bus_type=BusType.SESSION).connect()
        self._bus = bus
        bus.add_message_handler(self._on_message)
        rules = [
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',"
            f"member='NameOwnerChanged',arg0namespace='{ROOT_IFACE}'",
            f"type='signal',interface='{PROPS_IFACE}',member='PropertiesChanged',path='{MPRIS_PATH}'",
            f"type='signal',interface='{PLAYER_IFACE}',member='Seeked',path='{MPRIS_PATH}'",
        ]
        for rule in rules:
            await self._call(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch", "s", [rule]
            )
        names = await self._call(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames"
        )
        for name in (names[0] if names else []):
            if name.startswith(MPRIS_PREFIX):
                await self._add_player(name)
        log.info("MPRIS watcher connected; players: %s", ", ".join(self.players) or "none")
        await bus.wait_for_disconnect()
        log.warning("session bus disconnected")

    async def stop(self) -> None:
        for t in list(self._tasks):
            t.cancel()
        if self._bus is not None:
            try:
                self._bus.disconnect()
            except Exception:
                pass

    # ----------------------------------------------------------- players
    async def _add_player(self, name: str, owner: str | None = None) -> None:
        if owner is None:
            body = await self._call(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", "s", [name]
            )
            owner = body[0] if body else ""
            if owner:
                self._owners[name] = owner
        p = PlayerState(id=name, owner=owner or "")
        root = await self._get_all(name, ROOT_IFACE) or {}
        p.identity = _as_str(root.get("Identity"))
        p.desktop_entry = _as_str(root.get("DesktopEntry"))
        props = await self._get_all(name, PLAYER_IFACE)
        if props is None:
            log.debug("player %s has no readable Player interface", name)
            props = {}
        apply_player_props(p, props)
        # Player may have vanished (or been replaced) while we were reading it.
        if p.owner and self._bus is not None and self._owners.get(name) == p.owner:
            self.players[name] = p
            log.info("player added: %s (%s)", name, p.name)
            self._changed()

    def _remove_player(self, name: str) -> None:
        if self.players.pop(name, None) is not None:
            log.info("player removed: %s", name)
            self._prune_pids()
            self._changed()

    def _prune_pids(self) -> None:
        live = {p.owner for p in self.players.values()}
        for owner in [o for o in self._pids if o not in live]:
            del self._pids[owner]

    async def owner_pid(self, player_id: str) -> int | None:
        """PID of the process owning the player's bus name (cached per unique name;
        a new owner means a new unique name, hence a fresh lookup)."""
        p = self.players.get(player_id)
        if p is None or not p.owner:
            return None
        if p.owner in self._pids:
            return self._pids[p.owner]
        body = await self._call(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "GetConnectionUnixProcessID", "s", [p.owner],
        )
        try:
            pid = int(body[0]) if body else None
        except (TypeError, ValueError):
            pid = None
        if pid is not None and self.players.get(player_id) is p:
            self._pids[p.owner] = pid  # failures are not cached
        return pid

    def _players_for_owner(self, owner: str) -> list[PlayerState]:
        return [p for p in self.players.values() if p.owner == owner]

    async def _refresh_position(self, p: PlayerState) -> None:
        pos = await self._get(p.id, PLAYER_IFACE, "Position")
        v = _as_int(pos)
        if v is not None and self.players.get(p.id) is p:
            p.position_us = max(0, v)
            p.position_at = now_ms()
            self._changed()

    async def refresh_all(self) -> None:
        """Re-read all Player properties (incl. Position) of every player."""
        async def one(p: PlayerState) -> None:
            props = await self._get_all(p.id, PLAYER_IFACE)
            if props is not None and self.players.get(p.id) is p:
                apply_player_props(p, props)

        if self.players:
            await asyncio.gather(*(one(p) for p in list(self.players.values())), return_exceptions=True)

    # ------------------------------------------------------------ signals
    def _on_message(self, msg: Message) -> None:
        try:
            if msg.message_type != MessageType.SIGNAL:
                return None
            if msg.member == "NameOwnerChanged" and msg.interface == "org.freedesktop.DBus":
                name, old, new = msg.body
                if not name.startswith(MPRIS_PREFIX):
                    return None
                if new:
                    self._owners[name] = new
                else:
                    self._owners.pop(name, None)
                if old and name in self.players:
                    self._remove_player(name)
                if new:
                    self._spawn(self._add_player(name, new))
            elif msg.member == "PropertiesChanged" and msg.path == MPRIS_PATH:
                iface, changed, invalidated = msg.body
                for p in self._players_for_owner(msg.sender):
                    self._on_props_changed(p, iface, changed, invalidated)
            elif msg.member == "Seeked" and msg.interface == PLAYER_IFACE:
                pos = _as_int(msg.body[0]) if msg.body else None
                for p in self._players_for_owner(msg.sender):
                    if pos is not None:
                        p.position_us = max(0, pos)
                        p.position_at = now_ms()
                        self._changed()
                    else:
                        self._spawn(self._refresh_position(p))
        except Exception:
            log.exception("error handling D-Bus signal %s", msg.member)
        return None

    def _on_props_changed(self, p: PlayerState, iface: str, changed: dict, invalidated: list) -> None:
        if iface == ROOT_IFACE:
            if "Identity" in changed:
                p.identity = _as_str(changed["Identity"])
            if "DesktopEntry" in changed:
                p.desktop_entry = _as_str(changed["DesktopEntry"])
            self._changed()
            return
        if iface != PLAYER_IFACE:
            return
        # Extrapolate up to now before status/rate change so the base stays right.
        if "PlaybackStatus" in changed or "Rate" in changed:
            p.position_us = p.position_now_ms() * 1000
            p.position_at = now_ms()
        apply_player_props(p, changed)
        self._changed()
        if invalidated:
            self._spawn(self._reread(p))
        elif {"PlaybackStatus", "Metadata", "Rate"} & set(changed):
            # Position never emits PropertiesChanged; re-read on these.
            self._spawn(self._refresh_position(p))

    async def _reread(self, p: PlayerState) -> None:
        props = await self._get_all(p.id, PLAYER_IFACE)
        if props is not None and self.players.get(p.id) is p:
            apply_player_props(p, props)
            self._changed()

    # ------------------------------------------------------------ control
    async def _player_call(self, player_id: str, member: str, signature: str = "", body: list | None = None) -> bool:
        if player_id not in self.players:
            return False
        res = await self._call(player_id, MPRIS_PATH, PLAYER_IFACE, member, signature, body)
        return res is not None

    async def play_pause(self, player_id: str) -> bool:
        return await self._player_call(player_id, "PlayPause")

    async def next(self, player_id: str) -> bool:
        return await self._player_call(player_id, "Next")

    async def previous(self, player_id: str) -> bool:
        return await self._player_call(player_id, "Previous")

    async def seek_to(self, player_id: str, position_ms: int) -> bool:
        p = self.players.get(player_id)
        if p is None:
            return False
        target_us = max(0, int(position_ms) * 1000)
        if p.length_us:
            target_us = min(target_us, p.length_us)
        tid = p.track_id
        if tid and tid != NO_TRACK and is_object_path_valid(tid):
            ok = await self._player_call(player_id, "SetPosition", "ox", [tid, target_us])
        else:
            offset = target_us - p.position_now_ms() * 1000
            ok = await self._player_call(player_id, "Seek", "x", [offset])
        if ok and self.players.get(player_id) is p:
            # Optimistic; a Seeked signal (if any) will correct it.
            p.position_us = target_us
            p.position_at = now_ms()
            self._changed()
        return ok
