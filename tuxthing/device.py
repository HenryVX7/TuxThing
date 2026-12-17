"""Car Thing (superbird) device management over adb.

* ``DeviceManager.run()`` follows ``adb track-devices -l`` (event-driven; falls
  back to ``adb devices -l`` polls with backoff while the tracker is down),
  identifies Car Things, keeps ``adb reverse tcp:PORT tcp:PORT`` in place (re-applying it after a
  reconnect or an adb-server restart) and recovers a server stuck on
  ``no permissions`` (device enumerated before the uaccess ACL applied).
* ``DeviceManager.set_backlight()`` dims / restores the screen. The device runs
  an ambient-light daemon (supervisord program ``backlight``) that keeps
  rewriting the brightness, so dimming stops it first; "on" restarts it.
* ``install_loader()`` replaces the stock webapp on the device with
  ``device/loader/`` so Chromium boots into our loader page, and installs
  ``tuxthing-sleepd`` (``device/sleepd/``), which turns the backlight off when the
  PC has been unreachable for a while. It also disables unused stock daemons
  (``disable_stock_daemons`` / ``restore_stock_daemons``) and removes the legacy
  ``ctp-sleepd`` program from older installs.
* Set-up record (v8): ``remember_device`` / ``is_known_device`` keep the serials
  TuxThing was installed on in ``$XDG_STATE_HOME/tuxthing/devices.json``.
  ``DeviceManager.on_attach`` + ``probe_install`` let the service notice a
  device that is back on stock firmware (e.g. after a system slot switch).
* ``screenshot()`` (Chromium DevTools over ``adb forward``), ``reboot()``,
  ``uninstall_device()`` are used by the settings API / CLI.

NEVER run ``adb reverse --list`` / ``--remove`` / ``--remove-all``: on this
firmware they crash adbd and the device drops off USB until replugged.

All adb calls go through an injectable async *runner* so tests never touch a
real device. A runner is ``async (argv: list[str], timeout: float) ->
(returncode, stdout, stderr)``; it must not raise.
"""

from __future__ import annotations

import asyncio
import base64
import json
import logging
import os
import re
import shlex
import sys
import tempfile
import time
from contextlib import asynccontextmanager, suppress
from pathlib import Path
from typing import Any, Awaitable, Callable

log = logging.getLogger(__name__)

Runner = Callable[[list[str], float], Awaitable[tuple[int, str, str]]]
# Spawns a long-lived process: returns an object with ``stdout.read(n)``,
# ``kill()``, ``async wait()`` and ``returncode`` (asyncio.subprocess.Process).
Spawner = Callable[[list[str]], Awaitable[Any]]

POLL_INTERVAL = 2.0
CMD_TIMEOUT = 10.0
PUSH_TIMEOUT = 60.0

BACKLIGHT_DIR = "/sys/class/backlight/aml-bl"
BACKLIGHT_PATH = f"{BACKLIGHT_DIR}/brightness"
BL_POWER_PATH = f"{BACKLIGHT_DIR}/bl_power"
BACKLIGHT_DIM = 12
BACKLIGHT_PROGRAM = "backlight"   # supervisord program running sp-als-backlight
# One `adb shell` call each. `supervisorctl start` of a running program exits
# non-zero ("already started"), so the exit status comes from the sysfs write.
DIM_CMD = (f"supervisorctl stop {BACKLIGHT_PROGRAM} >/dev/null 2>&1; "
           f"echo 0 > {BL_POWER_PATH}; echo {BACKLIGHT_DIM} > {BACKLIGHT_PATH}")
ON_CMD = (f"supervisorctl start {BACKLIGHT_PROGRAM} >/dev/null 2>&1; "
          f"echo 0 > {BL_POWER_PATH}")

VERSION_FILE = "/etc/superbird/version"
WEBAPP_DIR = "/usr/share/qt-superbird-app/webapp"


def device_data_dir() -> Path:
    """Directory holding ``loader/`` and ``sleepd/`` (resolved at call time).

    ``config.device_dir()``: ``$TUXTHING_DATA_DIR/device``, else the repo
    checkout (dev), else ``/usr/share/tuxthing/device`` (package install).
    """
    try:
        from . import config

        return Path(config.device_dir())
    except Exception:   # config unavailable: same lookup order, locally
        pass
    env = os.environ.get("TUXTHING_DATA_DIR")
    if env:
        return Path(env) / "device"
    repo = Path(__file__).resolve().parent.parent / "device"
    if (repo / "loader" / "index.html").is_file():
        return repo
    return Path("/usr/share/tuxthing/device")


# Import-time snapshot (handy for tests/tools); installers resolve lazily.
_DEVICE_DIR = device_data_dir()
LOADER_DIR = _DEVICE_DIR / "loader"
SLEEPD_DIR = _DEVICE_DIR / "sleepd"


def default_loader_dir() -> Path:
    return device_data_dir() / "loader"


def default_sleepd_dir() -> Path:
    return device_data_dir() / "sleepd"
SLEEPD_NAME = "tuxthing-sleepd"
SLEEPD_PROGRAM = SLEEPD_NAME
SLEEPD_REMOTE = f"/etc/{SLEEPD_NAME}.sh"
SLEEPD_CONF_REMOTE = f"/etc/supervisor.d/{SLEEPD_NAME}.conf"
SLEEPD_SLEEP_AFTER_S = 1800
SLEEPD_WAKE_FOR_S = 30
# Pre-rename (carthing-player) sleep daemon: removed by every installer.
LEGACY_SLEEPD_PROGRAM = "ctp-sleepd"
LEGACY_SLEEPD_FILES = ("/etc/ctp-sleepd.sh", "/etc/supervisor.d/ctp-sleepd.conf",
                       "/var/log/ctp-sleepd.log", "/var/log/ctp-sleepd.log.1")
