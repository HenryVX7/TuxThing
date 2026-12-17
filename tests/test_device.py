"""DeviceManager / install_loader tests using a fake adb runner (no real adb)."""

from __future__ import annotations

import asyncio
import subprocess
from pathlib import Path

import pytest

from tuxthing import device as dev
from tuxthing.device import DeviceManager, install_loader, install_sleepd, parse_devices

SERIAL = "SB0000000001"
PORT = 8780


class FakeAdb:
    """Simulates the adb CLI with a mutable device table.

    Like the real superbird adbd, ``adb reverse --list`` / ``--remove*`` crash
    the device: it drops off USB for good (recorded in ``self.crashed``).
    """

    def __init__(self, *, transport_ids: bool = True) -> None:
        self.calls: list[list[str]] = []
        # serial -> dict(state, superbird, hint, reverses, brightness, tid)
        self.devices: dict[str, dict] = {}
        self.adb_up = True
        self.transport_ids = transport_ids
        self.next_tid = 1
        self.fail: set[str] = set()  # substrings of shell commands that should fail
        self.reverse_fail = False
        self.crashed: list[list[str]] = []
        self.announce = False   # next `adb devices` prints "daemon not running; starting now"
        self.acl_ok = True      # whether a (re)started server would get USB permissions
        self.kills = 0
        self.trackers: list[FakeTracker] = []
        self.spawn_fail = False
        self.conf_path: Path | None = None   # host copy of /etc/supervisord.conf for sed
        self.cdp_port = 0                    # what `adb forward tcp:0 tcp:2222` reports
        self.forward_fail = False
        self.probes = 0
        self.probe_fail = False

    def _tid(self) -> int:
        self.next_tid += 1
        return self.next_tid - 1

    def add(self, serial: str, *, superbird: bool = True, hint: bool = False,
            state: str = "device", brightness: int = 108) -> None:
        self.devices[serial] = dict(state=state, superbird=superbird, hint=hint,
                                    reverses=set(), brightness=brightness, tid=self._tid(),
                                    als=True, bl_power=0)

    def unplug(self, serial: str) -> dict:
        return self.devices.pop(serial)

    def replug(self, serial: str, saved: dict) -> None:
        saved["reverses"].clear()
        saved["tid"] = self._tid()
        self.devices[serial] = saved

    def restart_server(self, *, announce: bool = True, reset_ids: bool = True) -> None:
        """adb server restart: rules gone; like real adb, transport ids restart at 1.

        ``announce``: our own `adb devices` started the server (prints the
        "daemon not running" banner). Otherwise someone else restarted it.
        """
        if reset_ids:
            self.next_tid = 1
        for d in self.devices.values():
            d["reverses"].clear()
            d["tid"] = self._tid()
            if d["state"] == dev.NOPERM_STATE and self.acl_ok:
                d["state"] = "device"
        self.announce = announce
        self.end_trackers()       # track-devices connections die with the server

    def calls_matching(self, *needle: str) -> list[list[str]]:
        return [c for c in self.calls if all(n in c for n in needle)]

    def reverse_applies(self, serial: str = SERIAL) -> int:
        return len(self.calls_matching("-s", serial, "reverse", f"tcp:{PORT}"))

    def shell_calls(self) -> list[list[str]]:
        return [c for c in self.calls if "shell" in c]

    async def __call__(self, argv: list[str], timeout: float) -> tuple[int, str, str]:
        self.calls.append(list(argv))
        assert argv[0] == "adb"
        args = argv[1:]
        if not self.adb_up:
            return 1, "", "cannot connect to daemon"
        serial = None
        if args[:1] == ["-s"]:
            serial, args = args[1], args[2:]
        if args == ["kill-server"]:
            self.kills += 1
            self.restart_server(announce=True)
            return 0, "", ""
        if args == ["devices", "-l"]:
            err = ""
            if self.announce:
                self.announce = False
                err = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\n"
            return 0, "\n".join(["List of devices attached"] + self.listing()) + "\n\n", err
        return await self._device_cmd(argv, serial, args)

    # -- track-devices ------------------------------------------------------

    def listing(self) -> list[str]:
        lines = []
        for s, d in self.devices.items():
                if d["state"] == dev.NOPERM_STATE:
                    lines.append(f"{s}\tno permissions (missing udev rules? user is in the plugdev "
                                 "group); see [http://developer.android.com/tools/device.html] "
                                 f"usb:1-6.4.2.3 transport_id:{d['tid']}")
                    continue
                extra = " product:spotify-car-thing model:Car_Thing" if d["hint"] else " product:foo model:Bar"
                if self.transport_ids:
                    extra += f" transport_id:{d['tid']}"
                lines.append(f"{s}\t{d['state']} usb:1-6{extra}")
        return lines

    async def spawn(self, argv: list[str]) -> "FakeTracker":
        """Spawner for DeviceManager: fake `adb track-devices -l`."""
        self.calls.append(list(argv))
        assert argv[1:] == ["track-devices", "-l"], argv
        if self.spawn_fail:
            raise FileNotFoundError("adb: not found")
        t = FakeTracker()
        self.trackers.append(t)
        if not self.adb_up:
            t.end()
        else:
            self.emit()                 # real adb sends the current list right away
        return t

    def emit(self) -> None:
        """Send the current device list to every live tracker (= a change event)."""
        text = "".join(l + "\n" for l in self.listing())
        for t in self.trackers:
            if t.returncode is None:
                t.frame(text)

    def end_trackers(self) -> None:
        for t in self.trackers:
            if t.returncode is None:
                t.end()

    def live_trackers(self) -> list["FakeTracker"]:
        return [t for t in self.trackers if t.returncode is None]

    async def _device_cmd(self, argv, serial, args):
        d = self.devices.get(serial)
        if d is None or d["state"] != "device":
            return 1, "", f"error: device '{serial}' not found"
        if args[0] == "reverse":
            if args[1].startswith("--"):
                # --list / --remove / --remove-all: crash adbd, device gone
                self.crashed.append(list(argv))
                self.devices.pop(serial)
                return 1, "", "error: protocol fault (couldn't read status length): Success"
            if self.reverse_fail:
                return 1, "", "error: closed"
            d["reverses"].add(f"{args[1]} {args[2]}")
            return 0, args[1].split(":")[1] + "\n", ""
        if args[0] == "shell":
            cmd = args[1]
            if any(f in cmd for f in self.fail):
                return 1, "", "failed"
            if cmd == f"cat {dev.VERSION_FILE}":
                return (0, "VERSION v8.9.2\n", "") if d["superbird"] else (1, "", "No such file")
            if cmd == dev.PROBE_CMD:
                self.probes += 1
                if self.probe_fail:
                    return 124, "", "timeout"
                return 0, (f"loader={int(d.get('loader', True))}\n"
                           f"sleepd={int(d.get('sleepd', True))}\n"), ""
            if cmd == f"cat {dev.BACKLIGHT_PATH}":
                return 0, f"{d['brightness']}\n", ""
            if cmd.startswith("sed -i ") and self.conf_path is not None:
                r = subprocess.run(["sh", "-c", cmd.replace(dev.SUPERVISORD_CONF, str(self.conf_path))],
                                   capture_output=True, text=True)
                return r.returncode, r.stdout, r.stderr
            if cmd == dev.DIM_CMD:
                d["als"] = False
                d["bl_power"] = 0
                d["brightness"] = dev.BACKLIGHT_DIM
                return 0, "", ""
            if cmd == dev.ON_CMD:
                d["als"] = True
                d["bl_power"] = 0
                return 0, "", ""
            return 0, "", ""
        if args[0] == "push":
            return 0, "1 file pushed\n", ""
        if args[0] == "forward":
            assert args[1:] != ["--list"] and not args[1].startswith("--"), args
            if self.forward_fail:
                return 1, "", "error: cannot bind"
            if args[1] == "tcp:0":
                return 0, f"{self.cdp_port}\n", ""
            return 0, "", ""
        return 1, "", f"unknown command {args}"


