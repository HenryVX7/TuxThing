import asyncio
import json

import pytest

from tuxthing.volume import (
    PlayerRef,
    Volume,
    event_kind,
    is_relevant_event,
    parse_volume,
    watch_pactl,
)

PA_NORM = 65536


def sink_input(index, app, pid=None, binary=None, level=67, muted=False, corked=False):
    v = int(round(level * PA_NORM / 100))
    props = {"application.name": app, "media.name": app, "node.name": app.lower()}
    if pid is not None:
        props["application.process.id"] = str(pid)
    if binary is not None:
        props["application.process.binary"] = binary
    return {
        "index": index,
        "corked": corked,
        "mute": muted,
        "volume": {
            "front-left": {"value": v, "value_percent": f"{level}%", "db": "x"},
            "front-right": {"value": v, "value_percent": f"{level}%", "db": "x"},
        },
        "properties": props,
    }


class FakeWpctl:
    """In-memory stand-in for wpctl (system sink) and pactl sink-inputs.
    Records every command; never touches the real system."""

    def __init__(self, level=0.40, muted=False, delay=0.0, sink_inputs=None):
        self.level = level
        self.muted = muted
        self.calls = []
        self.delay = delay
        self.sink_inputs = list(sink_inputs or [])

    def _si(self, idx):
        for si in self.sink_inputs:
            if si["index"] == int(idx):
                return si
        return None

    def si_level(self, idx):
        ch = next(iter(self._si(idx)["volume"].values()))
        return round(ch["value"] * 100 / PA_NORM)

    async def _pactl(self, argv):
        if argv[1:] == ["-f", "json", "list", "sink-inputs"]:
            return 0, json.dumps(self.sink_inputs)
        # PulseAudio-style system sink (the wpctl-less fallback); shares level/muted with wpctl.
        if argv[1:] == ["get-sink-volume", "@DEFAULT_SINK@"]:
            pct = round(self.level * 100)
            return 0, f"Volume: front-left: 1 / {pct:3d}% / 0.00 dB,   front-right: 1 / {pct:3d}% / 0.00 dB\n        balance 0.00\n"
        if argv[1:] == ["get-sink-mute", "@DEFAULT_SINK@"]:
            return 0, "Mute: " + ("yes" if self.muted else "no") + "\n"
        if argv[1] == "set-sink-volume" and argv[2] == "@DEFAULT_SINK@":
            pct = argv[3]
            assert pct.endswith("%") and pct[:-1].isdigit() and 0 <= int(pct[:-1]) <= 100, pct  # absolute, capped
            self.level = int(pct[:-1]) / 100
            return 0, ""
        if argv[1] == "set-sink-mute" and argv[2] == "@DEFAULT_SINK@":
            self.muted = (not self.muted) if argv[3] == "toggle" else argv[3] == "1"
            return 0, ""
        si = self._si(argv[2]) if len(argv) > 2 else None
        if si is None:
            return 1, ""
        if argv[1] == "set-sink-input-volume":
            pct = argv[3]
            assert pct.endswith("%") and pct[:-1].isdigit(), pct  # absolute only
            assert 0 <= int(pct[:-1]) <= 100
            v = int(round(int(pct[:-1]) * PA_NORM / 100))
            for ch in si["volume"].values():
                ch["value"], ch["value_percent"] = v, pct
            return 0, ""
        if argv[1] == "set-sink-input-mute":
            si["mute"] = (not si["mute"]) if argv[3] == "toggle" else argv[3] == "1"
            return 0, ""
        return 1, ""

    async def __call__(self, argv):
        self.calls.append(list(argv))
        if self.delay:
            await asyncio.sleep(self.delay)
        if argv[0] == "pactl":
            return await self._pactl(argv)
        assert argv[0] == "wpctl"
        if argv[1] == "get-volume":
            return 0, f"Volume: {self.level:.2f}" + (" [MUTED]" if self.muted else "") + "\n"
        if argv[1] == "set-mute":
            self.muted = (not self.muted) if argv[-1] == "toggle" else argv[-1] == "1"
            return 0, ""
        if argv[1] == "set-volume":
            assert argv[2:4] == ["-l", "1.0"]
            amount = argv[-1]
            pct = int(amount[:-2]) / 100
            self.level += pct if amount.endswith("+") else -pct
            self.level = round(min(1.0, max(0.0, self.level)), 4)
            return 0, ""
        return 1, ""


