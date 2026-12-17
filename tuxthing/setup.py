"""`tuxthing setup` and `tuxthing doctor`.

setup  — idempotent, step by step: dependencies, udev rule, legacy service
         migration, the systemd user service, waiting for the Car Thing, then
         loader + sleep daemon + stock-daemon tweaks on the device, and a final
         verification. Never runs sudo; prints the exact command instead.
doctor — read-only diagnostics of the same things. Exit code 0 = no problems.

Everything external (commands, HTTP, filesystem roots, sleeping) goes through
a ``Ctx`` so tests can run both flows without a device or systemd.
"""

from __future__ import annotations

import asyncio
import importlib.util
import logging
import os
import re
import shutil
import socket
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Awaitable, Callable, TextIO

from . import device as dev

UNIT = "tuxthing.service"
LEGACY_UNIT = "carthing-player.service"
PACKAGED_UNIT = Path("/usr/lib/systemd/user") / UNIT
UDEV_DIRS = (Path("/usr/lib/udev/rules.d"), Path("/etc/udev/rules.d"))
UDEV_RULE_NAME = "60-tuxthing.rules"
USB_VENDOR, USB_PRODUCT = "1d6b", "1014"     # DeskThing/superbird adb gadget
PY_MODULES = ("aiohttp", "dbus_next")

# Package names per package manager, for install hints.
_PKGS = {
    "adb":      {"pacman": "android-tools", "apt": "adb", "dnf": "android-tools", "zypper": "android-tools"},
    "pactl":    {"pacman": "libpulse", "apt": "pulseaudio-utils", "dnf": "pulseaudio-utils", "zypper": "pulseaudio-utils"},
    "wpctl":    {"pacman": "wireplumber", "apt": "wireplumber", "dnf": "wireplumber", "zypper": "wireplumber"},
    "aiohttp":  {"pacman": "python-aiohttp", "apt": "python3-aiohttp", "dnf": "python3-aiohttp", "zypper": "python3-aiohttp"},
    "dbus_next": {"pacman": "python-dbus-next", "apt": "python3-dbus-next", "dnf": "python3-dbus-next", "zypper": "python3-dbus-next"},
}
_REINSTALL = {"pacman": "sudo pacman -S tuxthing", "apt": "sudo apt install --reinstall tuxthing",
              "dnf": "sudo dnf reinstall tuxthing", "zypper": "sudo zypper install -f tuxthing"}
_INSTALL = {"pacman": "sudo pacman -S", "apt": "sudo apt install", "dnf": "sudo dnf install", "zypper": "sudo zypper install"}


def install_hint(which, *names: str) -> str:
    """`sudo <pm> install <pkgs>` for the first package manager found (pacman, apt, dnf, zypper)."""
    for pm in ("pacman", "apt", "dnf", "zypper"):
        if which(pm):
            return _INSTALL[pm] + " " + " ".join(_PKGS[n][pm] for n in names)
    return "install " + ", ".join(names) + " with your package manager"


def reinstall_hint(which) -> str:
    """Command that reinstalls the tuxthing package (restores deleted packaged files)."""
    for pm in ("pacman", "apt", "dnf", "zypper"):
        if which(pm):
            return _REINSTALL[pm]
    return "reinstall the tuxthing package with your package manager"

PKG_DIR = Path(__file__).resolve().parent
_REPO = PKG_DIR.parent

Http = Callable[..., Awaitable[tuple[int, str]]]


def detect_repo() -> Path | None:
    """The dev checkout this module runs from, or None for a package install."""
    if (_REPO / "systemd" / UNIT).is_file() and (_REPO / "tuxthing").is_dir():
        return _REPO
    return None


async def default_http(url: str, headers: dict[str, str] | None = None,
                       timeout: float = 3.0) -> tuple[int, str]:
    """GET → (status, body); (0, error text) when unreachable."""
    try:
        import aiohttp

        t = aiohttp.ClientTimeout(total=timeout)
        async with aiohttp.ClientSession(timeout=t) as s:
            async with s.get(url, headers=headers or {}) as r:
                return r.status, await r.text(errors="replace")
    except Exception as e:  # connection refused, timeout, ...
        return 0, str(e) or type(e).__name__