class FakeTracker:
    """Stands in for an `adb track-devices -l` asyncio subprocess."""

    def __init__(self) -> None:
        self.stdout = asyncio.StreamReader()
        self.returncode: int | None = None
        self.killed = False

    def frame(self, text: str) -> None:
        b = text.encode()
        self.stdout.feed_data(b"%04x" % len(b) + b)

    def end(self, rc: int = 0) -> None:
        self.returncode = rc
        if not self.stdout.at_eof():
            self.stdout.feed_eof()

    def kill(self) -> None:
        self.killed = True
        self.end(-9)

    async def wait(self) -> int | None:
        return self.returncode


def assert_no_list(fake: FakeAdb) -> None:
    bad = [c for c in fake.calls if "reverse" in c and any(a.startswith("--") for a in c)]
    assert bad == [] and fake.crashed == []
    assert not any("--list" in c for c in fake.calls)


@pytest.fixture
def fake() -> FakeAdb:
    return FakeAdb()


def make(fake: FakeAdb) -> DeviceManager:
    return DeviceManager(PORT, "adb", runner=fake, poll_interval=0.01)


def test_parse_devices() -> None:
    out = (
        "* daemon not running; starting now at tcp:5037\n"
        "List of devices attached\n"
        "SB0000000001           device usb:1-6.4 product:spotify-car-thing model:Car_Thing device:evt transport_id:1\n"
        "ABC\tunauthorized usb:1-2 transport_id:3\n\n"
    )
    d = parse_devices(out)
    assert d["SB0000000001"]["state"] == "device"
    assert d["SB0000000001"]["product"] == "spotify-car-thing"
    assert d["ABC"]["state"] == "unauthorized"


@pytest.mark.asyncio
async def test_detection_via_version_file_and_cached(fake: FakeAdb) -> None:
    fake.add(SERIAL)
    fake.add("PHONE", superbird=False)
    m = make(fake)
    assert m.connected is False
    await m.poll_once()
    assert m.connected is True
    await m.poll_once()
    await m.poll_once()
    # identity checked exactly once per serial
    assert len(fake.calls_matching("-s", SERIAL, f"cat {dev.VERSION_FILE}")) == 1
    assert len(fake.calls_matching("-s", "PHONE", f"cat {dev.VERSION_FILE}")) == 1
    # never touch the non-Car-Thing device beyond identification
    assert not fake.calls_matching("-s", "PHONE", "reverse")
    assert fake.devices["PHONE"]["reverses"] == set()


