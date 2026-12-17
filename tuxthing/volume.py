"""Volume: the current player's stream (pactl sink-inputs) or the system sink (wpctl),
an ordered step queue, and a `pactl subscribe` watcher.

The command runner and the watcher's process spawner are injectable so tests
never touch the real system volume.
"""

from __future__ import annotations

import asyncio
import json
import logging
import re
import shutil
from collections import deque
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from . import config
from .streams import StreamMatch, resolve_player_streams

log = logging.getLogger(__name__)

SINK = "@DEFAULT_AUDIO_SINK@"   # wpctl (PipeWire/WirePlumber)
PA_SINK = "@DEFAULT_SINK@"      # pactl fallback (PulseAudio, or PipeWire without wpctl)
_PA_PCT_RE = re.compile(r"/\s*(\d+)%")
PLAYER, SYSTEM = "player", "system"

# runner(argv) -> (returncode, stdout)
Runner = Callable[[list[str]], Awaitable[tuple[int, str]]]


async def run_command(argv: list[str], timeout: float = 5.0) -> tuple[int, str]:
    """Run a command, return (returncode, stdout). Never raises for process errors."""
    try:
        proc = await asyncio.create_subprocess_exec(
            *argv,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
    except OSError as e:
        log.warning("cannot run %s: %s", argv[0], e)
        return 127, ""
    try:
        out, err = await asyncio.wait_for(proc.communicate(), timeout)
    except asyncio.TimeoutError:
        proc.kill()
        await proc.wait()
        log.warning("%s timed out", " ".join(argv))
        return 124, ""
    if proc.returncode != 0:
        log.debug("%s -> %s: %s", " ".join(argv), proc.returncode, err.decode(errors="replace").strip())
    return proc.returncode or 0, out.decode(errors="replace")


_VOL_RE = re.compile(r"Volume:\s*([0-9]*\.?[0-9]+)")


def parse_pactl_volume(text: str) -> int | None:
    """Parse `pactl get-sink-volume` output -> percent 0..100 (first channel)."""
    m = _PA_PCT_RE.search(text)
    if not m:
        return None
    return max(0, min(100, int(m.group(1))))


def detect_system_backend() -> str:
    """'wpctl' when WirePlumber's CLI exists, else 'pactl' (PulseAudio protocol)."""
    return "wpctl" if shutil.which("wpctl") else "pactl"


def parse_volume(text: str) -> tuple[int, bool] | None:
    """Parse `wpctl get-volume` output -> (percent 0..100, muted)."""
    m = _VOL_RE.search(text)
    if not m:
        return None
    level = int(round(float(m.group(1)) * 100))
    level = max(0, min(100, level))
    return level, "[MUTED]" in text


@dataclass(frozen=True)
class PlayerRef:
    """The current player, as needed to find its streams."""

    id: str
    name: str  # display name for state.volume.name
    identity: str = ""
    owner_pid: int | None = None


# provider() -> current player (or None). Called at execution time of every op/refresh.
PlayerProvider = Callable[[], Awaitable[PlayerRef | None]]


@dataclass(frozen=True)
class Target:
    kind: str  # PLAYER | SYSTEM
    player: PlayerRef | None = None
    match: StreamMatch | None = None


@dataclass
class _Op:
    kind: str  # "step" | "mute_toggle"
    steps: int = 0
    conn: Any = None
    ack_id: int = 0


class Volume:
    """Volume state of the current target + strictly ordered operation queue.

    The target is the current player's sink-input(s) if it has any, else the
    system default sink. It is resolved fresh for every refresh and every queued
    operation. ``on_applied(acks)`` is called after each batch with
    ``[(conn, ack_id), ...]`` (possibly empty for mute toggles); ``on_change()``
    whenever level/mute/target changes after a refresh.
    """

    def __init__(
        self,
        runner: Runner = run_command,
        step_percent: int = config.VOLUME_STEP,
        on_change: Callable[[], None] | None = None,
        on_applied: Callable[[list[tuple[Any, int]]], None] | None = None,
        player_provider: PlayerProvider | None = None,
        system_backend: str = "auto",
    ) -> None:
        self._run = runner
        if system_backend == "auto":
            # Detect only for the real runner; injected (test) runners default to wpctl.
            system_backend = detect_system_backend() if runner is run_command else "wpctl"
        if system_backend not in ("wpctl", "pactl"):
            raise ValueError(f"unknown system volume backend {system_backend!r}")
        self.system_backend = system_backend
        self.step_percent = step_percent
        self.on_change = on_change
        self.on_applied = on_applied
        self.player_provider = player_provider
        self.level: int = 0
        self.muted: bool = False
        self.target: str = SYSTEM
        self.player_id: str | None = None
        self.name: str = "System"
        self.known = False
        self._queue: deque[_Op] = deque()
        self._wakeup = asyncio.Event()
        self._refresh_lock = asyncio.Lock()

    # ---------------------------------------------------------------- target
    async def _sink_inputs(self) -> list:
        rc, out = await self._run(["pactl", "-f", "json", "list", "sink-inputs"])
        if rc != 0:
            return []
        try:
            data = json.loads(out)
        except ValueError:
            log.debug("cannot parse pactl sink-inputs JSON")
            return []
        return data if isinstance(data, list) else []

    async def resolve_target(self) -> Target:
        """Current player's streams if any, else the system sink."""
        player = None
        if self.player_provider is not None:
            try:
                player = await self.player_provider()
            except Exception as e:
                log.debug("player provider failed: %s", e)
        if player is None:
            return Target(SYSTEM)
        match = resolve_player_streams(player.id, player.identity, player.owner_pid, await self._sink_inputs())
        if match is None:
            return Target(SYSTEM, player)
        return Target(PLAYER, player, match)

    def state_json(self) -> dict:
        return {
            "level": int(self.level),
            "muted": bool(self.muted),
            "target": self.target,
            "playerId": self.player_id,
            "name": self.name,
        }

    # ------------------------------------------------------------------ reads
    async def _read_system(self) -> tuple[int, bool] | None:
        if self.system_backend == "pactl":
            rc, out = await self._run(["pactl", "get-sink-volume", PA_SINK])
            level = parse_pactl_volume(out) if rc == 0 else None
            if level is None:
                return None
            rc, out = await self._run(["pactl", "get-sink-mute", PA_SINK])
            return level, rc == 0 and "yes" in out.lower()
        rc, out = await self._run(["wpctl", "get-volume", SINK])
        return parse_volume(out) if rc == 0 else None

    async def refresh(self) -> bool:
        """Re-resolve the target and re-read its volume. Returns True if anything changed."""
        async with self._refresh_lock:
            before = (self.known, self.state_json())
            tgt = await self.resolve_target()
            if tgt.kind == PLAYER:
                assert tgt.match is not None and tgt.player is not None
                level, muted = tgt.match.level, tgt.match.muted
                self.target, self.player_id, self.name = PLAYER, tgt.player.id, tgt.player.name
            else:
                parsed = await self._read_system()
                if parsed is None:
                    return False
                level, muted = parsed
                self.target, self.player_id, self.name = SYSTEM, None, "System"
            self.level, self.muted, self.known = level, muted, True
            changed = before != (True, self.state_json())
        if changed:
            log.debug("volume: %s", self.state_json())
            if self.on_change:
                self.on_change()
        return changed

    # ----------------------------------------------------------------- writes
    async def apply_steps(self, steps: int, target: Target | None = None) -> None:
        """Apply ±steps detents now (not queued). Up-steps while muted unmute."""
        if steps == 0:
            return
        tgt = target or await self.resolve_target()
        if tgt.kind == PLAYER:
            m = tgt.match
            assert m is not None
            new = max(0, min(100, m.level + steps * self.step_percent))
            if steps > 0 and m.muted:
                for idx in m.indices:
                    await self._run(["pactl", "set-sink-input-mute", str(idx), "0"])
            for idx in m.indices:
                await self._run(["pactl", "set-sink-input-volume", str(idx), f"{new}%"])
            return
        if steps > 0:
            parsed = await self._read_system() if not self.known or self.target != SYSTEM else (self.level, self.muted)
            if parsed is not None and parsed[1]:
                await self._set_system_mute("0")
        amount = abs(steps) * self.step_percent
        if self.system_backend == "pactl":
            # pactl's relative steps don't cap at 100%: compute an absolute, clamped level.
            current = await self._read_system()
            base = current[0] if current is not None else self.level
            new = max(0, min(100, base + (amount if steps > 0 else -amount)))
            await self._run(["pactl", "set-sink-volume", PA_SINK, f"{new}%"])
            return
        sign = "+" if steps > 0 else "-"
        await self._run(["wpctl", "set-volume", "-l", "1.0", SINK, f"{amount}%{sign}"])

    async def _set_system_mute(self, value: str) -> None:
        """value: "0", "1" or "toggle"."""
        if self.system_backend == "pactl":
            await self._run(["pactl", "set-sink-mute", PA_SINK, value])
        else:
            await self._run(["wpctl", "set-mute", SINK, value])

    async def apply_mute_toggle(self, target: Target | None = None) -> None:
        tgt = target or await self.resolve_target()
        if tgt.kind == PLAYER:
            m = tgt.match
            assert m is not None
            # Explicit value (not "toggle") keeps several streams of one player in sync.
            value = "0" if m.muted else "1"
            for idx in m.indices:
                await self._run(["pactl", "set-sink-input-mute", str(idx), value])
            return
        await self._set_system_mute("toggle")

    # ------------------------------------------------------------------ queue
    def enqueue_step(self, conn: Any, ack_id: int, steps: int) -> None:
        self._queue.append(_Op("step", steps=steps, conn=conn, ack_id=ack_id))
        self._wakeup.set()

    def enqueue_mute_toggle(self) -> None:
        self._queue.append(_Op("mute_toggle"))
        self._wakeup.set()

    @property
    def pending(self) -> int:
        return len(self._queue)

    async def run_queue(self) -> None:
        """Worker: process operations strictly in order, forever.

        Each operation resolves its target (current player's streams or the
        system sink) when it executes. Consecutive same-direction steps already
        waiting in the queue are coalesced; every id in the batch is acknowledged.
        """
        while True:
            while not self._queue:
                self._wakeup.clear()
                await self._wakeup.wait()
            op = self._queue.popleft()
            batch = [op]
            if op.kind == "step":
                while self._queue:
                    nxt = self._queue[0]
                    if nxt.kind != "step" or (nxt.steps > 0) != (op.steps > 0):
                        break
                    batch.append(self._queue.popleft())
            try:
                if op.kind == "step":
                    await self.apply_steps(sum(b.steps for b in batch))
                else:
                    await self.apply_mute_toggle()
                await self.refresh()
            except asyncio.CancelledError:
                raise
            except Exception:
                log.exception("volume operation failed")
            acks: list[tuple[Any, int]] = [(b.conn, b.ack_id) for b in batch if b.kind == "step"]
            if self.on_applied:
                try:
                    self.on_applied(acks)
                except Exception:
                    log.exception("on_applied callback failed")


# --------------------------------------------------------------- pactl watcher
_EVENT_RE = re.compile(r"Event '[^']+' on (sink-input|sink|source|server) #")

# Kinds passed to the watcher callback. "resync" = (re)started, anything may have changed.
RESYNC = "resync"


def event_kind(line: str) -> str | None:
    """'sink' | 'sink-input' | 'source' | 'server' for relevant `pactl subscribe`
    lines, else None (source-output, client, card, module, ... are ignored)."""
    m = _EVENT_RE.search(line)
    return m.group(1) if m else None


def is_relevant_event(line: str) -> bool:
    return event_kind(line) is not None


Spawner = Callable[[], Awaitable[asyncio.subprocess.Process]]


async def _spawn_pactl() -> asyncio.subprocess.Process:
    return await asyncio.create_subprocess_exec(
        "pactl",
        "subscribe",
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )


async def watch_pactl(
    on_event: Callable[[str], None],
    spawn: Spawner = _spawn_pactl,
    restart_delay: float = 2.0,
    max_restarts: int | None = None,
) -> None:
    """Run `pactl subscribe` forever, calling ``on_event(kind)`` for sink/sink-input/source/server
    events (and ``on_event("resync")`` each time the subprocess (re)starts).

    Restarts the subprocess (after ``restart_delay``) whenever it exits.
    """
    restarts = 0
    while True:
        proc = None
        try:
            proc = await spawn()
            assert proc.stdout is not None
            # Something may have changed while we weren't watching.
            on_event(RESYNC)
            while True:
                line = await proc.stdout.readline()
                if not line:
                    break
                kind = event_kind(line.decode(errors="replace"))
                if kind is not None:
                    on_event(kind)
            await proc.wait()
            log.warning("pactl subscribe exited (rc=%s); restarting", proc.returncode)
        except asyncio.CancelledError:
            if proc is not None and proc.returncode is None:
                try:
                    proc.kill()
                    await proc.wait()
                except Exception:
                    pass
            raise
        except Exception as e:
            log.warning("pactl subscribe failed: %s; restarting", e)
        restarts += 1
        if max_restarts is not None and restarts > max_restarts:
            return
        await asyncio.sleep(restart_delay)