def test_parse_volume():
    assert parse_volume("Volume: 0.40") == (40, False)
    assert parse_volume("Volume: 0.40 [MUTED]\n") == (40, True)
    assert parse_volume("Volume: 0.555") == (56, False)
    assert parse_volume("Volume: 1.00") == (100, False)
    assert parse_volume("Volume: 1.20") == (100, False)
    assert parse_volume("garbage") is None


def test_relevant_events():
    assert is_relevant_event("Event 'change' on sink #56")
    assert is_relevant_event("Event 'change' on server #-1")
    assert is_relevant_event("Event 'change' on sink-input #12")
    assert event_kind("Event 'new' on sink-input #12") == "sink-input"
    assert event_kind("Event 'remove' on sink-input #12") == "sink-input"
    assert not is_relevant_event("Event 'new' on client #3")
    assert not is_relevant_event("Event 'change' on source-output #4")
    assert event_kind("Event 'change' on source #4") == "source"
    assert event_kind("Event 'new' on source #87") == "source"
    assert event_kind("Event 'change' on sink #56") == "sink"
    assert event_kind("Event 'change' on server #-1") == "server"
    assert event_kind("Event 'remove' on card #2") is None


async def test_refresh_and_change_callback():
    fake = FakeWpctl(0.40)
    changes = []
    v = Volume(runner=fake, on_change=lambda: changes.append(1))
    assert await v.refresh() is True
    assert (v.level, v.muted) == (40, False)
    assert await v.refresh() is False
    assert len(changes) == 1
    fake.muted = True
    assert await v.refresh() is True
    assert v.muted is True