LEGACY_SLEEPD_STATE = ("/tmp/ctp-sleepd.input", "/tmp/ctp-sleepd.dark")

CDP_DEVICE_PORT = 2222           # Chromium --remote-debugging-port on the device
SCREENSHOT_TIMEOUT = 4.0

NOPERM_STATE = "no permissions"
NOPERM_POLLS = 2            # consecutive observations before `adb kill-server`
NOPERM_RECHECK = 2.0        # tracker: re-evaluate a lingering "no permissions" every N s
KILL_SERVER_MIN_INTERVAL = 30.0

TRACK_BACKOFF_MIN = 1.0
TRACK_BACKOFF_MAX = 10.0

# Stock supervisord programs we disable: `superbird` (dead stock Spotify UI,
# ~60 % of a core), `swupdate` (OTA updater), `bluetoothd` (unused).
# Never touch backlight / chromium / earlyoom / ctp-sleepd.
STOCK_DAEMONS = ("superbird", "swupdate", "bluetoothd")
PROTECTED_PROGRAMS = ("backlight", "chromium", "earlyoom", SLEEPD_PROGRAM,
                      LEGACY_SLEEPD_PROGRAM)
SUPERVISORD_CONF = "/etc/supervisord.conf"

LOADER_MARK = "tuxthing loader"      # <title> of device/loader/index.html
PROBE_TIMEOUT = 5.0
# One read-only `adb shell` (no remount): is the loader / sleep daemon conf there?
PROBE_CMD = (f"if grep -q {shlex.quote(LOADER_MARK)} {WEBAPP_DIR}/index.html 2>/dev/null; "
             "then echo loader=1; else echo loader=0; fi; "
             f"if [ -f {SLEEPD_CONF_REMOTE} ]; then echo sleepd=1; else echo sleepd=0; fi")


def parse_probe(out: str) -> dict[str, bool] | None:
    """``PROBE_CMD`` output → {"loader": bool, "sleepd": bool}, None if unreadable."""
    found = dict(re.findall(r"^(loader|sleepd)=([01])\s*$", out, flags=re.M))
    if set(found) != {"loader", "sleepd"}:
        return None
    return {k: v == "1" for k, v in found.items()}


# -- set-up devices record ----------------------------------------------------
# Serials of Car Things TuxThing was installed on, so the service only repairs
# (re-installs on) devices the user set up before. Lives in the user's state dir.

KNOWN_DEVICES_MAX = 50


def state_dir() -> Path:
    """``$XDG_STATE_HOME/tuxthing``, else ``~/.local/state/tuxthing``."""
    base = os.environ.get("XDG_STATE_HOME") or str(Path.home() / ".local" / "state")
    return Path(base) / "tuxthing"


def known_devices_path() -> Path:
    return state_dir() / "devices.json"


def known_devices() -> list[str]:
    try:
        data = json.loads(known_devices_path().read_text())
    except (OSError, ValueError):
        return []
    serials = data.get("serials") if isinstance(data, dict) else None
    if not isinstance(serials, list):
        return []
    return [s for s in serials if isinstance(s, str) and s]


def is_known_device(serial: str) -> bool:
    return serial in known_devices()


def _write_known(serials: list[str]) -> bool:
    path = known_devices_path()
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_name(path.name + ".tmp")
        tmp.write_text(json.dumps({"version": 1, "serials": serials}, indent=1) + "\n")
        os.replace(tmp, path)
    except OSError as e:
        log.warning("cannot write %s: %s", path, e)
        return False
    return True


def remember_device(serial: str | None) -> bool:
    """Record ``serial`` as set up. Never raises; True if the record holds it."""
    if not serial:
        return False
    serials = known_devices()
    if serial in serials:
        return True
    serials = (serials + [serial])[-KNOWN_DEVICES_MAX:]
    return _write_known(serials)


def forget_device(serial: str | None) -> None:
    serials = known_devices()
    if serial and serial in serials:
        _write_known([s for s in serials if s != serial])


def autostart_sed(program: str, enable: bool) -> str:
    """sed command flipping ``autostart`` only inside ``[program:<program>]``.

    The address range runs from the section header to the next ``[`` header,
    so other sections are untouched. Idempotent.
    """
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", program) or program in PROTECTED_PROGRAMS:
        raise ValueError(f"refusing to edit program {program!r}")
    old, new = ("false", "true") if enable else ("true", "false")
    return (f"sed -i '/^\\[program:{program}\\]/,/^\\[/ "
            f"s/^autostart[[:space:]]*=[[:space:]]*{old}[[:space:]]*$/autostart={new}/' "
            f"{SUPERVISORD_CONF}")