@pytest.mark.asyncio
async def test_detection_via_product_hint_skips_shell(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = make(fake)
    await m.poll_once()
    assert m.connected
    assert not fake.calls_matching(f"cat {dev.VERSION_FILE}")


@pytest.mark.asyncio
async def test_offline_and_unauthorized_ignored(fake: FakeAdb) -> None:
    fake.add(SERIAL, state="unauthorized")
    m = make(fake)
    await m.poll_once()
    assert not m.connected
    assert fake.calls == [["adb", "devices", "-l"]]


@pytest.mark.asyncio
async def test_no_device_and_adb_failure_never_raise(fake: FakeAdb) -> None:
    m = make(fake)
    await m.poll_once()
    assert not m.connected
    fake.adb_up = False
    await m.poll_once()
    assert not m.connected


@pytest.mark.asyncio
async def test_reverse_applied_once(fake: FakeAdb) -> None:
    fake.add(SERIAL)
    m = make(fake)
    for _ in range(5):
        await m.poll_once()
    applies = fake.calls_matching("-s", SERIAL, "reverse", f"tcp:{PORT}")
    assert len(applies) == 1
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    assert m.connected


@pytest.mark.asyncio
async def test_steady_state_polls_only_run_adb_devices(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = make(fake)
    await m.poll_once()
    n = len(fake.calls)
    for _ in range(10):
        await m.poll_once()
    assert fake.calls[n:] == [["adb", "devices", "-l"]] * 10
    assert m.connected
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_reverse_reapplied_after_reconnect(fake: FakeAdb) -> None:
    fake.add(SERIAL)
    m = make(fake)
    await m.poll_once()
    assert m.connected
    saved = fake.unplug(SERIAL)
    await m.poll_once()
    assert not m.connected
    fake.replug(SERIAL, saved)
    await m.poll_once()
    assert m.connected
    assert fake.reverse_applies() == 2
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    # identity still cached
    assert len(fake.calls_matching(f"cat {dev.VERSION_FILE}")) == 1
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_new_transport_id_without_disappearing_reapplies(fake: FakeAdb) -> None:
    """Fast re-enumeration between two polls: serial never absent, tid changes."""
    fake.add(SERIAL, hint=True)
    m = make(fake)
    await m.poll_once()
    fake.replug(SERIAL, fake.unplug(SERIAL))
    await m.poll_once()
    await m.poll_once()
    assert fake.reverse_applies() == 2
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    assert m.connected
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_reverse_reapplied_after_adb_server_restart(fake: FakeAdb) -> None:
    """Our poll restarts the server; transport id restarts at the SAME value (1)."""
    fake.add(SERIAL)
    m = make(fake)
    await m.poll_once()
    tid_before = fake.devices[SERIAL]["tid"]
    fake.restart_server()
    assert fake.devices[SERIAL]["tid"] == tid_before == 1
    await m.poll_once()
    await m.poll_once()
    assert m.connected
    assert fake.reverse_applies() == 2
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_external_server_restart_detected_by_new_transport_id(fake: FakeAdb) -> None:
    """Someone else restarted the server (no banner in our output); tid differs."""
    fake.add("PHONE", superbird=False)
    fake.add(SERIAL, hint=True)
    m = make(fake)
    await m.poll_once()
    assert fake.devices[SERIAL]["tid"] == 2
    fake.restart_server(announce=False)
    fake.devices[SERIAL]["tid"] = 7
    await m.poll_once()
    await m.poll_once()
    assert fake.reverse_applies() == 2
    assert m.connected


@pytest.mark.asyncio
async def test_adb_server_down_then_up_reapplies(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = make(fake)
    await m.poll_once()
    fake.adb_up = False
    await m.poll_once()
    assert not m.connected
    fake.adb_up = True
    fake.restart_server()
    await m.poll_once()
    assert m.connected
    assert fake.reverse_applies() == 2


@pytest.mark.asyncio
async def test_no_transport_id_applies_once_per_appearance() -> None:
    fake = FakeAdb(transport_ids=False)
    fake.add(SERIAL, hint=True)
    m = make(fake)
    for _ in range(4):
        await m.poll_once()
    assert fake.reverse_applies() == 1
    saved = fake.unplug(SERIAL)
    await m.poll_once()
    assert not m.connected
    fake.replug(SERIAL, saved)
    for _ in range(3):
        await m.poll_once()
    assert fake.reverse_applies() == 2
    assert m.connected
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_reverse_failure_retried_next_poll(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = make(fake)
    fake.reverse_fail = True
    await m.poll_once()
    await m.poll_once()
    assert not m.connected
    assert fake.reverse_applies() == 2
    fake.reverse_fail = False
    await m.poll_once()
    assert m.connected
    await m.poll_once()
    assert fake.reverse_applies() == 3


@pytest.mark.asyncio
async def test_no_shell_traffic_while_polling(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = make(fake)
    for _ in range(5):
        await m.poll_once()
    assert fake.shell_calls() == []


def _noperm(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True, state=dev.NOPERM_STATE)


@pytest.mark.asyncio
async def test_parse_no_permissions_line() -> None:
    out = ("List of devices attached\n"
           "SB0000000001           no permissions; see [http://developer.android.com/tools/device.html] "
           "usb:1-6.4.2.3 transport_id:1\n")
    d = parse_devices(out)
    assert d == {SERIAL: {"state": dev.NOPERM_STATE, "usb": "1-6.4.2.3", "transport_id": "1"}}


@pytest.mark.asyncio
async def test_no_permissions_kills_server_after_two_polls_and_recovers(fake: FakeAdb) -> None:
    _noperm(fake)
    t = [1000.0]
    m = DeviceManager(PORT, runner=fake, clock=lambda: t[0])
    await m.poll_once()
    assert fake.kills == 0 and not m.connected
    await m.poll_once()
    assert fake.kills == 1
    assert fake.calls[-1] == ["adb", "kill-server"]
    # ACL now fine: server restarted by next `adb devices`, device usable
    await m.poll_once()
    assert m.connected
    assert fake.reverse_applies() == 1
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_no_permissions_kill_rate_limited(fake: FakeAdb) -> None:
    fake.acl_ok = False          # stays broken after restarts
    _noperm(fake)
    t = [1000.0]
    m = DeviceManager(PORT, runner=fake, clock=lambda: t[0])
    for _ in range(10):
        await m.poll_once()
        t[0] += 2
    assert fake.kills == 1       # 20 s elapsed < 30 s
    for _ in range(10):
        await m.poll_once()
        t[0] += 2
    assert fake.kills == 2
    assert not m.connected


@pytest.mark.asyncio
async def test_single_no_permissions_poll_does_not_kill(fake: FakeAdb) -> None:
    _noperm(fake)
    m = make(fake)
    await m.poll_once()
    fake.devices[SERIAL]["state"] = "device"   # ACL applied, adb noticed by itself
    await m.poll_once()
    _noperm_again = fake.devices[SERIAL]
    _noperm_again["state"] = dev.NOPERM_STATE
    await m.poll_once()
    assert fake.kills == 0       # counter reset: never 2 consecutive


@pytest.mark.asyncio
async def test_unauthorized_does_not_kill(fake: FakeAdb) -> None:
    fake.add(SERIAL, state="unauthorized")
    m = make(fake)
    for _ in range(5):
        await m.poll_once()
    assert fake.kills == 0


@pytest.mark.asyncio
async def test_never_lists_reverse_full_scenario(fake: FakeAdb, tmp_path: Path) -> None:
    """Regression: `adb reverse --list` crashes superbird adbd. Never call it."""
    fake.add(SERIAL)
    fake.add("PHONE", superbird=False)
    m = make(fake)
    await m.poll_once()                       # connect
    for _ in range(5):
        await m.poll_once()                   # steady state
    await m.set_backlight(False)
    await m.set_backlight(True)
    fake.replug(SERIAL, fake.unplug(SERIAL))  # reconnect with new transport id
    await m.poll_once()
    saved = fake.unplug(SERIAL)               # full unplug / replug
    await m.poll_once()
    fake.replug(SERIAL, saved)
    await m.poll_once()
    fake.restart_server()                     # adb server restart
    await m.poll_once()
    fake.adb_up = False
    await m.poll_once()
    fake.adb_up = True
    await m.poll_once()
    fake.devices[SERIAL]["state"] = dev.NOPERM_STATE   # no-permissions recovery
    await m.poll_once()
    await m.poll_once()
    await m.poll_once()
    assert fake.kills == 1
    await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    await install_sleepd(PORT, adb="adb", runner=fake)
    await m.poll_once()
    assert m.connected
    assert SERIAL in fake.devices             # never crashed
    assert_no_list(fake)
    assert not any(a.startswith("--remove") for c in fake.calls for a in c)


@pytest.mark.asyncio
async def test_backlight_dim_stops_als_and_on_restarts_it(fake: FakeAdb) -> None:
    fake.add(SERIAL, brightness=140)
    m = make(fake)
    await m.poll_once()
    await m.set_backlight(False)
    d = fake.devices[SERIAL]
    assert (d["als"], d["brightness"], d["bl_power"]) == (False, dev.BACKLIGHT_DIM, 0)
    await m.set_backlight(True)
    assert d["als"] is True and d["bl_power"] == 0
    # one adb shell call each
    assert [c[-1] for c in fake.shell_calls() if "supervisorctl" in c[-1]] == [dev.DIM_CMD, dev.ON_CMD]


def test_backlight_commands() -> None:
    assert dev.DIM_CMD.index("supervisorctl stop backlight") < dev.DIM_CMD.index("echo 12 >")
    assert "echo 0 > /sys/class/backlight/aml-bl/bl_power" in dev.DIM_CMD
    assert "supervisorctl start backlight" in dev.ON_CMD
    assert dev.ON_CMD.endswith("echo 0 > /sys/class/backlight/aml-bl/bl_power")


@pytest.mark.asyncio
async def test_backlight_noop_when_disconnected(fake: FakeAdb) -> None:
    m = make(fake)
    await m.set_backlight(False)
    await m.set_backlight(True)
    assert fake.calls == []


@pytest.mark.asyncio
async def test_run_loops_and_cancels(fake: FakeAdb) -> None:
    fake.add(SERIAL)
    m = make(fake)
    task = asyncio.create_task(m.run())
    for _ in range(100):
        await asyncio.sleep(0.01)
        if m.connected:
            break
    assert m.connected
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


@pytest.mark.asyncio
async def test_run_survives_runner_exceptions() -> None:
    n = 0

    async def boom(argv, timeout):
        nonlocal n
        n += 1
        raise OSError("boom")

    m = DeviceManager(PORT, runner=boom, poll_interval=0.001)
    task = asyncio.create_task(m.run())
    await asyncio.sleep(0.05)
    assert not task.done()
    assert n > 1
    task.cancel()


@pytest.mark.asyncio
async def test_default_runner_timeout_and_missing_binary() -> None:
    rc, out, err = await dev.default_runner(["sleep", "5"], 0.1)
    assert rc == 124
    rc, out, err = await dev.default_runner(["/nonexistent/adb-xyz"], 1)
    assert rc == 127
    rc, out, err = await dev.default_runner(["echo", "hi"], 5)
    assert (rc, out) == (0, "hi\n")


def _loader(tmp_path: Path) -> Path:
    d = tmp_path / "loader"
    (d / "img").mkdir(parents=True)
    (d / "index.html").write_text("<html></html>")
    (d / "img" / "a.png").write_bytes(b"x")
    return d


@pytest.mark.asyncio
async def test_install_loader_sequence(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add("PHONE", superbird=False)
    fake.add(SERIAL)
    src = _loader(tmp_path)
    await install_loader(PORT, "adb", runner=fake, loader_dir=src)

    seq = [c[3:] for c in fake.calls if c[1:3] == ["-s", SERIAL]]
    kinds = []
    for c in seq:
        if c[0] == "shell":
            kinds.append(c[1])
        else:
            kinds.append(" ".join(c))
    W = dev.WEBAPP_DIR
    assert kinds[0] == f"cat {dev.VERSION_FILE}"
    assert kinds[1] == "mount -o remount,rw /"
    assert kinds[2] == f"rm -rf {W} && mkdir -p {W}"
    assert not any(".orig" in k or k.startswith("mv ") for k in kinds)
    assert kinds[3] == f"mkdir -p {W}/img"
    assert sorted(kinds[4:6]) == sorted([
        f"push {src}/img/a.png {W}/img/a.png",
        f"push {src}/index.html {W}/index.html",
    ])
    assert kinds[6].startswith("push ") and kinds[6].endswith(f" {dev.SLEEPD_REMOTE}")
    assert kinds[7:] == [
        f"chmod 755 {dev.SLEEPD_REMOTE}",
        "mkdir -p /etc/supervisor.d",
        f"push {dev.SLEEPD_DIR}/tuxthing-sleepd.conf {dev.SLEEPD_CONF_REMOTE}",
        "rm -f /etc/ctp-sleepd.sh /etc/supervisor.d/ctp-sleepd.conf /var/log/ctp-sleepd.log /var/log/ctp-sleepd.log.1",
        dev.autostart_sed("superbird", False),
        dev.autostart_sed("swupdate", False),
        dev.autostart_sed("bluetoothd", False),
        "sync",
        "mount -o remount,ro /",
        f"reverse tcp:{PORT} tcp:{PORT}",
        "supervisorctl reread && supervisorctl update",
        "rm -f /tmp/ctp-sleepd.input /tmp/ctp-sleepd.dark",
        "supervisorctl restart tuxthing-sleepd",
        "supervisorctl stop superbird",
        "supervisorctl stop swupdate",
        "supervisorctl stop bluetoothd",
        "supervisorctl restart chromium",
    ]
    assert not fake.calls_matching("-s", "PHONE", "push")
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_install_sleepd_pushes_rendered_port(tmp_path: Path) -> None:
    pushed: dict[str, str] = {}
    inner = FakeAdb()
    inner.add(SERIAL, hint=True)

    async def runner(argv, timeout):
        if "push" in argv:
            pushed[argv[-1]] = Path(argv[-2]).read_text()
        return await inner(argv, timeout)

    await install_sleepd(9123, 600, 15, adb="adb", runner=runner)
    script = pushed[dev.SLEEPD_REMOTE]
    assert 'TUXTHING_PORT="${TUXTHING_PORT:-9123}"' in script
    assert 'SLEEP_AFTER="${SLEEP_AFTER:-600}"' in script
    assert 'WAKE_FOR="${WAKE_FOR:-15}"' in script
    assert ":-8780}" not in script and ":-1800}" not in script
    assert "[program:tuxthing-sleepd]" in pushed[dev.SLEEPD_CONF_REMOTE]
    shells = [c[-1] for c in inner.shell_calls()]
    assert shells == [
        "mount -o remount,rw /",
        f"chmod 755 {dev.SLEEPD_REMOTE}",
        "mkdir -p /etc/supervisor.d",
        "rm -f /etc/ctp-sleepd.sh /etc/supervisor.d/ctp-sleepd.conf /var/log/ctp-sleepd.log /var/log/ctp-sleepd.log.1",
        "sync",
        "mount -o remount,ro /",
        "supervisorctl reread && supervisorctl update",
        "rm -f /tmp/ctp-sleepd.input /tmp/ctp-sleepd.dark",
        "supervisorctl restart tuxthing-sleepd",
    ]
    assert not inner.calls_matching("push", f"{dev.WEBAPP_DIR}/index.html")


@pytest.mark.asyncio
async def test_install_supervisor_failures_are_best_effort(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add(SERIAL, hint=True)
    fake.fail.add("supervisorctl reread")
    fake.fail.add("restart tuxthing-sleepd")
    await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    assert fake.calls[-1][-1] == "supervisorctl restart chromium"


@pytest.mark.asyncio
async def test_install_loader_ro_remount_is_best_effort(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add(SERIAL, hint=True)
    fake.fail.add("remount,ro")
    await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    assert fake.calls[-1][-1] == "supervisorctl restart chromium"


@pytest.mark.asyncio
async def test_install_loader_rw_failure_aborts(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add(SERIAL, hint=True)
    fake.fail.add("remount,rw")
    with pytest.raises(RuntimeError, match="read-write"):
        await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    assert not fake.calls_matching("push")


@pytest.mark.asyncio
async def test_install_loader_no_device(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add("PHONE", superbird=False)
    with pytest.raises(RuntimeError, match="no Car Thing"):
        await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))


def test_real_loader_exists() -> None:
    assert (dev.LOADER_DIR / "index.html").is_file()
    assert (dev.SLEEPD_DIR / "tuxthing-sleepd.sh").is_file()
    assert (dev.SLEEPD_DIR / "tuxthing-sleepd.conf").is_file()
    dev.render_sleepd(8780)


# ---------------------------------------------------------------------------
# tuxthing-sleepd (device-side BusyBox sh script), run on the host with stubs.
# ---------------------------------------------------------------------------

import errno
import os
import shutil
import signal
import subprocess
import time

SLEEPD = dev.SLEEPD_DIR / "tuxthing-sleepd.sh"
HOST_SH = shutil.which("busybox") and [shutil.which("busybox"), "sh"] or (
    [shutil.which("dash")] if shutil.which("dash") else ["sh"])


class Sleepd:
    """Runs tuxthing-sleepd.sh with stub wget/supervisorctl and fifo input devices."""

    def __init__(self, tmp: Path, *, pc_up: bool = False, sleep_after: int = 2,
                 wake_for: int = 2, check_every: int = 1, bl_power: str = "0",
                 left_dark: bool = False) -> None:
        self.tmp = tmp
        self.bin = tmp / "bin"
        self.bin.mkdir()
        self.bl = tmp / "bl"
        self.bl.mkdir()
        (self.bl / "bl_power").write_text(bl_power + "\n")
        (self.bl / "brightness").write_text("100\n")
        if left_dark:
            (tmp / "tuxthing-sleepd.dark").write_text("")
        self.sv_log = tmp / "supervisorctl.log"
        self.sv_log.write_text("")
        self.pc_flag = tmp / "pc_up"
        self.set_pc(pc_up)
        self._stub("wget", f'echo "$*" >> {tmp}/wget.log; [ -e {self.pc_flag} ]')
        self._stub("supervisorctl", f'echo "$*" >> {self.sv_log}; exit 0')
        self.fifos = []
        for i in range(2):
            f = tmp / f"event{i}"
            os.mkfifo(f)
            self.fifos.append(f)
        env = dict(os.environ)
        env.update(
            PATH=f"{self.bin}:{env['PATH']}",
            SLEEP_AFTER=str(sleep_after), WAKE_FOR=str(wake_for),
            CHECK_EVERY=str(check_every), TICK="0.1",
            BACKLIGHT_DIR=str(self.bl), STATE_DIR=str(tmp),
            INPUT_GLOB=" ".join(str(f) for f in self.fifos) + f" {tmp}/missing-event9",
        )
        self.out = open(tmp / "sleepd.out", "w")
        self.proc = subprocess.Popen(HOST_SH + [str(SLEEPD)], env=env, stdout=self.out,
                                     stderr=subprocess.STDOUT, start_new_session=True)

    def _stub(self, name: str, body: str) -> None:
        p = self.bin / name
        p.write_text(f"#!/bin/sh\n{body}\n")
        p.chmod(0o755)

    def set_pc(self, up: bool) -> None:
        if up:
            self.pc_flag.write_text("")
        elif self.pc_flag.exists():
            self.pc_flag.unlink()

    def bl_power(self) -> str:
        return (self.bl / "bl_power").read_text().strip()

    def dark(self) -> bool:
        """Asleep = ALS stopped + brightness 0 (bl_power doesn't blank this panel)."""
        brightness = (self.bl / "brightness").read_text().strip()
        return (self.tmp / "tuxthing-sleepd.dark").exists() and brightness == "0"

    def sv(self) -> list[str]:
        return [l for l in self.sv_log.read_text().splitlines() if l]

    def wait_for(self, pred, timeout: float, what: str) -> float:
        t0 = time.monotonic()
        while time.monotonic() - t0 < timeout:
            if pred():
                return time.monotonic() - t0
            assert self.proc.poll() is None, f"sleepd exited:\n{self.log()}"
            time.sleep(0.05)
        raise AssertionError(f"timeout waiting for {what}\n{self.log()}")

    def stays(self, pred, duration: float, what: str) -> None:
        t0 = time.monotonic()
        while time.monotonic() - t0 < duration:
            assert pred(), f"{what} violated after {time.monotonic() - t0:.1f}s\n{self.log()}"
            time.sleep(0.05)

    def input(self, i: int = 0) -> None:
        """Write one 24-byte input_event to a fifo (reader must be waiting)."""
        t0 = time.monotonic()
        while True:
            try:
                fd = os.open(self.fifos[i], os.O_WRONLY | os.O_NONBLOCK)
                break
            except OSError as e:
                if e.errno != errno.ENXIO or time.monotonic() - t0 > 3:
                    raise
                time.sleep(0.02)
        os.write(fd, b"\0" * 24)
        os.close(fd)

    def log(self) -> str:
        self.out.flush()
        return (self.tmp / "sleepd.out").read_text() + "\nsupervisorctl: " + repr(self.sv())

    def stop(self) -> int:
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
        try:
            return self.proc.wait(5)
        finally:
            try:
                os.killpg(self.proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.out.close()


@pytest.fixture
def sleepd_factory(tmp_path: Path):
    started: list[Sleepd] = []
    n = [0]

    def make_sleepd(**kw) -> Sleepd:
        n[0] += 1
        d = tmp_path / f"s{n[0]}"
        d.mkdir()
        s = Sleepd(d, **kw)
        started.append(s)
        return s

    yield make_sleepd
    for s in started:
        s.stop()


def test_sleepd_syntax() -> None:
    subprocess.run(HOST_SH + ["-n", str(SLEEPD)], check=True)
    text = SLEEPD.read_text()
    for bashism in ("[[", "local ", "function ", "$'", "<<<", "${!", "pipefail", "source "):
        assert bashism not in text, bashism


def test_sleepd_sleeps_after_pc_unreachable(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=2)
    s.stays(lambda: not s.dark(), 1.0, "awake before SLEEP_AFTER")
    s.wait_for(lambda: s.dark(), 4, "sleep")
    assert s.sv() == ["stop backlight"]


def test_sleepd_input_wakes_temporarily_then_resleeps(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=1, wake_for=2)
    s.wait_for(lambda: s.dark(), 4, "sleep")
    s.input(0)
    s.wait_for(lambda: not s.dark() and s.sv()[-1:] == ["start backlight"], 1.5,
               "temporary wake")
    # another input (other device) extends the wake
    time.sleep(1.2)
    s.input(1)
    s.stays(lambda: not s.dark(), 1.4, "wake extended by input")
    s.wait_for(lambda: s.dark(), 3, "re-sleep after WAKE_FOR")
    time.sleep(0.2)
    assert s.sv() == ["stop backlight", "start backlight", "stop backlight"]


def test_sleepd_pc_return_fully_wakes(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=1, wake_for=1)
    s.wait_for(lambda: s.dark(), 4, "sleep")
    s.set_pc(True)
    s.wait_for(lambda: not s.dark() and s.sv()[-1:] == ["start backlight"], 3, "full wake")
    n = len(s.sv())
    # PC reachable: sleepd must not touch the backlight any more, input or not
    s.input(0)
    s.stays(lambda: not s.dark() and len(s.sv()) == n, 3, "no backlight changes while PC up")


def test_sleepd_pc_return_during_temp_wake(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=1, wake_for=2)
    s.wait_for(lambda: s.dark(), 4, "sleep")
    s.input(0)
    s.wait_for(lambda: not s.dark(), 1.5, "temporary wake")
    s.set_pc(True)
    s.stays(lambda: not s.dark(), 4, "stays awake after PC returns")


def test_sleepd_pc_up_never_touches_backlight(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=True, sleep_after=1)
    s.input(0)
    s.stays(lambda: not s.dark() and s.sv() == [], 3, "hands off while PC reachable")
    assert (s.tmp / "wget.log").read_text().count("/health") >= 2


def test_sleepd_exit_restores_backlight_and_kills_readers(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=1)
    s.wait_for(lambda: s.dark(), 4, "sleep")
    s.stop()
    assert not s.dark()
    assert s.sv()[-1] == "start backlight"
    assert "exit: backlight restored" in (s.tmp / "sleepd.out").read_text()
    # no reader left holding the input fifos open
    time.sleep(0.2)
    for f in s.fifos:
        with pytest.raises(OSError) as ei:
            os.open(f, os.O_WRONLY | os.O_NONBLOCK)
        assert ei.value.errno == errno.ENXIO


def test_sleepd_turns_backlight_on_if_left_off(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=True, bl_power="4")
    s.wait_for(lambda: not s.dark() and s.sv() == ["start backlight"], 2,
               "backlight on at start")


def test_sleepd_never_uses_bl_power_to_sleep(sleepd_factory) -> None:
    # bl_power=4 does not blank the Car Thing panel; sleep must use brightness 0.
    s = sleepd_factory(pc_up=False)
    s.wait_for(lambda: s.dark(), 4, "sleep")
    assert s.bl_power() == "0"


def test_sleepd_restores_if_left_dark_by_previous_instance(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=True, left_dark=True)
    s.wait_for(lambda: not s.dark() and s.sv() == ["start backlight"], 2, "backlight on at start")


# ---------------------------------------------------------------------------
# Stock daemons (superbird / swupdate / bluetoothd)
# ---------------------------------------------------------------------------

from tuxthing.device import disable_stock_daemons, restore_stock_daemons

SUPERVISORD_SAMPLE = """\
; supervisord config (layout as on the device)
[unix_http_server]
file=/var/run/supervisor.sock

[supervisord]
logfile=/var/log/supervisord.log
nodaemon=false

[rpcinterface:supervisor]
supervisor.rpcinterface_factory = supervisor.rpcinterface:make_main_rpcinterface
[program:backlight]
command=sp-als-backlight
priority=10
autostart=true
autorestart=true
stdout_logfile=/var/log/backlight.log

[supervisorctl]
serverurl=unix:///var/run/supervisor.sock

[program:superbird]
command=/usr/bin/qt-superbird-app
priority=20
user=root
autostart=true
autorestart=true

[program:chromium]
command=/usr/bin/chromium-launcher
autostart=true
autorestart=true

[program:bluetoothd]
command=/usr/libexec/bluetooth/bluetoothd -n
priority=5
autostart=true
autorestart=true

[program:swupdate]
command=/usr/bin/swupdate -v
autostart=true
autorestart=unexpected

[program:earlyoom]
command=/usr/bin/earlyoom
autostart=true

[include]
files = /etc/supervisor.d/*.conf
"""


def _sections(text: str) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    cur = None
    for line in text.splitlines():
        if line.startswith("["):
            cur = line.strip("[]")
            out[cur] = []
        elif cur:
            out[cur].append(line)
    return out


def _stock_fake(tmp_path: Path) -> FakeAdb:
    fake = FakeAdb()
    fake.add(SERIAL, hint=True)
    fake.conf_path = tmp_path / "supervisord.conf"
    fake.conf_path.write_text(SUPERVISORD_SAMPLE)
    return fake


def _shells(fake: FakeAdb) -> list[str]:
    return [c[-1] for c in fake.shell_calls()]


def test_autostart_sed_is_range_limited_and_refuses_protected() -> None:
    cmd = dev.autostart_sed("superbird", False)
    assert cmd == ("sed -i '/^\\[program:superbird\\]/,/^\\[/ "
                   "s/^autostart[[:space:]]*=[[:space:]]*true[[:space:]]*$/autostart=false/' "
                   "/etc/supervisord.conf")
    assert "true/autostart=false" not in dev.autostart_sed("superbird", True)
    for prog in ("backlight", "chromium", "earlyoom", "ctp-sleepd", "tuxthing-sleepd", "a]b", "x'y"):
        with pytest.raises(ValueError):
            dev.autostart_sed(prog, False)
    assert set(dev.STOCK_DAEMONS) == {"superbird", "swupdate", "bluetoothd"}
    assert not set(dev.STOCK_DAEMONS) & set(dev.PROTECTED_PROGRAMS)


@pytest.mark.asyncio
async def test_disable_stock_sequence(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    await disable_stock_daemons("adb", runner=fake)
    assert _shells(fake) == [
        "mount -o remount,rw /",
        dev.autostart_sed("superbird", False),
        dev.autostart_sed("swupdate", False),
        dev.autostart_sed("bluetoothd", False),
        "sync",
        "mount -o remount,ro /",
        "supervisorctl stop superbird",
        "supervisorctl stop swupdate",
        "supervisorctl stop bluetoothd",
    ]
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_disable_stock_edits_only_target_sections_and_is_idempotent(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    await disable_stock_daemons("adb", runner=fake)
    after = fake.conf_path.read_text()
    sec = _sections(after)
    for prog in dev.STOCK_DAEMONS:
        assert "autostart=false" in sec[f"program:{prog}"]
        assert "autostart=true" not in sec[f"program:{prog}"]
    for prog in ("backlight", "chromium", "earlyoom"):
        assert "autostart=true" in sec[f"program:{prog}"]
    # only the 3 autostart lines changed
    diff = [(a, b) for a, b in zip(SUPERVISORD_SAMPLE.splitlines(), after.splitlines()) if a != b]
    assert diff == [("autostart=true", "autostart=false")] * 3
    assert len(after.splitlines()) == len(SUPERVISORD_SAMPLE.splitlines())
    # second run: no change
    await disable_stock_daemons("adb", runner=fake)
    assert fake.conf_path.read_text() == after


@pytest.mark.asyncio
async def test_restore_stock_is_inverse(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    await disable_stock_daemons("adb", runner=fake)
    fake.calls.clear()
    await restore_stock_daemons("adb", runner=fake)
    assert fake.conf_path.read_text() == SUPERVISORD_SAMPLE
    assert _shells(fake) == [
        "mount -o remount,rw /",
        dev.autostart_sed("superbird", True),
        dev.autostart_sed("swupdate", True),
        dev.autostart_sed("bluetoothd", True),
        "sync",
        "mount -o remount,ro /",
        "supervisorctl start superbird",
        "supervisorctl start swupdate",
        "supervisorctl start bluetoothd",
    ]
    await restore_stock_daemons("adb", runner=fake)       # idempotent
    assert fake.conf_path.read_text() == SUPERVISORD_SAMPLE


@pytest.mark.asyncio
async def test_stock_never_touches_protected_programs(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    await disable_stock_daemons("adb", runner=fake)
    await restore_stock_daemons("adb", runner=fake)
    await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    for cmd in _shells(fake):
        for prog in dev.PROTECTED_PROGRAMS:
            assert f"program:{prog}" not in cmd
            if prog not in ("chromium", dev.SLEEPD_PROGRAM, dev.LEGACY_SLEEPD_PROGRAM):
                assert prog not in cmd.replace(dev.BL_POWER_PATH, ""), cmd
            assert f"supervisorctl stop {prog}" not in cmd
            assert f"supervisorctl start {prog}" not in cmd
    assert "autostart=true" in _sections(fake.conf_path.read_text())["program:chromium"]


@pytest.mark.asyncio
async def test_stock_stop_failure_is_best_effort_but_rw_failure_aborts(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    fake.fail.add("supervisorctl stop")
    await disable_stock_daemons("adb", runner=fake)
    assert _shells(fake)[-1] == "supervisorctl stop bluetoothd"
    (tmp_path / "second").mkdir()
    fake2 = _stock_fake(tmp_path / "second")
    fake2.fail.add("remount,rw")
    with pytest.raises(RuntimeError):
        await disable_stock_daemons("adb", runner=fake2)
    assert not any("sed" in c for c in _shells(fake2))


@pytest.mark.asyncio
async def test_stock_no_device(tmp_path: Path) -> None:
    fake = FakeAdb()
    with pytest.raises(RuntimeError, match="no Car Thing"):
        await disable_stock_daemons("adb", runner=fake)


def test_cli_has_stock_commands(capsys) -> None:
    with pytest.raises(SystemExit):
        dev._main(["--help"])
    out = capsys.readouterr().out
    for c in ("install-loader", "install-sleepd", "disable-stock", "restore-stock"):
        assert c in out


# ---------------------------------------------------------------------------
# adb track-devices
# ---------------------------------------------------------------------------

from tuxthing.device import parse_track_frames


def test_parse_track_frames() -> None:
    line = b"SB0000000001           device usb:1-6.4.2.3 product:spotify-car-thing model:Car_Thing device:evt transport_id:1\n"
    f1 = b"%04x" % len(line) + line
    assert f1[:4] == b"0070"
    assert parse_track_frames(f1) == ([line.decode()], b"")
    # empty list
    assert parse_track_frames(b"0000") == ([""], b"")
    # multiple frames in one read + a partial one
    frames, rest = parse_track_frames(f1 + b"0000" + f1[:10])
    assert frames == [line.decode(), ""] and rest == f1[:10]
    # split header / split body
    frames, rest = parse_track_frames(b"00")
    assert (frames, rest) == ([], b"00")
    frames, rest = parse_track_frames(rest + f1[2:50])
    assert frames == [] and rest == f1[:50]
    frames, rest = parse_track_frames(rest + f1[50:])
    assert frames == [line.decode()] and rest == b""
    with pytest.raises(ValueError):
        parse_track_frames(b"zz12abc")


def tmake(fake: FakeAdb, **kw) -> DeviceManager:
    return DeviceManager(PORT, "adb", runner=fake, spawner=fake.spawn, **kw)


async def until(pred, timeout: float = 2.0) -> None:
    loop = asyncio.get_running_loop()
    end = loop.time() + timeout
    while not pred():
        if loop.time() > end:
            raise AssertionError("condition not reached")
        await asyncio.sleep(0.005)


@pytest.fixture
def fast_backoff(monkeypatch):
    monkeypatch.setattr(dev, "TRACK_BACKOFF_MIN", 0.01)
    monkeypatch.setattr(dev, "TRACK_BACKOFF_MAX", 0.04)
    monkeypatch.setattr(dev, "NOPERM_RECHECK", 0.02)


async def _stop(task: asyncio.Task) -> None:
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


def _devices_polls(fake: FakeAdb) -> int:
    return len([c for c in fake.calls if c == ["adb", "devices", "-l"]])


@pytest.mark.asyncio
async def test_tracker_first_frame_applies_reverse_no_polling(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    assert fake.reverse_applies() == 1
    await asyncio.sleep(0.1)
    fake.emit()                       # unrelated change event, same transport
    await asyncio.sleep(0.05)
    assert fake.reverse_applies() == 1
    assert _devices_polls(fake) == 0  # event-driven: no `adb devices -l`
    assert fake.shell_calls() == []
    assert len(fake.trackers) == 1
    await _stop(task)
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_tracker_new_transport_and_unplug_frames(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    saved = fake.unplug(SERIAL)
    fake.emit()                                   # "0000"-style empty frame
    await until(lambda: not m.connected)
    fake.replug(SERIAL, saved)
    fake.emit()
    await until(lambda: fake.reverse_applies() == 2 and m.connected)
    fake.replug(SERIAL, fake.unplug(SERIAL))      # re-enumerated between events
    fake.emit()
    await until(lambda: fake.reverse_applies() == 3)
    assert fake.devices[SERIAL]["reverses"] == {f"tcp:{PORT} tcp:{PORT}"}
    assert _devices_polls(fake) == 0
    await _stop(task)
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_tracker_exit_restarts_with_fallback_poll(fake: FakeAdb, fast_backoff) -> None:
    fake.add(SERIAL, hint=True)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    fake.restart_server()            # adb server restarted: tracker EOF, ids restart at 1
    await until(lambda: len(fake.trackers) == 2 and fake.trackers[1].returncode is None)
    assert _devices_polls(fake) == 1                 # one fallback poll
    assert fake.reverse_applies() == 2               # rule re-applied despite same tid
    assert m.connected
    assert fake.trackers[0].returncode is not None
    await _stop(task)
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_tracker_backoff_grows_and_polls_each_step(fake: FakeAdb, fast_backoff) -> None:
    fake.add(SERIAL, hint=True)
    fake.spawn_fail = True           # adb missing / tracker can't start
    m = tmake(fake)
    sleeps: list[float] = []
    real_sleep = asyncio.sleep

    async def rec_sleep(d):
        sleeps.append(d)
        await real_sleep(0)

    m._sleep = rec_sleep
    task = asyncio.create_task(m.run())
    await until(lambda: len(sleeps) >= 6)
    await _stop(task)
    assert sleeps[:6] == [0.01, 0.02, 0.04, 0.04, 0.04, 0.04]
    assert _devices_polls(fake) >= 6                 # a fallback poll per step
    assert m.connected                               # polling kept the device usable


@pytest.mark.asyncio
async def test_tracker_backoff_resets_after_success(fake: FakeAdb, fast_backoff) -> None:
    fake.add(SERIAL, hint=True)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    for i in range(3):
        await until(lambda: len(fake.live_trackers()) == 1)
        fake.end_trackers()
        await until(lambda: len(fake.trackers) == i + 2)
    await _stop(task)
    assert len(fake.trackers) == 4


@pytest.mark.asyncio
async def test_tracker_no_permissions_recovery(fake: FakeAdb, fast_backoff) -> None:
    fake.add(SERIAL, hint=True, state=dev.NOPERM_STATE)
    t = [1000.0]
    m = tmake(fake, clock=lambda: t[0])
    task = asyncio.create_task(m.run())
    # only one frame arrives; the re-check timer counts as the 2nd observation
    await until(lambda: fake.kills == 1)
    await until(lambda: m.connected)                 # server restarted, ACL ok now
    assert fake.reverse_applies() == 1
    assert fake.kills == 1
    await _stop(task)
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_tracker_no_permissions_kill_rate_limited(fake: FakeAdb, fast_backoff) -> None:
    fake.acl_ok = False
    fake.add(SERIAL, hint=True, state=dev.NOPERM_STATE)
    t = [1000.0]
    m = tmake(fake, clock=lambda: t[0])
    task = asyncio.create_task(m.run())
    await until(lambda: fake.kills == 1)
    await asyncio.sleep(0.3)
    assert fake.kills == 1                           # clock frozen: < 30 s
    t[0] += 31
    await until(lambda: fake.kills == 2)
    await _stop(task)


@pytest.mark.asyncio
async def test_shutdown_kills_tracker_promptly(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    loop = asyncio.get_running_loop()
    t0 = loop.time()
    await _stop(task)
    assert loop.time() - t0 < 0.1
    assert fake.trackers[0].killed


@pytest.mark.asyncio
async def test_shutdown_kills_real_tracker_subprocess(tmp_path: Path) -> None:
    """Real subprocess via default_spawner: a fake `adb` that streams one frame."""
    adb = tmp_path / "adb"
    line = "SB0000000001\tdevice product:spotify-car-thing transport_id:1\n"
    adb.write_text("#!/bin/sh\n"
                   f"[ \"$1\" = track-devices ] || exit 0\n"
                   f"printf '%04x%s' {len(line)} '{line.replace(chr(9), ' ')}'\n"
                   "exec sleep 100\n")
    adb.chmod(0o755)
    procs = []

    async def spawner(argv):
        p = await dev.default_spawner(argv)
        procs.append(p)
        return p

    async def runner(argv, timeout):          # reverse etc. succeed, nothing real
        return 0, "", ""

    m = DeviceManager(PORT, str(adb), runner=runner, spawner=spawner)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected, 5)
    loop = asyncio.get_running_loop()
    t0 = loop.time()
    await _stop(task)
    assert loop.time() - t0 < 0.5
    assert procs[0].returncode is not None


@pytest.mark.asyncio
async def test_runner_without_spawner_polls_never_spawns(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    m = DeviceManager(PORT, runner=fake, poll_interval=0.01)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    await _stop(task)
    assert fake.trackers == []


@pytest.mark.asyncio
async def test_never_lists_reverse_tracker_and_stock_scenario(fake: FakeAdb, tmp_path: Path,
                                                             fast_backoff) -> None:
    """Regression (tracker mode + stock daemons): never `reverse --list/--remove*`."""
    fake.add(SERIAL)
    fake.add("PHONE", superbird=False)
    fake.conf_path = tmp_path / "supervisord.conf"
    fake.conf_path.write_text(SUPERVISORD_SAMPLE)
    m = tmake(fake)
    task = asyncio.create_task(m.run())
    await until(lambda: m.connected)
    fake.replug(SERIAL, fake.unplug(SERIAL)); fake.emit()
    await until(lambda: fake.reverse_applies() == 2)
    fake.restart_server()
    await until(lambda: len(fake.live_trackers()) == 1 and len(fake.trackers) == 2)
    await m.set_backlight(False)
    await m.set_backlight(True)
    await install_loader(PORT, "adb", runner=fake, loader_dir=_loader(tmp_path))
    await disable_stock_daemons("adb", runner=fake)
    await restore_stock_daemons("adb", runner=fake)
    await disable_stock_daemons("adb", runner=fake)
    fake.devices[SERIAL]["state"] = dev.NOPERM_STATE; fake.emit()
    await until(lambda: fake.kills == 1)
    await until(lambda: m.connected)
    await _stop(task)
    assert SERIAL in fake.devices
    assert_no_list(fake)
    assert not any(a.startswith("--remove") for c in fake.calls for a in c)


# ---------------------------------------------------------------------------
# v6: screenshot (CDP), reboot, uninstall, sleepd timings, legacy cleanup
# ---------------------------------------------------------------------------

import base64 as _b64
import socket

from aiohttp import web as _web

from tuxthing.device import reboot, screenshot, uninstall_device

PNG = b"\x89PNG\r\n\x1a\n" + b"fake-png-bytes" * 10


def _free_port() -> int:
    with socket.socket() as so:
        so.bind(("127.0.0.1", 0))
        return so.getsockname()[1]


class FakeCdp:
    """Minimal Chromium DevTools endpoint: /json/list + page websocket."""

    def __init__(self, *, error: bool = False, hang: bool = False, events: bool = True) -> None:
        self.error, self.hang, self.events = error, hang, events
        self.requests: list[str] = []
        self.runner: _web.AppRunner | None = None
        self.port = 0

    async def start(self, port: int = 0) -> int:
        app = _web.Application()
        app.router.add_get("/json/list", self.targets)
        app.router.add_get("/devtools/page/{id}", self.ws)
        self.runner = _web.AppRunner(app)
        await self.runner.setup()
        self.port = port or _free_port()
        await _web.TCPSite(self.runner, "127.0.0.1", self.port).start()
        return self.port

    async def stop(self) -> None:
        if self.runner:
            await self.runner.cleanup()

    async def targets(self, request):
        self.requests.append("list")
        # Chromium reports its own host:port; the client must rewrite it.
        return _web.json_response([
            {"type": "service_worker", "url": "x", "webSocketDebuggerUrl": "ws://localhost:2222/devtools/page/SW"},
            {"type": "page", "url": "file:///usr/share/qt-superbird-app/webapp/index.html",
             "webSocketDebuggerUrl": "ws://localhost:2222/devtools/page/LOADER"},
            {"type": "page", "url": "http://127.0.0.1:8780/?device=1",
             "webSocketDebuggerUrl": "ws://localhost:2222/devtools/page/APP"},
        ])

    async def ws(self, request):
        self.requests.append("ws:" + request.match_info["id"])
        ws = _web.WebSocketResponse()
        await ws.prepare(request)
        async for msg in ws:
            req = json.loads(msg.data)
            assert req["method"] == "Page.captureScreenshot"
            if self.hang:
                await asyncio.sleep(1.5)
            if self.events:
                await ws.send_str(json.dumps({"method": "Page.frameNavigated", "params": {}}))
            if self.error:
                await ws.send_str(json.dumps({"id": req["id"], "error": {"message": "nope"}}))
            else:
                await ws.send_str(json.dumps({"id": req["id"],
                                              "result": {"data": _b64.b64encode(PNG).decode()}}))
        return ws


import json  # noqa: E402  (used by FakeCdp)


@pytest.fixture(autouse=True)
def _clear_forwards():
    dev._forwards.clear()
    yield
    dev._forwards.clear()


@pytest.mark.asyncio
async def test_screencast_ack_and_stop(fake: FakeAdb) -> None:
    stopped = asyncio.Event()
    jpeg = b"\xff\xd8frame\xff\xd9"

    class Cast(FakeCdp):
        async def ws(self, request):
            ws = _web.WebSocketResponse()
            await ws.prepare(request)
            start = await ws.receive_json()
            assert start["method"] == "Page.startScreencast"
            assert start["params"]["format"] == "jpeg"
            await ws.send_json({"id": start["id"], "result": {}})
            for sid in (7, 8):
                await ws.send_json({"method": "Page.screencastFrame", "params": {
                    "sessionId": sid, "data": _b64.b64encode(jpeg).decode()}})
                ack = await ws.receive_json()
                assert ack["method"] == "Page.screencastFrameAck"
                assert ack["params"]["sessionId"] == sid
            assert (await ws.receive_json())["method"] == "Page.stopScreencast"
            stopped.set()
            return ws

    cdp = Cast()
    fake.cdp_port = await cdp.start()
    fake.add(SERIAL, hint=True)
    frames = asyncio.Queue()
    task = asyncio.create_task(dev.screencast(frames.put_nowait, runner=fake))
    try:
        for _ in range(2):
            assert await asyncio.wait_for(frames.get(), 2) == jpeg
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await cdp.stop()
    assert stopped.is_set()


@pytest.mark.asyncio
async def test_screenshot_via_cdp_reuses_forward(fake: FakeAdb) -> None:
    cdp = FakeCdp()
    fake.cdp_port = await cdp.start()
    fake.add("PHONE", superbird=False)
    fake.add(SERIAL, hint=True)
    try:
        png = await screenshot(runner=fake)
        assert png == PNG
        assert cdp.requests == ["list", "ws:APP"]           # picked the ?device=1 page
        png2 = await screenshot(SERIAL, runner=fake)
        assert png2 == PNG
        fwd = fake.calls_matching("forward")
        assert fwd == [["adb", "-s", SERIAL, "forward", "tcp:0", "tcp:2222"]]   # reused
        assert dev._forwards == {SERIAL: fake.cdp_port}
    finally:
        await cdp.stop()
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_screenshot_rebinds_stale_forward(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    fake.cdp_port = _free_port()
    dev._forwards[SERIAL] = fake.cdp_port                # stale: nothing listening
    assert await screenshot(SERIAL, runner=fake, timeout=2) is None
    # tried once, then re-forwarded the SAME local port (no leaked forwards)
    assert fake.calls_matching("forward") == [
        ["adb", "-s", SERIAL, "forward", f"tcp:{fake.cdp_port}", "tcp:2222"]]
    cdp = FakeCdp()
    await cdp.start(fake.cdp_port)
    try:
        assert await screenshot(SERIAL, runner=fake) == PNG
    finally:
        await cdp.stop()


@pytest.mark.asyncio
async def test_screenshot_none_cases(fake: FakeAdb) -> None:
    assert await screenshot(runner=fake) is None             # no device
    fake.add(SERIAL, hint=True)
    fake.forward_fail = True
    assert await screenshot(runner=fake) is None             # adb forward failed
    fake.forward_fail = False
    cdp = FakeCdp(error=True)
    fake.cdp_port = await cdp.start()
    try:
        assert await screenshot(runner=fake) is None         # CDP error reply
    finally:
        await cdp.stop()


@pytest.mark.asyncio
async def test_screenshot_is_time_boxed(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    cdp = FakeCdp(hang=True)
    fake.cdp_port = await cdp.start()
    loop = asyncio.get_running_loop()
    t0 = loop.time()
    try:
        assert await screenshot(runner=fake, timeout=0.3) is None
        assert loop.time() - t0 < 1.0
    finally:
        await cdp.stop()


@pytest.mark.asyncio
async def test_reboot(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    await reboot(runner=fake)
    assert _shells(fake) == ["sync; reboot"]
    fake.fail.add("reboot")                                  # link drop → non-zero: fine
    await reboot(SERIAL, runner=fake)
    with pytest.raises(RuntimeError, match="no Car Thing"):
        await reboot(runner=FakeAdb())


def test_render_sleepd_timings() -> None:
    t = dev.render_sleepd(8790, 0, 0)
    assert 'TUXTHING_PORT="${TUXTHING_PORT:-8790}"' in t
    assert 'SLEEP_AFTER="${SLEEP_AFTER:-0}"' in t            # 0 = never
    assert 'WAKE_FOR="${WAKE_FOR:-1}"' in t                  # clamped
    d = dev.render_sleepd(8780)
    assert d == dev.SLEEPD_DIR.joinpath("tuxthing-sleepd.sh").read_text()


@pytest.mark.asyncio
async def test_install_loader_passes_timings(tmp_path: Path) -> None:
    pushed: dict[str, str] = {}
    inner = FakeAdb()
    inner.add(SERIAL, hint=True)

    async def runner(argv, timeout):
        if "push" in argv:
            pushed[argv[-1]] = Path(argv[-2]).read_text()
        return await inner(argv, timeout)

    await install_loader(PORT, runner=runner, loader_dir=_loader(tmp_path),
                         sleep_after_s=300, wake_for_s=45)
    assert 'SLEEP_AFTER="${SLEEP_AFTER:-300}"' in pushed[dev.SLEEPD_REMOTE]
    assert 'WAKE_FOR="${WAKE_FOR:-45}"' in pushed[dev.SLEEPD_REMOTE]


@pytest.mark.asyncio
async def test_legacy_cleanup_happens_in_rw_window_and_update_drops_program(fake: FakeAdb) -> None:
    fake.add(SERIAL, hint=True)
    await install_sleepd(PORT, adb="adb", runner=fake)
    sh = _shells(fake)
    rw, ro = sh.index("mount -o remount,rw /"), sh.index("mount -o remount,ro /")
    legacy = [i for i, c in enumerate(sh) if "/etc/ctp-sleepd.sh" in c]
    assert len(legacy) == 1 and rw < legacy[0] < ro
    assert "/etc/supervisor.d/ctp-sleepd.conf" in sh[legacy[0]]
    upd = sh.index("supervisorctl reread && supervisorctl update")
    assert upd > ro
    assert sh.index("rm -f /tmp/ctp-sleepd.input /tmp/ctp-sleepd.dark") > upd
    # never stop/start the legacy program by name (update removes it)
    assert not any("supervisorctl" in c and "ctp-sleepd" in c for c in sh)


@pytest.mark.asyncio
async def test_uninstall_device_sequence(tmp_path: Path) -> None:
    fake = _stock_fake(tmp_path)
    await disable_stock_daemons("adb", runner=fake)
    fake.calls.clear()
    await uninstall_device(runner=fake)
    assert fake.conf_path.read_text() == SUPERVISORD_SAMPLE   # stock autostart restored
    sh = _shells(fake)
    assert sh == [
        "mount -o remount,rw /",
        dev.autostart_sed("superbird", True),
        dev.autostart_sed("swupdate", True),
        dev.autostart_sed("bluetoothd", True),
        "rm -f /etc/tuxthing-sleepd.sh /etc/supervisor.d/tuxthing-sleepd.conf "
        "/var/log/tuxthing-sleepd.log /var/log/tuxthing-sleepd.log.1 "
        "/etc/ctp-sleepd.sh /etc/supervisor.d/ctp-sleepd.conf /var/log/ctp-sleepd.log "
        "/var/log/ctp-sleepd.log.1",
        "sync",
        "mount -o remount,ro /",
        "supervisorctl reread && supervisorctl update",
        "rm -f /tmp/ctp-sleepd.input /tmp/ctp-sleepd.dark /tmp/tuxthing-sleepd.input "
        "/tmp/tuxthing-sleepd.dark",
        dev.ON_CMD,
        "supervisorctl start superbird",
        "supervisorctl start swupdate",
        "supervisorctl start bluetoothd",
    ]
    # loader left in place
    assert not any(dev.WEBAPP_DIR in c for c in sh)
    assert_no_list(fake)


@pytest.mark.asyncio
async def test_never_lists_reverse_v6_functions(fake: FakeAdb, tmp_path: Path) -> None:
    fake.add(SERIAL, hint=True)
    cdp = FakeCdp()
    fake.cdp_port = await cdp.start()
    try:
        await screenshot(runner=fake)
        await install_loader(PORT, runner=fake, loader_dir=_loader(tmp_path))
        await install_sleepd(PORT, 60, 10, runner=fake)
        await uninstall_device(runner=fake)
        await reboot(runner=fake)
    finally:
        await cdp.stop()
    assert SERIAL in fake.devices
    assert_no_list(fake)
    assert not any(a.startswith("--remove") or a == "--list" for c in fake.calls for a in c)


def test_sleepd_sleep_after_zero_never_sleeps(sleepd_factory) -> None:
    s = sleepd_factory(pc_up=False, sleep_after=0)
    s.stays(lambda: not s.dark() and s.sv() == [], 2.5, "never sleeps with SLEEP_AFTER=0")


def test_device_data_dir(monkeypatch, tmp_path: Path) -> None:
    monkeypatch.setenv("TUXTHING_DATA_DIR", str(tmp_path))
    assert dev.device_data_dir() == tmp_path / "device"
    monkeypatch.delenv("TUXTHING_DATA_DIR")
    assert dev.device_data_dir() == Path(dev.__file__).resolve().parent.parent / "device"


@pytest.mark.asyncio
async def test_device_manager_status(fake: FakeAdb) -> None:
    m = make(fake)
    assert m.status() == {"connected": False, "serial": None, "transport": None}
    fake.add(SERIAL, hint=True)
    await m.poll_once()
    assert m.status() == {"connected": True, "serial": SERIAL,
                          "transport": str(fake.devices[SERIAL]["tid"])}
    fake.unplug(SERIAL)
    await m.poll_once()
    assert m.status()["connected"] is False


def test_device_data_dir_follows_config(monkeypatch, tmp_path: Path) -> None:
    from tuxthing import config

    monkeypatch.setattr(config, "device_dir", lambda: tmp_path / "dd")
    assert dev.device_data_dir() == tmp_path / "dd"
    assert dev.default_loader_dir() == tmp_path / "dd" / "loader"
    assert dev.default_sleepd_dir() == tmp_path / "dd" / "sleepd"