async def test_apply_steps_commands():
    fake = FakeWpctl(0.40)
    v = Volume(runner=fake)
    await v.refresh()
    fake.calls.clear()
    await v.apply_steps(3)
    assert fake.calls == [["wpctl", "set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "6%+"]]
    fake.calls.clear()
    await v.apply_steps(-1)
    assert fake.calls == [["wpctl", "set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "2%-"]]


async def test_up_step_unmutes_down_step_does_not():
    fake = FakeWpctl(0.40, muted=True)
    v = Volume(runner=fake)
    await v.refresh()
    fake.calls.clear()
    await v.apply_steps(-1)
    assert ["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "0"] not in fake.calls
    assert fake.muted
    await v.apply_steps(1)
    assert fake.calls[-2] == ["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "0"]
    assert not fake.muted


async def test_queue_strict_order_and_acks():
    fake = FakeWpctl(0.40, delay=0.001)
    acks = []
    v = Volume(runner=fake, on_applied=lambda a: acks.extend(a))
    await v.refresh()
    worker = asyncio.ensure_future(v.run_queue())
    try:
        for i, s in enumerate([1, 1, -1, 1, -1, -1], start=1):
            v.enqueue_step("c1", i, s)
        for _ in range(200):
            await asyncio.sleep(0.005)
            if len(acks) == 6:
                break
        assert [a for _, a in acks] == [1, 2, 3, 4, 5, 6]
        assert v.level == 40
        # coalescing only merges same-direction runs, never reorders
        sets = [c[-1] for c in fake.calls if c[1] == "set-volume"]
        signs = [s[-1] for s in sets]
        assert signs == ["+", "-", "+", "-"]
    finally:
        worker.cancel()


async def test_queue_clamps_at_100_like_wpctl():
    fake = FakeWpctl(0.98)
    v = Volume(runner=fake)
    worker = asyncio.ensure_future(v.run_queue())
    try:
        v.enqueue_step("c", 1, 5)
        for _ in range(100):
            await asyncio.sleep(0.005)
            if v.pending == 0 and v.level == 100:
                break
        assert v.level == 100
    finally:
        worker.cancel()


async def test_mute_toggle_in_queue_order():
    fake = FakeWpctl(0.40)
    applied = []
    v = Volume(runner=fake, on_applied=lambda a: applied.append(a))
    await v.refresh()
    worker = asyncio.ensure_future(v.run_queue())
    try:
        v.enqueue_mute_toggle()
        v.enqueue_step("c", 1, 1)  # up-step while muted -> unmute
        for _ in range(100):
            await asyncio.sleep(0.005)
            if len(applied) == 2:
                break
        assert applied == [[], [("c", 1)]]
        assert v.muted is False and v.level == 42
        kinds = [c[1:] for c in fake.calls if c[1] != "get-volume"]
        assert kinds[0] == ["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]
        assert kinds[1] == ["set-mute", "@DEFAULT_AUDIO_SINK@", "0"]
    finally:
        worker.cancel()


async def test_runner_failure_does_not_kill_queue():
    calls = []

    async def broken(argv):
        calls.append(argv)
        raise RuntimeError("boom")

    acks = []
    v = Volume(runner=broken, on_applied=lambda a: acks.extend(a))
    v.known = True
    worker = asyncio.ensure_future(v.run_queue())
    try:
        v.enqueue_step("c", 1, -1)
        v.enqueue_step("c", 2, 1)
        for _ in range(100):
            await asyncio.sleep(0.005)
            if len(acks) == 2:
                break
        assert [a for _, a in acks] == [1, 2]
        assert not worker.done()
    finally:
        worker.cancel()


class FakeProc:
    def __init__(self, lines):
        self.stdout = asyncio.StreamReader()
        for line in lines:
            self.stdout.feed_data(line.encode() + b"\n")
        self.stdout.feed_eof()
        self.returncode = None

    async def wait(self):
        self.returncode = 0
        return 0

    def kill(self):
        self.returncode = -9


async def test_watch_pactl_events_and_restart():
    spawns = []
    events = []

    async def spawn():
        spawns.append(1)
        return FakeProc(
            [
                "Event 'change' on sink #56",
                "Event 'change' on sink-input #3",
                "Event 'change' on server #-1",
                "Event 'new' on client #9",
                "Event 'change' on source #87",
                "Event 'change' on source-output #5",
            ]
        )

    await watch_pactl(events.append, spawn=spawn, restart_delay=0, max_restarts=1)
    assert len(spawns) == 2  # restarted after the process ended
    assert events == ["resync", "sink", "sink-input", "server", "source"] * 2


async def test_watch_pactl_spawn_failure_retries():
    attempts = []

    async def spawn():
        attempts.append(1)
        raise FileNotFoundError("pactl")

    await watch_pactl(lambda k: None, spawn=spawn, restart_delay=0, max_restarts=2)
    assert len(attempts) == 3


# ------------------------------------------------------- v5: player streams
SPOTIFY = "org.mpris.MediaPlayer2.spotify"
FIREFOX = "org.mpris.MediaPlayer2.firefox.instance_1_109"


def provider(ref):
    async def p():
        return ref

    return p


def pactl_writes(fake):
    return [c for c in fake.calls if c[0] == "pactl" and c[1] != "-f"]


def wpctl_writes(fake):
    return [c for c in fake.calls if c[0] == "wpctl" and c[1] != "get-volume"]


async def run_ops(v, n_acks_or_cond, timeout=2.0):
    acks = []
    v.on_applied = lambda a: acks.append(a)
    worker = asyncio.ensure_future(v.run_queue())
    try:
        for _ in range(int(timeout / 0.005)):
            await asyncio.sleep(0.005)
            if v.pending == 0 and len(acks) >= n_acks_or_cond:
                break
    finally:
        worker.cancel()
    return acks


async def test_refresh_targets_player_stream():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(846, "Spotify", level=76)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    assert await v.refresh() is True
    assert v.state_json() == {"level": 76, "muted": False, "target": "player", "playerId": SPOTIFY, "name": "Spotify"}
    assert not any(c[0] == "wpctl" for c in fake.calls)  # system not read


async def test_falls_back_to_system_without_stream_or_player():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(834, "Firefox", pid=2611)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    assert v.state_json() == {"level": 40, "muted": False, "target": "system", "playerId": None, "name": "System"}
    v.player_provider = provider(None)
    await v.refresh()
    assert v.target == "system"


async def test_steps_set_absolute_stream_volume_clamped():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(846, "Spotify", level=76)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    fake.calls.clear()
    v.enqueue_step("c", 1, 1)
    await run_ops(v, 1)
    assert pactl_writes(fake) == [["pactl", "set-sink-input-volume", "846", "78%"]]
    assert wpctl_writes(fake) == []
    assert v.level == 78

    fake.calls.clear()
    v.enqueue_step("c", 2, 20)  # 78 + 40 -> clamped to 100 (no boost)
    await run_ops(v, 1)
    assert pactl_writes(fake) == [["pactl", "set-sink-input-volume", "846", "100%"]]
    fake.calls.clear()
    v.enqueue_step("c", 3, -60)
    await run_ops(v, 1)
    assert pactl_writes(fake) == [["pactl", "set-sink-input-volume", "846", "0%"]]


async def test_steps_in_order_with_fresh_level_each_op():
    fake = FakeWpctl(0.40, delay=0.001, sink_inputs=[sink_input(846, "Spotify", level=50)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    for i, s in enumerate([1, 1, -1, 1, -1, -1], start=1):
        v.enqueue_step("c", i, s)
    acks = await run_ops(v, 4)
    assert [a for batch in acks for _, a in batch] == [1, 2, 3, 4, 5, 6]
    assert fake.si_level(846) == 50 and v.level == 50


async def test_up_step_unmutes_player_stream_down_does_not():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(846, "Spotify", level=60, muted=True)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    v.enqueue_step("c", 1, -1)
    await run_ops(v, 1)
    assert ["pactl", "set-sink-input-mute", "846", "0"] not in fake.calls
    assert v.muted is True
    v.enqueue_step("c", 2, 1)
    await run_ops(v, 1)
    writes = pactl_writes(fake)
    assert writes[-2:] == [["pactl", "set-sink-input-mute", "846", "0"], ["pactl", "set-sink-input-volume", "846", "60%"]]
    assert v.muted is False and v.level == 60


async def test_mute_toggle_targets_player_stream():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(846, "Spotify", level=60)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    v.enqueue_mute_toggle()
    await run_ops(v, 1)
    assert pactl_writes(fake) == [["pactl", "set-sink-input-mute", "846", "1"]]
    assert wpctl_writes(fake) == []
    assert v.muted is True
    v.enqueue_mute_toggle()
    await run_ops(v, 1)
    assert pactl_writes(fake)[-1] == ["pactl", "set-sink-input-mute", "846", "0"]


async def test_all_matched_streams_set_and_reported_from_uncorked():
    fake = FakeWpctl(0.40, sink_inputs=[
        sink_input(10, "Firefox", pid=2611, level=30, corked=True),
        sink_input(11, "Firefox", pid=2611, level=80),
        sink_input(12, "Spotify", level=50),
    ])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(FIREFOX, "Mozilla firefox", "Mozilla firefox", 2611)))
    await v.refresh()
    assert v.level == 80
    fake.calls.clear()
    v.enqueue_step("c", 1, -1)
    v.enqueue_mute_toggle()
    await run_ops(v, 2)
    assert pactl_writes(fake) == [
        ["pactl", "set-sink-input-volume", "10", "78%"],
        ["pactl", "set-sink-input-volume", "11", "78%"],
        ["pactl", "set-sink-input-mute", "10", "1"],
        ["pactl", "set-sink-input-mute", "11", "1"],
    ]
    assert fake.si_level(12) == 50


async def test_target_resolved_at_execution_time():
    fake = FakeWpctl(0.40, delay=0.001, sink_inputs=[sink_input(846, "Spotify", level=50)])
    current = {"ref": PlayerRef(SPOTIFY, "Spotify", "Spotify")}

    async def prov():
        return current["ref"]

    v = Volume(runner=fake, player_provider=prov)
    await v.refresh()
    v.enqueue_step("c", 1, 1)
    acks = await run_ops(v, 1)
    current["ref"] = None  # player went away -> next op goes to the system sink
    v.enqueue_step("c", 2, 1)
    acks = await run_ops(v, 1)
    assert fake.si_level(846) == 52
    assert ["wpctl", "set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "2%+"] in fake.calls
    assert v.target == "system" and v.level == 42


async def test_stream_index_resolved_fresh_each_op():
    fake = FakeWpctl(0.40, sink_inputs=[sink_input(846, "Spotify", level=50)])
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    fake.sink_inputs = [sink_input(900, "Spotify", level=50)]  # stream recreated
    v.enqueue_step("c", 1, 1)
    await run_ops(v, 1)
    assert pactl_writes(fake) == [["pactl", "set-sink-input-volume", "900", "52%"]]


async def test_system_fallback_commands_unchanged():
    fake = FakeWpctl(0.40, muted=True)
    v = Volume(runner=fake, player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    fake.calls.clear()
    v.enqueue_step("c", 1, 1)
    await run_ops(v, 1)
    assert wpctl_writes(fake) == [
        ["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "0"],
        ["wpctl", "set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "2%+"],
    ]
    assert pactl_writes(fake) == []


async def test_change_callback_on_target_switch():
    fake = FakeWpctl(0.76, sink_inputs=[])
    changes = []
    v = Volume(runner=fake, on_change=lambda: changes.append(1),
               player_provider=provider(PlayerRef(SPOTIFY, "Spotify", "Spotify")))
    await v.refresh()
    assert v.target == "system" and v.level == 76
    fake.sink_inputs = [sink_input(846, "Spotify", level=76)]
    assert await v.refresh() is True  # same level, different target -> still a change
    assert len(changes) == 2


# ------------------------------------------------- PulseAudio (no wpctl) fallback
from tuxthing import volume as volmod  # noqa: E402


def test_parse_pactl_volume():
    out = "Volume: front-left: 26214 /  40% / -23.88 dB,   front-right: 26214 /  40% / -23.88 dB\n"
    assert volmod.parse_pactl_volume(out) == 40
    assert volmod.parse_pactl_volume("garbage") is None
    assert volmod.parse_pactl_volume("Volume: front-left: 1 / 153% / 11 dB") == 100


async def test_pactl_backend_reads_steps_and_mutes_without_wpctl():
    fake = FakeWpctl(level=0.96, muted=True)
    v = Volume(runner=fake, step_percent=2, system_backend="pactl")
    await v.refresh()
    assert (v.level, v.muted, v.target) == (96, True, "system")
    await v.apply_steps(3)                      # up while muted: unmute, then clamp at 100
    await v.refresh()
    assert (v.level, v.muted) == (100, False)
    await v.apply_steps(-5)
    await v.refresh()
    assert v.level == 90
    await v.apply_mute_toggle()
    await v.refresh()
    assert v.muted is True
    assert not any(c[0] == "wpctl" for c in fake.calls)
    assert ["pactl", "set-sink-mute", "@DEFAULT_SINK@", "0"] in fake.calls
    assert ["pactl", "set-sink-volume", "@DEFAULT_SINK@", "100%"] in fake.calls


def test_backend_autodetect_only_for_the_real_runner(monkeypatch):
    monkeypatch.setattr(volmod.shutil, "which", lambda name: None)
    assert Volume().system_backend == "pactl"                       # real runner, no wpctl
    assert Volume(runner=FakeWpctl()).system_backend == "wpctl"     # injected runner: stable default
    monkeypatch.setattr(volmod.shutil, "which", lambda name: "/usr/bin/" + name)
    assert Volume().system_backend == "wpctl"
    with pytest.raises(ValueError):
        Volume(runner=FakeWpctl(), system_backend="alsa")