def default_port_in_use(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        try:
            s.bind(("127.0.0.1", port))
        except OSError:
            return True
    return False


def _default_config_home() -> Path:
    return Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")


@dataclass
class Ctx:
    port: int
    adb: str = "adb"
    runner: dev.Runner = dev.default_runner              # systemctl / adb / ...
    http: Http = default_http
    which: Callable[[str], str | None] = shutil.which
    module_available: Callable[[str], bool] = lambda m: importlib.util.find_spec(m) is not None
    port_in_use: Callable[[int], bool] = default_port_in_use
    sleep: Callable[[float], Awaitable[Any]] = asyncio.sleep
    config_home: Path = field(default_factory=_default_config_home)
    udev_dirs: tuple[Path, ...] = UDEV_DIRS
    packaged_unit: Path = PACKAGED_UNIT
    repo: Path | None = field(default_factory=detect_repo)
    config_file: Path | None = None                     # None = tuxthing.config default
    # device steps (defaults call tuxthing.device with this ctx's adb/runner)
    install: Callable[..., Awaitable[None]] | None = None
    poll_s: float = 1.0
    health_wait_s: float = 15.0
    verify_wait_s: float = 25.0

    @property
    def packaged(self) -> bool:
        return self.repo is None

    @property
    def user_unit_dir(self) -> Path:
        return self.config_home / "systemd" / "user"

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    async def run(self, *argv: str, timeout: float = 20.0) -> tuple[int, str, str]:
        return await self.runner(list(argv), timeout)

    async def systemctl(self, *args: str) -> tuple[int, str, str]:
        return await self.run("systemctl", "--user", *args)

    async def do_install(self, sleep_after_s: int, wake_for_s: int) -> None:
        if self.install is not None:
            await self.install(self.port, sleep_after_s, wake_for_s)
            return
        await dev.install_loader(self.port, self.adb, runner=self.runner,
                                 sleep_after_s=sleep_after_s, wake_for_s=wake_for_s)


# ---------------------------------------------------------------- output

class Out:
    """✓/✗/! checklist on a terminal; ASCII markers when not a TTY."""

    def __init__(self, stream: TextIO | None = None, fancy: bool | None = None) -> None:
        self.stream = stream or sys.stdout
        if fancy is None:
            fancy = bool(getattr(self.stream, "isatty", lambda: False)()) \
                and os.environ.get("TERM") != "dumb"
        self.fancy = fancy
        self.fails = 0
        self.warns = 0

    def _c(self, code: str, text: str) -> str:
        return f"\033[{code}m{text}\033[0m" if self.fancy else text

    def _line(self, text: str = "") -> None:
        print(text, file=self.stream, flush=True)

    def head(self, text: str) -> None:
        self._line()
        self._line(self._c("1", text) if self.fancy else f"== {text}")

    def _mark(self, fancy: str, plain: str, color: str, msg: str, hints: tuple[str, ...]) -> None:
        mark = self._c(color, fancy) if self.fancy else plain
        self._line(f"  {mark} {msg}")
        pad = "      " if self.fancy else "         "
        for h in hints:
            for line in h.splitlines():
                self._line(pad + line)

    def ok(self, msg: str, *hints: str) -> None:
        self._mark("✓", "[ OK ]", "32", msg, hints)

    def fail(self, msg: str, *hints: str) -> None:
        self.fails += 1
        self._mark("✗", "[FAIL]", "31", msg, hints)

    def warn(self, msg: str, *hints: str) -> None:
        self.warns += 1
        self._mark("!", "[WARN]", "33", msg, hints)

    def info(self, msg: str) -> None:
        self._line(("    " if self.fancy else "       ") + msg)

    def cmd(self, command: str) -> str:
        return self._c("36", command) if self.fancy else command


# ---------------------------------------------------------------- checks

def find_udev_rule(dirs: tuple[Path, ...]) -> Path | None:
    """A rules file (tuxthing/superbird named) that covers the adb gadget 1d6b:1014."""
    for d in dirs:
        try:
            files = sorted(d.glob("*.rules"))
        except OSError:
            continue
        for f in files:
            name = f.name.lower()
            if "tuxthing" not in name and "superbird" not in name:
                continue
            try:
                text = f.read_text(errors="replace").lower()
            except OSError:
                continue
            if USB_VENDOR in text and USB_PRODUCT in text:
                return f
    return None


def udev_install_command(ctx: Ctx) -> str:
    src = (ctx.repo / "udev" / "60-superbird.rules") if ctx.repo else Path("60-superbird.rules")
    return (f"sudo install -Dm644 {src} /etc/udev/rules.d/{UDEV_RULE_NAME}\n"
            "sudo udevadm control --reload && sudo udevadm trigger")


async def check_deps(ctx: Ctx, out: Out, *, service: bool) -> bool:
    """Returns False if adb is missing (device steps impossible)."""
    adb_path = ctx.which(ctx.adb)
    if adb_path:
        out.ok(f"adb found ({adb_path})")
    else:
        out.fail("adb not found", "Install it: " + out.cmd(install_hint(ctx.which, "adb")))
    if service:
        if ctx.which("pactl"):
            out.ok("pactl found")
        else:
            out.fail("pactl not found (needed for volume and mic control)",
                     "Install it: " + out.cmd(install_hint(ctx.which, "pactl")))
        if ctx.which("wpctl"):
            out.ok("wpctl found")
        else:
            out.ok("wpctl not found: system volume uses pactl instead")
        missing = [m for m in PY_MODULES if not ctx.module_available(m)]
        if missing:
            if ctx.packaged:
                hint = install_hint(ctx.which, *missing)
            else:
                hint = f"{ctx.repo}/.venv/bin/pip install -e {ctx.repo}"
            out.fail("Python modules missing: " + ", ".join(missing), "Install: " + out.cmd(hint))
        else:
            out.ok("Python modules available (" + ", ".join(PY_MODULES) + ")")
    return bool(adb_path)


def check_udev(ctx: Ctx, out: Out) -> bool:
    rule = find_udev_rule(ctx.udev_dirs)
    if rule:
        out.ok(f"udev rule for the Car Thing present ({rule})")
        return True
    if ctx.packaged:
        out.fail(f"udev rule missing (expected /usr/lib/udev/rules.d/{UDEV_RULE_NAME})",
                 "Reinstall the package: " + out.cmd(reinstall_hint(ctx.which)))
    else:
        out.fail("udev rule for the Car Thing is missing (adb would get 'no permissions')",
                 "Run this once, then unplug and replug the Car Thing:",
                 out.cmd(udev_install_command(ctx)))
    return False


def _legacy_unit_paths(ctx: Ctx) -> list[Path]:
    d = ctx.user_unit_dir
    return [p for p in (d / LEGACY_UNIT, d / "default.target.wants" / LEGACY_UNIT)
            if p.is_symlink() or p.exists()]


async def migrate_legacy(ctx: Ctx, out: Out) -> None:
    paths = _legacy_unit_paths(ctx)
    if not paths:
        return
    await ctx.systemctl("disable", "--now", LEGACY_UNIT)
    for p in paths:
        try:
            p.unlink()
        except FileNotFoundError:
            pass
        except OSError as e:
            out.warn(f"could not remove {p}: {e}")
    await ctx.systemctl("daemon-reload")
    out.ok(f"Removed the old {LEGACY_UNIT} (replaced by {UNIT})")


async def health_ok(ctx: Ctx) -> bool:
    status, body = await ctx.http(ctx.base_url + "/health")
    return status == 200 and body.strip().lower().startswith("ok")


async def wait_health(ctx: Ctx, seconds: float) -> bool:
    loop = asyncio.get_running_loop()
    end = loop.time() + seconds
    while True:
        if await health_ok(ctx):
            return True
        if loop.time() >= end:
            return False
        await ctx.sleep(ctx.poll_s)


async def fetch_status(ctx: Ctx) -> dict | None:
    """/api/status using the token embedded in /settings (same as the settings page)."""
    status, page = await ctx.http(ctx.base_url + "/settings")
    if status != 200:
        return None
    m = re.search(r'name="tuxthing-token"\s+content="([^"]+)"', page)
    if not m:
        return None
    status, body = await ctx.http(ctx.base_url + "/api/status",
                                  headers={"X-TuxThing-Token": m.group(1)})
    if status != 200:
        return None
    import json

    try:
        data = json.loads(body)
    except ValueError:
        return None
    return data if isinstance(data, dict) else None


async def setup_service(ctx: Ctx, out: Out) -> bool:
    user_unit = ctx.user_unit_dir / UNIT
    if ctx.packaged:
        if user_unit.is_symlink() or user_unit.exists():
            out.warn(f"{user_unit} overrides the packaged service",
                     "If that's an old dev setup, remove it and re-run setup:",
                     out.cmd(f"rm {user_unit} && systemctl --user daemon-reload && tuxthing setup"))
        elif not ctx.packaged_unit.exists():
            out.fail(f"{ctx.packaged_unit} is missing",
                     "Reinstall the package: " + out.cmd(reinstall_hint(ctx.which)))
            return False
        else:
            out.ok(f"Packaged service found ({ctx.packaged_unit})")
    else:
        src = ctx.repo / "systemd" / UNIT
        if user_unit.is_symlink() and os.path.realpath(user_unit) == os.path.realpath(src):
            out.ok(f"Dev service linked ({user_unit} → {src})")
        elif user_unit.is_symlink() or user_unit.exists():
            out.warn(f"{user_unit} exists and isn't linked to this checkout; leaving it alone")
        else:
            user_unit.parent.mkdir(parents=True, exist_ok=True)
            user_unit.symlink_to(src)
            out.ok(f"Linked dev service {user_unit} → {src}")

    await ctx.systemctl("daemon-reload")
    rc_active, active, _ = await ctx.systemctl("is-active", UNIT)
    rc_en, enabled, _ = await ctx.systemctl("is-enabled", UNIT)
    was_running = active.strip() == "active"
    if enabled.strip() != "enabled" or not was_running:
        rc, so, se = await ctx.systemctl("enable", "--now", UNIT)
        if rc != 0:
            out.fail(f"could not enable/start {UNIT}: {(se or so).strip()}",
                     "Details: " + out.cmd(f"journalctl --user -u {UNIT} -n 50"))
            return False
    out.ok(f"{UNIT} enabled and {'running' if was_running else 'started'}")

    if await wait_health(ctx, ctx.health_wait_s):
        out.ok(f"Server answering on {ctx.base_url}")
        return True
    hints = ["Details: " + out.cmd(f"journalctl --user -u {UNIT} -n 50")]
    if ctx.port_in_use(ctx.port):
        hints.insert(0, f"Port {ctx.port} is in use — is another program using it?")
    out.fail(f"Server not answering on {ctx.base_url}", *hints)
    return False


async def wait_for_device(ctx: Ctx, out: Out, *, wait: bool) -> str | None:
    a = dev._Adb(ctx.adb, ctx.runner)
    shown: set[str] = set()

    def once(key: str, fn: Callable[[], None]) -> None:
        if key not in shown:
            shown.add(key)
            fn()

    while True:
        devices = await a.list_devices()
        if devices is None:
            once("adb", lambda: out.info("adb isn't responding yet; retrying…"))
        else:
            for serial, info in devices.items():
                state = info.get("state")
                if state == "device" and await a.is_superbird(serial, info):
                    out.ok(f"Car Thing connected ({serial})")
                    return serial
                if state == dev.NOPERM_STATE:
                    once("noperm", lambda: out.info(
                        "adb sees a device but has no permission (udev rule missing, or "
                        "plugged in before login) — replug the Car Thing."))
                elif state in ("unauthorized", "offline"):
                    once(state, lambda: out.info(f"Device {serial} is {state}; waiting…"))
        if not wait:
            out.warn("No Car Thing connected — skipped the device steps",
                     "Plug it in, then run: " + out.cmd("tuxthing setup --device-only"))
            return None
        once("wait", lambda: out.info(
            "Waiting for the Car Thing… plug it into a USB port (Ctrl+C to cancel)"))
        await ctx.sleep(ctx.poll_s)


def device_timings(ctx: Ctx) -> tuple[int, int]:
    """(sleep_after_s, wake_for_s) from config.toml [device], else defaults."""
    try:
        from . import config
        from .settings import Settings

        path = ctx.config_file or (config.config_dir() / "config.toml")
        s = Settings(path)
        s.load()
        d = s.data.get("device", {})
        return int(d["sleep_after_min"]) * 60, int(d["wake_for_s"])
    except Exception:
        return dev.SLEEPD_SLEEP_AFTER_S, dev.SLEEPD_WAKE_FOR_S


async def install_device(ctx: Ctx, out: Out, serial: str | None = None) -> bool:
    sleep_after_s, wake_for_s = device_timings(ctx)
    out.info("Installing on the Car Thing (takes ~10 s; the screen restarts)…")
    dev_log = logging.getLogger("tuxthing.device")
    old_level = dev_log.level
    dev_log.setLevel(logging.WARNING)          # keep the checklist readable
    try:
        await ctx.do_install(sleep_after_s, wake_for_s)
    except Exception as e:
        out.fail(f"Installing on the Car Thing failed: {e}",
                 "Re-run " + out.cmd("tuxthing setup --device-only") + " after replugging it.")
        return False
    finally:
        dev_log.setLevel(old_level)
    dev.remember_device(serial)     # lets the service repair it after a firmware reset
    out.ok("Loader page installed (the screen opens tuxthing when the PC is reachable)")
    mins = sleep_after_s // 60
    out.ok(f"Sleep daemon installed (screen off after {mins} min without the PC; "
           f"a touch/button wakes it for {wake_for_s} s)")
    out.ok("Unused stock daemons disabled (" + ", ".join(dev.STOCK_DAEMONS) + ")")
    return True


async def verify(ctx: Ctx, out: Out, *, service_expected: bool) -> None:
    loop = asyncio.get_running_loop()
    end = loop.time() + ctx.verify_wait_s
    st: dict | None = None
    while True:
        st = await fetch_status(ctx)
        connected = bool(st and (st.get("device") or {}).get("connected"))
        page = bool(st and int(st.get("clients") or 0) > 0)
        if (connected and page) or loop.time() >= end:
            break
        await ctx.sleep(ctx.poll_s)
    if st is None:
        msg = "Server not reachable, can't verify the connection"
        hint = "Start it: " + out.cmd(f"systemctl --user start {UNIT}")
        (out.fail if service_expected else out.warn)(msg, hint)
        return
    serial = (st.get("device") or {}).get("serial")
    if connected:
        out.ok("Port forwarding (adb reverse) active" + (f" on {serial}" if serial else ""))
    else:
        out.fail("The server doesn't see the Car Thing yet",
                 "Check " + out.cmd("tuxthing doctor"))
    if page:
        out.ok("The Car Thing screen is connected to the server")
    else:
        out.warn("The Car Thing screen hasn't connected yet (Chromium may still be starting)",
                 "Give it a few seconds, then check " + out.cmd("tuxthing doctor"))


async def setup_async(ctx: Ctx, out: Out, *, device_only: bool = False, wait: bool = True) -> int:
    out.head("Checking dependencies")
    adb_ok = await check_deps(ctx, out, service=not device_only)
    check_udev(ctx, out)

    service_ok = False
    if not device_only:
        out.head("Background service")
        await migrate_legacy(ctx, out)
        service_ok = await setup_service(ctx, out)

    if adb_ok:
        out.head("Car Thing")
        serial = await wait_for_device(ctx, out, wait=wait)
        if serial is not None and await install_device(ctx, out, serial):
            out.head("Verifying")
            await verify(ctx, out, service_expected=not device_only or service_ok)

    out.head("Done" if out.fails == 0 else "Finished with problems")
    if out.fails == 0:
        out.ok("tuxthing is set up")
    out.info(f"Settings:    {out.cmd(ctx.base_url + '/settings')}")
    out.info(f"Preview:     {out.cmd(ctx.base_url + '/')}")
    out.info(f"Diagnostics: {out.cmd('tuxthing doctor')}")
    return 0 if out.fails == 0 else 1


# ---------------------------------------------------------------- doctor

def parse_slot(cmdline: str) -> str | None:
    """``_a`` / ``_b`` from ``androidboot.slot_suffix=`` in /proc/cmdline, else None."""
    m = re.search(r"(?:^|\s)androidboot\.slot_suffix=(_a|_b)(?=\s|$)", cmdline or "")
    return m.group(1) if m else None


def _parse_supervisor_status(text: str) -> dict[str, str]:
    """`supervisorctl status` → {program: STATE}."""
    states: dict[str, str] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and re.fullmatch(r"[A-Z_]+", parts[1]):
            states[parts[0]] = parts[1]
    return states


async def doctor_async(ctx: Ctx, out: Out) -> int:
    out.head("Dependencies")
    adb_ok = await check_deps(ctx, out, service=True)
    check_udev(ctx, out)

    out.head("Service")
    if _legacy_unit_paths(ctx):
        out.warn(f"Old {LEGACY_UNIT} still installed",
                 "Run " + out.cmd("tuxthing setup") + " to migrate it")
    user_unit = ctx.user_unit_dir / UNIT
    if user_unit.is_symlink() or user_unit.exists():
        where = f"user unit {user_unit}"
        if ctx.packaged and ctx.packaged_unit.exists():
            out.warn(f"{user_unit} overrides the packaged service")
    elif ctx.packaged_unit.exists():
        where = f"packaged unit {ctx.packaged_unit}"
    else:
        where = None
    if where is None:
        out.fail(f"{UNIT} is not installed", "Run " + out.cmd("tuxthing setup"))
    else:
        _, enabled, _ = await ctx.systemctl("is-enabled", UNIT)
        _, active, _ = await ctx.systemctl("is-active", UNIT)
        enabled, active = enabled.strip() or "unknown", active.strip() or "unknown"
        if enabled == "enabled":
            out.ok(f"{UNIT} enabled ({where})")
        else:
            out.warn(f"{UNIT} is {enabled} (won't start at login)",
                     "Fix: " + out.cmd(f"systemctl --user enable {UNIT}"))
        if active == "active":
            out.ok(f"{UNIT} running")
        else:
            out.fail(f"{UNIT} is {active}",
                     "Logs: " + out.cmd(f"journalctl --user -u {UNIT} -n 50"),
                     "Start: " + out.cmd(f"systemctl --user start {UNIT}"))

    healthy = await health_ok(ctx)
    if healthy:
        out.ok(f"Server answering on {ctx.base_url}")
    elif ctx.port_in_use(ctx.port):
        out.fail(f"Port {ctx.port} is taken but tuxthing isn't answering there",
                 "Another program may be using it: " + out.cmd(f"ss -ltnp 'sport = :{ctx.port}'"))
    else:
        out.fail(f"Nothing listening on {ctx.base_url}")
    st = await fetch_status(ctx) if healthy else None

    out.head("Car Thing")
    if not adb_ok:
        out.fail("Can't check the Car Thing without adb")
        return _doctor_done(out)
    a = dev._Adb(ctx.adb, ctx.runner)
    devices = await a.list_devices()
    serial = None
    explained = False
    if devices is None:
        out.fail("`adb devices` failed")
    else:
        for s, info in devices.items():
            state = info.get("state")
            if state == "device" and await a.is_superbird(s, info):
                serial = s
                break
            if state == dev.NOPERM_STATE:
                explained = True
                out.fail(f"adb has no permission for {s}",
                         "Check the udev rule above, then replug the Car Thing"
                         + (" (the service also retries by restarting adb)" if healthy else ""))
            elif state in ("unauthorized", "offline"):
                explained = True
                out.fail(f"Device {s} is {state}", "Replug the Car Thing")
        if serial is None and not explained:
            out.fail("No Car Thing connected", "Plug it in via USB")
    if serial is None:
        return _doctor_done(out)
    out.ok(f"Car Thing connected ({serial})")

    if st is not None:
        dstat = st.get("device") or {}
        if dstat.get("connected"):
            out.ok("Port forwarding (adb reverse) active")
        else:
            out.fail("The server doesn't see the Car Thing as connected",
                     "Logs: " + out.cmd(f"journalctl --user -u {UNIT} -n 50"))
        if int(st.get("clients") or 0) > 0:
            out.ok("The Car Thing screen is connected to the server")
        else:
            out.warn("No screen connected to the server",
                     "Re-run " + out.cmd("tuxthing setup --device-only") + " if this persists")
    elif healthy:
        out.warn("Couldn't read /api/status (older server?)")

    # Read-only device checks.
    rc, text, _ = await a("shell", f"grep -c 'tuxthing loader' {dev.WEBAPP_DIR}/index.html",
                          serial=serial)
    loader = rc == 0 and text.strip() not in ("", "0")
    rc, text, err = await a("shell", "supervisorctl status", serial=serial)
    progs = _parse_supervisor_status(text)
    stock_running = [p for p in dev.STOCK_DAEMONS if progs.get(p) == "RUNNING"]
    # Stock firmware is back: no loader, stock daemons running, no sleep daemon at all.
    stock_back = (not loader and bool(stock_running) and dev.SLEEPD_PROGRAM not in progs
                  and dev.LEGACY_SLEEPD_PROGRAM not in progs)

    if loader:
        out.ok("Loader page installed")
    elif stock_back:
        _, cmdline, _ = await a("shell", "cat /proc/cmdline", serial=serial)
        slot = parse_slot(cmdline)
        out.fail("The Car Thing is running its stock Spotify software again"
                 + (f" (system slot {slot})" if slot else ""),
                 "Interrupted boots probably made it switch to its other system slot, "
                 "which still has the stock software.",
                 "Fix: " + out.cmd("tuxthing setup --device-only")
                 + " or Settings → System → Reinstall loader")
    else:
        out.fail("Loader page not installed", "Run " + out.cmd("tuxthing setup --device-only"))

    if not progs:
        out.warn(f"Couldn't read supervisorctl status: {(err or text).strip()[:200]}")
    elif stock_back:
        pass   # sleep daemon missing and stock daemons running: explained above
    else:
        sleepd = progs.get(dev.SLEEPD_PROGRAM)
        if sleepd == "RUNNING":
            out.ok(f"Sleep daemon ({dev.SLEEPD_PROGRAM}) running")
        else:
            out.fail(f"Sleep daemon {dev.SLEEPD_PROGRAM} is {sleepd or 'not installed'}",
                     "Run " + out.cmd("tuxthing setup --device-only"))
        if dev.LEGACY_SLEEPD_PROGRAM in progs:
            out.warn(f"Old {dev.LEGACY_SLEEPD_PROGRAM} still installed on the device",
                     "Run " + out.cmd("tuxthing setup --device-only") + " to remove it")
        running = stock_running
        if running:
            out.warn("Stock daemons running: " + ", ".join(running)
                     + " (superbird alone uses ~60% of a CPU core)",
                     "Disable them: " + out.cmd("tuxthing setup --device-only"))
        else:
            out.ok("Unused stock daemons disabled (" + ", ".join(dev.STOCK_DAEMONS) + ")")
        for p in ("chromium", "backlight"):
            if p in progs and progs[p] != "RUNNING" and not (
                    p == "backlight" and progs[p] == "STOPPED"):   # dimmed/asleep is fine
                out.warn(f"Device program {p} is {progs[p]}")
    return _doctor_done(out)


def _doctor_done(out: Out) -> int:
    out.head("Summary")
    if out.fails == 0:
        out.ok("No problems found" + (f" ({out.warns} warning(s))" if out.warns else ""))
        return 0
    out.fail(f"{out.fails} problem(s), {out.warns} warning(s)")
    out.fails -= 1        # the summary line itself isn't a problem
    return 1


# ---------------------------------------------------------------- entry points

def _run(coro_fn: Callable[[], Awaitable[int]], out: Out) -> int:
    try:
        return asyncio.run(coro_fn())
    except KeyboardInterrupt:
        print(file=out.stream)
        out.info("Cancelled.")
        return 130


def run_setup(port: int, device_only: bool = False, wait: bool = True, *,
              ctx: Ctx | None = None, out: Out | None = None) -> int:
    ctx = ctx or Ctx(port=port)
    out = out or Out()
    return _run(lambda: setup_async(ctx, out, device_only=device_only, wait=wait), out)


def run_doctor(port: int, *, ctx: Ctx | None = None, out: Out | None = None) -> int:
    ctx = ctx or Ctx(port=port)
    out = out or Out()
    return _run(lambda: doctor_async(ctx, out), out)