async def default_runner(argv: list[str], timeout: float) -> tuple[int, str, str]:
    """Run a command with a timeout. Never raises; failures map to rc != 0."""
    try:
        proc = await asyncio.create_subprocess_exec(
            *argv,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
    except (FileNotFoundError, PermissionError) as e:
        return 127, "", str(e)
    except Exception as e:  # pragma: no cover - defensive
        return 126, "", repr(e)
    try:
        out, err = await asyncio.wait_for(proc.communicate(), timeout)
    except asyncio.TimeoutError:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        try:
            await asyncio.wait_for(proc.wait(), 2)
        except Exception:
            pass
        return 124, "", f"timeout after {timeout}s: {' '.join(argv)}"
    except asyncio.CancelledError:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        raise
    return (
        proc.returncode if proc.returncode is not None else -1,
        out.decode("utf-8", "replace"),
        err.decode("utf-8", "replace"),
    )


def parse_devices(output: str) -> dict[str, dict[str, str]]:
    """Parse ``adb devices -l`` → {serial: {"state": ..., "product": ..., ...}}."""
    devices: dict[str, dict[str, str]] = {}
    for line in output.splitlines():
        line = line.strip()
        if not line or line.startswith("List of devices") or line.startswith("*"):
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        rest = line[len(parts[0]):].strip()
        # e.g. "no permissions (missing udev rules?); see [http://...] usb:1-6 transport_id:1"
        state = NOPERM_STATE if rest.startswith(NOPERM_STATE) else parts[1]
        info = {"state": state}
        for tok in parts[2:]:
            m = re.fullmatch(r"([a-z_]+):(\S+)", tok)
            if m:
                info[m.group(1)] = m.group(2)
        devices[parts[0]] = info
    return devices


def parse_track_frames(buf: bytes) -> tuple[list[str], bytes]:
    """Split ``adb track-devices`` output into frames.

    Each frame is a 4-hex-digit length followed by that many bytes of
    ``adb devices -l`` lines. Returns (complete frames, leftover bytes).
    Raises ValueError on a malformed length prefix.
    """
    frames: list[str] = []
    while len(buf) >= 4:
        head = buf[:4]
        if not re.fullmatch(rb"[0-9a-fA-F]{4}", head):
            raise ValueError(f"bad track-devices frame header {head!r}")
        n = int(head, 16)
        if len(buf) < 4 + n:
            break
        frames.append(buf[4:4 + n].decode("utf-8", "replace"))
        buf = buf[4 + n:]
    return frames, buf


async def default_spawner(argv: list[str]) -> Any:
    return await asyncio.create_subprocess_exec(
        *argv,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )


async def _kill_proc(proc: Any) -> None:
    if getattr(proc, "returncode", None) is None:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        except Exception:  # pragma: no cover - defensive
            log.debug("kill failed", exc_info=True)
    try:
        await asyncio.wait_for(proc.wait(), 1.0)
    except Exception:
        pass


def _server_started(out: str, err: str) -> bool:
    """True if this adb invocation had to (re)start the adb server."""
    text = out + err
    return "daemon not running" in text or "daemon started successfully" in text


def _looks_like_carthing(info: dict[str, str]) -> bool:
    return (
        "car-thing" in info.get("product", "").lower()
        or info.get("model", "").lower() == "car_thing"
    )


class _Adb:
    def __init__(self, adb: str, runner: Runner | None) -> None:
        self.adb = adb
        self.runner: Runner = runner or default_runner

    async def __call__(
        self, *args: str, serial: str | None = None, timeout: float = CMD_TIMEOUT
    ) -> tuple[int, str, str]:
        argv = [self.adb]
        if serial:
            argv += ["-s", serial]
        argv += list(args)
        try:
            return await self.runner(argv, timeout)
        except asyncio.CancelledError:
            raise
        except Exception as e:  # a buggy runner must not kill the loop
            return 1, "", repr(e)

    async def list_devices(self) -> dict[str, dict[str, str]] | None:
        devices, _ = await self.list_devices_ex()
        return devices

    async def list_devices_ex(self) -> tuple[dict[str, dict[str, str]] | None, bool]:
        """(devices or None on failure, whether the adb server was just started)."""
        rc, out, err = await self("devices", "-l")
        if rc != 0:
            return None, _server_started(out, err)
        return parse_devices(out), _server_started(out, err)

    async def kill_server(self) -> bool:
        rc, out, err = await self("kill-server")
        return rc == 0

    async def is_superbird(self, serial: str, info: dict[str, str]) -> bool | None:
        """True/False if determined, None if unknown (e.g. timeout → retry later)."""
        if _looks_like_carthing(info):
            return True
        rc, out, err = await self("shell", f"cat {VERSION_FILE}", serial=serial)
        if rc in (124, 127) or rc < 0:
            return None
        return rc == 0 and bool(out.strip())

    async def apply_reverse(self, serial: str, port: int) -> bool:
        rc, out, err = await self("reverse", f"tcp:{port}", f"tcp:{port}", serial=serial)
        if rc != 0:
            log.debug("adb reverse failed on %s: %s", serial, (err or out).strip())
        return rc == 0

    async def probe_install(self, serial: str) -> dict[str, bool] | None:
        """Read-only: {"loader": bool, "sleepd": bool}, or None if it couldn't tell."""
        rc, out, err = await self("shell", PROBE_CMD, serial=serial, timeout=PROBE_TIMEOUT)
        if rc != 0:
            log.debug("install probe failed on %s (rc=%d): %s", serial, rc, (err or out).strip())
            return None
        return parse_probe(out)

    async def backlight(self, serial: str, on: bool) -> bool:
        rc, out, err = await self("shell", ON_CMD if on else DIM_CMD, serial=serial)
        if rc != 0:
            log.debug("backlight cmd failed on %s: %s", serial, (err or out).strip())
        return rc == 0


class DeviceManager:
    def __init__(
        self,
        port: int,
        adb: str = "adb",
        *,
        runner: Runner | None = None,
        poll_interval: float = POLL_INTERVAL,
        clock: Callable[[], float] = time.monotonic,
        spawner: Spawner | None = None,
        track: bool | None = None,
    ) -> None:
        """``track``: follow ``adb track-devices`` (default) instead of polling.
        If a custom ``runner`` is given without a ``spawner``, polling is used
        (so tests can never spawn a real adb by accident)."""
        self.port = port
        self._clock = clock
        self.poll_interval = poll_interval
        self._adb = _Adb(adb, runner)
        self._spawn: Spawner = spawner or default_spawner
        if track is None:
            track = spawner is not None or runner is None
        self._track = track
        self._tracker_ok: bool | None = None      # for once-only transition logs
        self._sleep: Callable[[float], Awaitable[Any]] = asyncio.sleep   # tests override
        self.connected: bool = False
        self._identity: dict[str, bool] = {}       # serial -> is superbird (cached)
        self._present: set[str] = set()           # superbird serials currently attached
        # serial -> transport key for which our reverse rule was applied.
        # NOTE: never use `adb reverse --list` to check — on superbird firmware it
        # crashes adbd when a rule exists and the device drops off USB.
        self._applied: dict[str, str | None] = {}
        self._noperm_polls = 0                    # consecutive polls with "no permissions"
        self._last_kill: float | None = None
        self._adb_ok: bool | None = None
        self._lock = asyncio.Lock()
        # Called with the serial once per attach (new appearance or re-enumeration),
        # right after the reverse rule is applied. Must not block (spawn work).
        self.on_attach: Callable[[str], None] | None = None
        self._attach_pending: set[str] = set()

    # -- public API ---------------------------------------------------------

    async def run(self) -> None:
        log.info("device manager started (port %d, %s)", self.port,
                 "adb track-devices" if self._track else "polling")
        if self._track:
            await self._run_tracking()
            return
        while True:
            try:
                await self.poll_once()
            except asyncio.CancelledError:
                raise
            except Exception:
                log.exception("device poll failed")
            await asyncio.sleep(self.poll_interval)

    def status(self) -> dict[str, Any]:
        """For /api/status: connected flag plus the attached Car Thing's serial/transport."""
        serial = next((s for s in sorted(self._present) if s in self._applied), None)
        if serial is None and self._present:
            serial = sorted(self._present)[0]
        return {
            "connected": self.connected,
            "serial": serial,
            "transport": self._applied.get(serial) if serial else None,
        }

    async def set_backlight(self, on: bool) -> None:
        try:
            for serial in sorted(self._applied):
                if await self._adb.backlight(serial, on):
                    log.info("backlight %s on %s", "on" if on else "dim", serial)
                else:
                    log.warning("failed to set backlight on %s", serial)
        except asyncio.CancelledError:
            raise
        except Exception:
            log.exception("set_backlight failed")

    # -- tracking -----------------------------------------------------------

    async def _run_tracking(self) -> None:
        backoff = TRACK_BACKOFF_MIN
        while True:
            got = False
            try:
                got = await self._track_once()
                reason = "stream ended"
            except asyncio.CancelledError:
                raise
            except Exception as e:
                reason = str(e) or repr(e)
            if got:
                backoff = TRACK_BACKOFF_MIN
            if self._tracker_ok is not False:
                log.warning("adb track-devices stopped (%s); polling and restarting it "
                            "with backoff", reason)
            else:
                log.debug("adb track-devices failed again (%s); retry in %.0fs", reason, backoff)
            self._tracker_ok = False
            # The tracker dies with the adb server: assume rules are gone.
            self._applied.clear()
            try:
                await self.poll_once()             # fallback so nothing stalls
            except asyncio.CancelledError:
                raise
            except Exception:
                log.exception("fallback poll failed")
            await self._sleep(backoff)
            backoff = min(backoff * 2, TRACK_BACKOFF_MAX)

    async def _track_once(self) -> bool:
        """Run one tracker process until its stream ends. True if a frame arrived."""
        got = False
        proc = await self._spawn([self._adb.adb, "track-devices", "-l"])
        buf = b""
        last: dict[str, dict[str, str]] | None = None
        try:
            while True:
                if self._noperm_polls > 0 and last is not None:
                    try:
                        chunk = await asyncio.wait_for(proc.stdout.read(4096), NOPERM_RECHECK)
                    except asyncio.TimeoutError:
                        # Frames only come on change: re-evaluate the last snapshot
                        # so a lingering "no permissions" still triggers recovery.
                        async with self._lock:
                            await self._apply_snapshot(last)
                        continue
                else:
                    chunk = await proc.stdout.read(4096)
                if not chunk:
                    return got
                buf += chunk
                frames, buf = parse_track_frames(buf)
                for frame in frames:
                    last = parse_devices(frame)
                    if not got:
                        got = True
                        if self._tracker_ok is not True:
                            log.info("adb track-devices running")
                        self._tracker_ok = True
                    async with self._lock:
                        await self._apply_snapshot(last)
        finally:
            await _kill_proc(proc)

    # -- internals ----------------------------------------------------------

    async def poll_once(self) -> None:
        async with self._lock:
            await self._poll()

    async def _poll(self) -> None:
        devices, restarted = await self._adb.list_devices_ex()
        await self._apply_snapshot(devices, restarted)

    async def _apply_snapshot(
        self, devices: dict[str, dict[str, str]] | None, restarted: bool = False
    ) -> None:
        """Feed one device-list snapshot (poll or tracker frame) into the state."""
        if restarted and self._applied:
            # Fresh adb server: all reverse rules are gone, and transport ids
            # restart from 1, so they may coincide with the ones we recorded.
            log.info("adb server was (re)started; reverse rules will be re-applied")
            self._applied.clear()
        if devices is None:
            if self._adb_ok is not False:
                log.warning("`adb devices` failed; will keep retrying")
            self._adb_ok = False
            self._forget(set(self._present))
            self._update_connected()
            return
        if self._adb_ok is False:
            log.info("adb is responding again")
        self._adb_ok = True

        if await self._check_noperm(devices):
            return

        online = {s: i for s, i in devices.items() if i.get("state") == "device"}

        superbirds: dict[str, str | None] = {}   # serial -> transport_id (or None)
        for serial, info in online.items():
            ident = self._identity.get(serial)
            if ident is None:
                ident = await self._adb.is_superbird(serial, info)
                if ident is None:
                    continue  # unknown, retry next poll
                self._identity[serial] = ident
                if ident:
                    log.info("Car Thing detected: %s", serial)
                else:
                    log.info("ignoring non-Car-Thing adb device %s", serial)
            if ident:
                superbirds[serial] = info.get("transport_id")

        gone = self._present - set(superbirds)
        if gone:
            for s in sorted(gone):
                log.info("Car Thing disconnected: %s", s)
            self._forget(gone)
        for s in sorted(set(superbirds) - self._present):
            log.info("Car Thing attached: %s", s)
            self._attach_pending.add(s)
        self._present = set(superbirds)

        for serial, transport in sorted(superbirds.items()):
            await self._ensure(serial, transport)
        self._update_connected()

    async def _ensure(self, serial: str, transport: str | None) -> None:
        """Apply the reverse rule once per (serial, transport_id).

        A new transport_id means the device re-enumerated or the adb server
        restarted, so the rule is gone. Without a transport_id we apply once per
        appearance (``_forget`` drops the entry when the device disappears).
        No device traffic at all in steady state.
        """
        if serial in self._applied and self._applied[serial] == transport:
            return
        if serial in self._applied:
            log.info("new adb transport for %s (%s → %s); re-applying reverse",
                     serial, self._applied[serial], transport)
            del self._applied[serial]
            self._attach_pending.add(serial)    # re-enumerated (e.g. rebooted unseen)
        if not await self._adb.apply_reverse(serial, self.port):
            log.warning("adb reverse tcp:%d failed on %s; will retry", self.port, serial)
            return
        log.info("adb reverse tcp:%d tcp:%d applied on %s (transport %s)",
                 self.port, self.port, serial, transport)
        self._applied[serial] = transport
        if serial in self._attach_pending:
            self._attach_pending.discard(serial)
            if self.on_attach is not None:
                try:
                    self.on_attach(serial)
                except Exception:
                    log.exception("on_attach callback failed")

    async def probe_install(self, serial: str) -> dict[str, bool] | None:
        """Read-only check whether the loader / sleep daemon conf are on the device."""
        return await self._adb.probe_install(serial)

    async def _check_noperm(self, devices: dict[str, dict[str, str]]) -> bool:
        """Recover an adb server stuck on "no permissions". True if it was killed."""
        stuck = sorted(s for s, i in devices.items() if i.get("state") == NOPERM_STATE)
        if not stuck:
            self._noperm_polls = 0
            return False
        self._noperm_polls += 1
        if self._noperm_polls == 1:
            log.info("adb reports 'no permissions' for %s", ", ".join(stuck))
        if self._noperm_polls < NOPERM_POLLS:
            return False
        now = self._clock()
        if self._last_kill is not None and now - self._last_kill < KILL_SERVER_MIN_INTERVAL:
            return False
        self._last_kill = now
        self._noperm_polls = 0
        log.warning("adb stuck on 'no permissions' for %s; restarting adb server "
                    "(adb kill-server)", ", ".join(stuck))
        await self._adb.kill_server()
        self._forget(set(self._present))
        self._applied.clear()
        self._update_connected()
        return True

    def _forget(self, serials: set[str]) -> None:
        self._present -= serials
        for s in serials:
            self._applied.pop(s, None)
            self._attach_pending.discard(s)

    def _update_connected(self) -> None:
        now = any(s in self._applied for s in self._present)
        if now != self.connected:
            log.info("device %s", "connected" if now else "disconnected")
        self.connected = now


async def _find_superbird(adb: _Adb) -> str:
    devices = await adb.list_devices()
    if devices is None:
        raise RuntimeError("`adb devices` failed — is adb installed and working?")
    for serial, info in devices.items():
        if info.get("state") != "device":
            continue
        if await adb.is_superbird(serial, info):
            return serial
    states = ", ".join(f"{s} ({i.get('state')})" for s, i in devices.items()) or "none"
    raise RuntimeError(f"no Car Thing found over adb (devices: {states})")


def render_sleepd(port: int, sleep_after_s: int = SLEEPD_SLEEP_AFTER_S,
                  wake_for_s: int = SLEEPD_WAKE_FOR_S, *, src: Path | str | None = None) -> str:
    """tuxthing-sleepd.sh with the port and timings written into its defaults.

    ``sleep_after_s`` 0 = never sleep; ``wake_for_s`` is clamped to >= 1.
    """
    path = Path(src) if src is not None else default_sleepd_dir() / f"{SLEEPD_NAME}.sh"
    text = path.read_text()
    values = {
        "TUXTHING_PORT": int(port),
        "SLEEP_AFTER": max(0, int(sleep_after_s)),
        "WAKE_FOR": max(1, int(wake_for_s)),
    }
    for var, value in values.items():
        text, n = re.subn(rf'^{var}="\$\{{{var}:-\d+\}}"',
                          f'{var}="${{{var}:-{value}}}"', text, count=1, flags=re.M)
        if n != 1:
            raise RuntimeError(f"{var} default line not found in {path}")
    return text


class _Installer:
    def __init__(self, a: _Adb, serial: str) -> None:
        self.a = a
        self.serial = serial

    async def sh(self, step: str, cmd: str, *, required: bool = True,
                 timeout: float = CMD_TIMEOUT) -> None:
        log.info("[%s] %s", self.serial, step)
        rc, out, err = await self.a("shell", cmd, serial=self.serial, timeout=timeout)
        if rc != 0:
            msg = f"{step} failed (rc={rc}): {(err or out).strip()}"
            if required:
                raise RuntimeError(msg)
            log.warning("%s", msg)

    async def push(self, local: Path | str, remote: str) -> None:
        log.info("[%s] push %s -> %s", self.serial, Path(local).name, remote)
        rc, out, err = await self.a("push", str(local), remote, serial=self.serial,
                                    timeout=PUSH_TIMEOUT)
        if rc != 0:
            raise RuntimeError(f"adb push {local} failed (rc={rc}): {(err or out).strip()}")

    async def push_webapp(self, src: Path) -> None:
        q_app = shlex.quote(WEBAPP_DIR)
        await self.sh("remove old webapp", f"rm -rf {q_app} && mkdir -p {q_app}")
        files = sorted(p for p in src.rglob("*") if p.is_file())
        dirs = sorted({p.parent.relative_to(src).as_posix() for p in files} - {"."})
        if dirs:
            await self.sh(
                "create directories",
                "mkdir -p " + " ".join(shlex.quote(f"{WEBAPP_DIR}/{d}") for d in dirs),
            )
        for f in files:
            await self.push(f, f"{WEBAPP_DIR}/{f.relative_to(src).as_posix()}")

    async def push_sleepd(self, port: int, src: Path, sleep_after_s: int = SLEEPD_SLEEP_AFTER_S,
                          wake_for_s: int = SLEEPD_WAKE_FOR_S) -> None:
        script = render_sleepd(port, sleep_after_s, wake_for_s, src=src / f"{SLEEPD_NAME}.sh")
        with tempfile.TemporaryDirectory(prefix="tuxthing-") as tmp:
            local = Path(tmp) / f"{SLEEPD_NAME}.sh"
            local.write_text(script)
            await self.push(local, SLEEPD_REMOTE)
        await self.sh("chmod sleepd", f"chmod 755 {SLEEPD_REMOTE}")
        await self.sh("create supervisor.d", f"mkdir -p {Path(SLEEPD_CONF_REMOTE).parent}")
        await self.push(src / f"{SLEEPD_NAME}.conf", SLEEPD_CONF_REMOTE)

    async def remove_legacy_files(self) -> None:
        """(rw window) delete the pre-rename ctp-sleepd script/conf/logs."""
        await self.sh("remove legacy ctp-sleepd files",
                      "rm -f " + " ".join(LEGACY_SLEEPD_FILES))

    async def remove_sleepd_files(self) -> None:
        """(rw window) delete tuxthing-sleepd and legacy ctp-sleepd files."""
        await self.sh("remove sleep daemon files",
                      "rm -f " + " ".join((SLEEPD_REMOTE, SLEEPD_CONF_REMOTE,
                                           f"/var/log/{SLEEPD_NAME}.log",
                                           f"/var/log/{SLEEPD_NAME}.log.1")
                                          + LEGACY_SLEEPD_FILES))

    async def supervisor_update(self) -> None:
        """reread+update: adds/changes programs from conf files and drops removed ones
        (a dropped sleep daemon is stopped; its exit trap turns the backlight on)."""
        await self.sh("supervisorctl reread/update",
                      "supervisorctl reread && supervisorctl update",
                      required=False, timeout=30)

    async def remove_state_files(self, *, current: bool = False) -> None:
        files = list(LEGACY_SLEEPD_STATE)
        if current:
            files += [f"/tmp/{SLEEPD_NAME}.input", f"/tmp/{SLEEPD_NAME}.dark"]
        await self.sh("remove sleep daemon state files", "rm -f " + " ".join(files),
                      required=False)

    async def edit_stock_autostart(self, *, enable: bool) -> None:
        for prog in STOCK_DAEMONS:
            await self.sh(f"{'enable' if enable else 'disable'} autostart of {prog}",
                          autostart_sed(prog, enable))

    async def stop_start_stock(self, *, enable: bool) -> None:
        verb = "start" if enable else "stop"
        for prog in STOCK_DAEMONS:
            # best effort: stopping a stopped program / starting a running one errors
            await self.sh(f"{verb} {prog}", f"supervisorctl {verb} {prog}",
                          required=False, timeout=30)

    async def finish_fs(self) -> None:
        await self.sh("sync", "sync")
        await self.sh("remount / read-only", "mount -o remount,ro /", required=False)

    async def activate_sleepd(self) -> None:
        # reread+update picks up a new/changed conf (and drops the legacy
        # ctp-sleepd program); restart applies a changed script when the conf
        # itself didn't change (or starts it after update).
        await self.supervisor_update()
        await self.remove_state_files()
        await self.sh(f"restart {SLEEPD_PROGRAM}",
                      f"supervisorctl restart {SLEEPD_PROGRAM}",
                      required=False, timeout=30)


def _check_sleepd_src(src: Path) -> None:
    for name in (f"{SLEEPD_NAME}.sh", f"{SLEEPD_NAME}.conf"):
        if not (src / name).is_file():
            raise RuntimeError(f"sleepd file not found: {src / name}")


async def install_loader(
    port: int,
    adb: str = "adb",
    *,
    runner: Runner | None = None,
    loader_dir: Path | str | None = None,
    sleepd_dir: Path | str | None = None,
    sleep_after_s: int = SLEEPD_SLEEP_AFTER_S,
    wake_for_s: int = SLEEPD_WAKE_FOR_S,
    serial: str | None = None,
) -> None:
    """Install device/loader/ as the Car Thing's webapp plus tuxthing-sleepd,
    disable stock daemons, remove legacy ctp-sleepd, restart Chromium.
    ``serial`` = None picks the first Car Thing. On success the serial is
    recorded as set up (``remember_device``)."""
    a = _Adb(adb, runner)
    src = Path(loader_dir) if loader_dir is not None else default_loader_dir()
    sleepd_src = Path(sleepd_dir) if sleepd_dir is not None else default_sleepd_dir()
    if not (src / "index.html").is_file():
        raise RuntimeError(f"loader not found: {src / 'index.html'}")
    _check_sleepd_src(sleepd_src)

    if serial is None:
        serial = await _find_superbird(a)
    log.info("installing loader on %s from %s", serial, src)
    inst = _Installer(a, serial)

    await inst.sh("remount / read-write", "mount -o remount,rw /")
    await inst.push_webapp(src)
    await inst.push_sleepd(port, sleepd_src, sleep_after_s, wake_for_s)
    await inst.remove_legacy_files()
    await inst.edit_stock_autostart(enable=False)
    await inst.finish_fs()

    log.info("[%s] adb reverse tcp:%d tcp:%d", serial, port, port)
    if not await a.apply_reverse(serial, port):
        log.warning("adb reverse failed; the running service will retry")

    await inst.activate_sleepd()
    await inst.stop_start_stock(enable=False)
    await inst.sh("restart chromium", "supervisorctl restart chromium", timeout=30)
    remember_device(serial)
    log.info("loader installed on %s", serial)


async def install_sleepd(
    port: int,
    sleep_after_s: int = SLEEPD_SLEEP_AFTER_S,
    wake_for_s: int = SLEEPD_WAKE_FOR_S,
    adb: str = "adb",
    *,
    runner: Runner | None = None,
    sleepd_dir: Path | str | None = None,
) -> None:
    """(Re)install only tuxthing-sleepd (with these timings); removes legacy ctp-sleepd."""
    a = _Adb(adb, runner)
    sleepd_src = Path(sleepd_dir) if sleepd_dir is not None else default_sleepd_dir()
    _check_sleepd_src(sleepd_src)
    serial = await _find_superbird(a)
    log.info("installing %s on %s (sleep_after=%ss wake_for=%ss)", SLEEPD_NAME, serial,
             sleep_after_s, wake_for_s)
    inst = _Installer(a, serial)
    await inst.sh("remount / read-write", "mount -o remount,rw /")
    await inst.push_sleepd(port, sleepd_src, sleep_after_s, wake_for_s)
    await inst.remove_legacy_files()
    await inst.finish_fs()
    await inst.activate_sleepd()
    log.info("%s installed on %s", SLEEPD_NAME, serial)


async def uninstall_device(adb: str = "adb", *, runner: Runner | None = None) -> None:
    """Restore stock daemons and remove the sleep daemon (new + legacy). Leaves the loader.
    Also drops the serial from the set-up record, so the service won't repair it."""
    a = _Adb(adb, runner)
    serial = await _find_superbird(a)
    forget_device(serial)
    log.info("uninstalling tuxthing device parts from %s", serial)
    inst = _Installer(a, serial)
    await inst.sh("remount / read-write", "mount -o remount,rw /")
    await inst.edit_stock_autostart(enable=True)
    await inst.remove_sleepd_files()
    await inst.finish_fs()
    await inst.supervisor_update()          # drops tuxthing-sleepd / ctp-sleepd
    await inst.remove_state_files(current=True)
    await inst.sh("backlight on", ON_CMD, required=False)
    await inst.stop_start_stock(enable=True)
    log.info("device parts removed from %s (loader left in place)", serial)


async def reboot(serial: str | None = None, adb: str = "adb", *,
                 runner: Runner | None = None) -> None:
    """Reboot the Car Thing. The adb connection drops, so a non-zero exit is expected."""
    a = _Adb(adb, runner)
    if serial is None:
        serial = await _find_superbird(a)
    log.info("[%s] rebooting", serial)
    rc, out, err = await a("shell", "sync; reboot", serial=serial, timeout=CMD_TIMEOUT)
    if rc != 0:
        # adbd is killed mid-command, so a non-zero status is normal here.
        log.info("[%s] reboot command exited %d (expected when the link drops): %s",
                 serial, rc, (err or out).strip())


# -- screenshot (Chromium DevTools protocol over adb forward) -----------------

_forwards: dict[str, int] = {}     # serial -> local port forwarded to device CDP


async def _ensure_forward(a: _Adb, serial: str, rebind: bool = False) -> int | None:
    port = _forwards.get(serial)
    if port is not None and not rebind:
        return port
    # tcp:0 lets adb pick a free port (printed on stdout); rebinding the same
    # local port repairs a forward lost with a reconnect without leaking a new one.
    local = f"tcp:{port}" if port is not None else "tcp:0"
    rc, out, err = await a("forward", local, f"tcp:{CDP_DEVICE_PORT}", serial=serial)
    if rc != 0:
        log.debug("adb forward failed on %s: %s", serial, (err or out).strip())
        _forwards.pop(serial, None)
        return None
    if port is None:
        try:
            port = int(out.strip().splitlines()[-1])
        except (ValueError, IndexError):
            log.debug("unexpected adb forward output: %r", out)
            return None
    _forwards[serial] = port
    return port


def _pick_target(targets: list[dict]) -> dict | None:
    pages = [t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
    for pred in (lambda t: "?device=1" in t.get("url", ""),
                 lambda t: t.get("url", "").startswith(("http://127.0.0.1", "file://")),
                 lambda t: True):
        for t in pages:
            if pred(t):
                return t
    return None


@asynccontextmanager
async def _cdp_page(port: int):
    import aiohttp
    from yarl import URL

    async with aiohttp.ClientSession() as session:
        async with session.get(f"http://127.0.0.1:{port}/json/list") as r:
            targets = await r.json(content_type=None)
        target = _pick_target(targets if isinstance(targets, list) else [])
        if target is None:
            raise RuntimeError("no page target in DevTools")
        # The URL names whatever host:port Chromium thinks it has: point it at our forward.
        ws_url = URL(target["webSocketDebuggerUrl"]).with_host("127.0.0.1").with_port(port)
        async with session.ws_connect(ws_url, max_msg_size=64 * 1024 * 1024) as ws:
            yield ws


async def _cdp_capture(port: int) -> bytes:
    async with _cdp_page(port) as ws:
        await ws.send_json({"id": 1, "method": "Page.captureScreenshot",
                            "params": {"format": "png"}})
        async for msg in ws:
            data = msg.json()
            if data.get("id") != 1:
                continue
            if "error" in data:
                raise RuntimeError(f"captureScreenshot: {data['error']}")
            return base64.b64decode(data["result"]["data"])
        raise RuntimeError("DevTools websocket closed")


async def screencast(publish: Callable[[bytes], None], *, adb: str = "adb",
                     runner: Runner | None = None) -> None:
    """Push JPEGs on repaint until cancelled. A static page can be silent indefinitely."""
    a = _Adb(adb, runner)
    async with asyncio.timeout(SCREENSHOT_TIMEOUT) as startup:
        serial = await _find_superbird(a)
        port = await _ensure_forward(a, serial, rebind=True)
        if port is None:
            raise RuntimeError("DevTools forward unavailable")
        async with _cdp_page(port) as ws:
            await ws.send_json({"id": 1, "method": "Page.startScreencast",
                                "params": {"format": "jpeg", "quality": 60}})
            seq = 1
            try:
                async for msg in ws:
                    event = msg.json()
                    if "error" in event:
                        raise RuntimeError(f"screencast: {event['error']}")
                    if event.get("method") != "Page.screencastFrame":
                        continue
                    if seq == 1:
                        startup.reschedule(None)
                    frame = event["params"]
                    publish(base64.b64decode(frame["data"], validate=True))
                    seq += 1
                    await ws.send_json({"id": seq, "method": "Page.screencastFrameAck",
                                        "params": {"sessionId": frame["sessionId"]}})
            finally:
                if not ws.closed:
                    with suppress(OSError, RuntimeError):
                        await ws.send_json({"id": seq + 1, "method": "Page.stopScreencast"})


async def screenshot(serial: str | None = None, adb: str = "adb", *,
                     runner: Runner | None = None,
                     timeout: float = SCREENSHOT_TIMEOUT) -> bytes | None:
    """PNG of the Car Thing screen, or None (no device / DevTools unreachable / timeout)."""
    a = _Adb(adb, runner)

    async def go() -> bytes | None:
        nonlocal serial
        if serial is None:
            try:
                serial = await _find_superbird(a)
            except RuntimeError:
                return None
        port = await _ensure_forward(a, serial)
        if port is None:
            return None
        try:
            return await _cdp_capture(port)
        except (OSError, asyncio.TimeoutError) as e:
            # aiohttp.ClientConnectorError is an OSError: forward probably stale
            log.debug("DevTools via tcp:%d failed (%s); re-forwarding", port, e)
        port = await _ensure_forward(a, serial, rebind=True)
        if port is None:
            return None
        return await _cdp_capture(port)

    try:
        return await asyncio.wait_for(go(), timeout)
    except asyncio.CancelledError:
        raise
    except Exception as e:
        log.debug("screenshot failed: %s", e)
        return None


async def _set_stock_daemons(enable: bool, adb: str, runner: Runner | None) -> None:
    a = _Adb(adb, runner)
    serial = await _find_superbird(a)
    log.info("%s stock daemons %s on %s", "restoring" if enable else "disabling",
             ", ".join(STOCK_DAEMONS), serial)
    inst = _Installer(a, serial)
    await inst.sh("remount / read-write", "mount -o remount,rw /")
    await inst.edit_stock_autostart(enable=enable)
    await inst.finish_fs()
    await inst.stop_start_stock(enable=enable)
    log.info("stock daemons %s on %s", "restored" if enable else "disabled", serial)


async def disable_stock_daemons(adb: str = "adb", *, runner: Runner | None = None) -> None:
    """Persistently disable superbird/swupdate/bluetoothd (autostart=false + stop)."""
    await _set_stock_daemons(False, adb, runner)


async def restore_stock_daemons(adb: str = "adb", *, runner: Runner | None = None) -> None:
    """Inverse of disable_stock_daemons (autostart=true + start)."""
    await _set_stock_daemons(True, adb, runner)


def _main(argv: list[str] | None = None) -> int:
    """`python -m tuxthing.device <command>` (low-level; `tuxthing setup` is the friendly path)"""
    import argparse

    parser = argparse.ArgumentParser(prog="python -m tuxthing.device")
    parser.add_argument("command", choices=["install-loader", "install-sleepd",
                                            "disable-stock", "restore-stock",
                                            "uninstall-device", "reboot", "screenshot"])
    parser.add_argument("--out", default="tuxthing-screen.png", help="screenshot file")
    parser.add_argument("--port", type=int, default=8780)
    parser.add_argument("--adb", default="adb")
    args = parser.parse_args(argv)
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s")
    async def shot() -> None:
        png = await screenshot(adb=args.adb)
        if png is None:
            raise RuntimeError("screenshot failed (no device or DevTools unreachable)")
        Path(args.out).write_bytes(png)
        log.info("wrote %s (%d bytes)", args.out, len(png))

    jobs = {
        "install-loader": lambda: install_loader(args.port, args.adb),
        "install-sleepd": lambda: install_sleepd(args.port, adb=args.adb),
        "disable-stock": lambda: disable_stock_daemons(args.adb),
        "restore-stock": lambda: restore_stock_daemons(args.adb),
        "uninstall-device": lambda: uninstall_device(args.adb),
        "reboot": lambda: reboot(adb=args.adb),
        "screenshot": shot,
    }
    try:
        asyncio.run(jobs[args.command]())
    except RuntimeError as e:
        log.error("%s", e)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(_main())
