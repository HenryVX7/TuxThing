"""tuxthing setup / doctor with fake systemctl, adb and HTTP (no real system access)."""

from __future__ import annotations

import asyncio
import io
import json
from pathlib import Path

import pytest

from tuxthing import device as dev
from tuxthing import setup as st

SERIAL = "SB0000000001"
PORT = 8780
CT_LINE = (f"{SERIAL}           device usb:1-6.4.2.3 product:spotify-car-thing "
           "model:Car_Thing device:evt transport_id:1")
NOPERM_LINE = (f"{SERIAL}  no permissions; see [http://developer.android.com/tools/device.html] "
               "usb:1-6.4.2.3 transport_id:1")
SUPERVISOR_OK = """\
backlight                        RUNNING   pid 301, uptime 1:00:00
bluetoothd                       STOPPED   Dec 16 07:00 PM
chromium                         RUNNING   pid 302, uptime 1:00:00
earlyoom                         RUNNING   pid 303, uptime 1:00:00
superbird                        STOPPED   Dec 16 07:00 PM
swupdate                         STOPPED   Dec 16 07:00 PM
tuxthing-sleepd                  RUNNING   pid 304, uptime 1:00:00
"""


class FakeSystem:
    """systemctl --user + adb + HTTP to the tuxthing server."""

    def __init__(self, tmp: Path) -> None:
        self.calls: list[list[str]] = []
        self.enabled = False
        self.active = False
        self.start_fails = False
        self.server_works = True          # service becomes healthy when started
        self.adb_frames: list[list[str]] = [[CT_LINE]]   # successive `adb devices -l` results
        self.supervisor = SUPERVISOR_OK
        self.loader_installed = True
        self.cmdline = "console=ttyS0,115200 androidboot.slot_suffix=_a rootwait\n"
        self.device_connected = True
        self.clients = 1
        self.token = "tok123"
        self.status_calls = 0

    # -- runner
    async def __call__(self, argv: list[str], timeout: float) -> tuple[int, str, str]:
        self.calls.append(list(argv))
        assert argv[0] != "sudo", "setup must never run sudo"
        if argv[:2] == ["systemctl", "--user"]:
            return self.systemctl(argv[2:])
        if argv[0] == "adb":
            return self.adb(argv[1:])
        return 127, "", f"unexpected command {argv}"

    def systemctl(self, args: list[str]) -> tuple[int, str, str]:
        if args == ["daemon-reload"]:
            return 0, "", ""
        if args == ["is-active", st.UNIT]:
            return (0, "active\n", "") if self.active else (3, "inactive\n", "")
        if args == ["is-enabled", st.UNIT]:
            return (0, "enabled\n", "") if self.enabled else (1, "disabled\n", "")
        if args == ["enable", "--now", st.UNIT]:
            if self.start_fails:
                return 1, "", "Job for tuxthing.service failed."
            self.enabled = self.active = True
            return 0, "", ""
        if args == ["disable", "--now", st.LEGACY_UNIT]:
            return 0, "", ""
        return 1, "", f"unexpected systemctl {args}"

    def adb(self, args: list[str]) -> tuple[int, str, str]:
        assert "--list" not in args and not any(a.startswith("--remove") for a in args)
        if args == ["devices", "-l"]:
            lines = self.adb_frames.pop(0) if len(self.adb_frames) > 1 else self.adb_frames[0]
            return 0, "List of devices attached\n" + "".join(l + "\n" for l in lines) + "\n", ""
        if args[:3] == ["-s", SERIAL, "shell"]:
            cmd = args[3]
            if cmd == "supervisorctl status":
                return 0, self.supervisor, ""
            if cmd.startswith("grep -c 'tuxthing loader'"):
                return (0, "1\n", "") if self.loader_installed else (1, "0\n", "")
            if cmd == "cat /proc/cmdline":
                return 0, self.cmdline, ""
            # only read-only commands are allowed from doctor/setup directly
            raise AssertionError(f"unexpected device shell command {cmd!r}")
        return 1, "", f"unexpected adb {args}"

    # -- http
    async def http(self, url: str, headers=None, timeout: float = 3.0) -> tuple[int, str]:
        up = self.active and self.server_works
        if not up:
            return 0, "Cannot connect"
        path = url.split(str(PORT), 1)[1]
        if path == "/health":
            return 200, "ok"
        if path == "/settings":
            return 200, f'<html><head>\n<meta name="tuxthing-token" content="{self.token}">'
        if path == "/api/status":
            if (headers or {}).get("X-TuxThing-Token") != self.token:
                return 403, "forbidden"
            self.status_calls += 1
            return 200, json.dumps({"version": "0.1.0", "clients": self.clients,
                                    "device": {"connected": self.device_connected,
                                               "serial": SERIAL, "transport": "1"}})
        return 404, ""

    def systemctl_calls(self) -> list[list[str]]:
        return [c[2:] for c in self.calls if c[:2] == ["systemctl", "--user"]]


@pytest.fixture
def env(tmp_path: Path):
    return make_env(tmp_path)


def make_env(tmp_path: Path):
    sysm = FakeSystem(tmp_path)
    repo = tmp_path / "repo"
    (repo / "systemd").mkdir(parents=True)
    (repo / "tuxthing").mkdir()
    (repo / "udev").mkdir()
    (repo / "systemd" / st.UNIT).write_text("[Unit]\n")
    (repo / "udev" / "60-superbird.rules").write_text("1d6b 1014")
    udev_etc = tmp_path / "etc-udev"
    udev_etc.mkdir()
    (udev_etc / "60-superbird.rules").write_text(
        'SUBSYSTEM=="usb", ATTRS{idVendor}=="1d6b", ATTRS{idProduct}=="1014", TAG+="uaccess"\n')
    cfg = tmp_path / "config.toml"
    cfg.write_text("[device]\nsleep_after_min = 10\nwake_for_s = 20\n")
    installs: list[tuple] = []

    async def fake_install(port, sleep_after_s, wake_for_s):
        installs.append((port, sleep_after_s, wake_for_s))

    async def no_sleep(_s):
        await asyncio.sleep(0)

    ctx = st.Ctx(
        port=PORT, runner=sysm, http=sysm.http,
        which=lambda name: f"/usr/bin/{name}",
        module_available=lambda m: True,
        port_in_use=lambda p: False,
        sleep=no_sleep,
        config_home=tmp_path / "config",
        udev_dirs=(tmp_path / "usr-udev", udev_etc),
        packaged_unit=tmp_path / "usr-lib-systemd" / st.UNIT,
        repo=repo, config_file=cfg, install=fake_install,
        poll_s=0.0, health_wait_s=0.05, verify_wait_s=0.05,
    )
    return sysm, ctx, installs, tmp_path


def out_plain() -> tuple[st.Out, io.StringIO]:
    buf = io.StringIO()
    return st.Out(buf, fancy=False), buf


def run_setup(ctx, **kw) -> tuple[int, str]:
    out, buf = out_plain()
    rc = st.run_setup(PORT, ctx=ctx, out=out, **kw)
    return rc, buf.getvalue()


def run_doctor(ctx) -> tuple[int, str]:
    out, buf = out_plain()
    rc = st.run_doctor(PORT, ctx=ctx, out=out)
    return rc, buf.getvalue()


def _legacy(ctx: st.Ctx, tmp: Path) -> list[Path]:
    d = ctx.user_unit_dir
    (d / "default.target.wants").mkdir(parents=True)
    old_repo_unit = tmp / "old" / "carthing-player.service"
    old_repo_unit.parent.mkdir()
    old_repo_unit.write_text("[Unit]\n")
    a = d / st.LEGACY_UNIT
    a.symlink_to(old_repo_unit)
    b = d / "default.target.wants" / st.LEGACY_UNIT
    b.symlink_to(a)
    return [a, b]


# --------------------------------------------------------------------- setup

def test_fresh_dev_setup_with_legacy_migration(env) -> None:
    sysm, ctx, installs, tmp = env
    legacy = _legacy(ctx, tmp)
    rc, text = run_setup(ctx)
    print(text)
    assert rc == 0, text
    # legacy unit migrated
    assert ["disable", "--now", st.LEGACY_UNIT] in sysm.systemctl_calls()
    assert not any(p.is_symlink() or p.exists() for p in legacy)
    assert "Removed the old carthing-player.service" in text
    # dev unit linked + enabled/started
    unit = ctx.user_unit_dir / st.UNIT
    assert unit.is_symlink() and unit.resolve() == (ctx.repo / "systemd" / st.UNIT).resolve()
    assert ["enable", "--now", st.UNIT] in sysm.systemctl_calls()
    # device installed with configured timings
    assert installs == [(PORT, 600, 20)]
    for line in ("[ OK ] adb found", "[ OK ] udev rule", "tuxthing.service enabled and started",
                 "[ OK ] Server answering on http://127.0.0.1:8780",
                 f"[ OK ] Car Thing connected ({SERIAL})",
                 "[ OK ] Sleep daemon installed (screen off after 10 min without the PC; "
                 "a touch/button wakes it for 20 s)",
                 "[ OK ] Port forwarding (adb reverse) active on SB0000000001",
                 "[ OK ] The Car Thing screen is connected to the server",
                 "[ OK ] tuxthing is set up", "http://127.0.0.1:8780/settings"):
        assert line in text, line
    assert "✓" not in text and "\033[" not in text          # plain (non-TTY) output


def test_setup_is_idempotent(env) -> None:
    sysm, ctx, installs, tmp = env
    _legacy(ctx, tmp)
    assert run_setup(ctx)[0] == 0
    sysm.calls.clear()
    rc, text = run_setup(ctx)
    assert rc == 0, text
    calls = sysm.systemctl_calls()
    assert ["enable", "--now", st.UNIT] not in calls          # already enabled + active
    assert ["disable", "--now", st.LEGACY_UNIT] not in calls  # nothing to migrate
    assert "Removed the old" not in text
    assert "Dev service linked" in text and "enabled and running" in text
    assert len(installs) == 2                                 # device step re-applied safely


def test_missing_udev_rule_prints_exact_sudo_command(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.udev_dirs = (tmp / "nothing",)
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "[FAIL] udev rule for the Car Thing is missing" in text
    assert (f"sudo install -Dm644 {ctx.repo}/udev/60-superbird.rules "
            "/etc/udev/rules.d/60-tuxthing.rules") in text
    assert "sudo udevadm control --reload && sudo udevadm trigger" in text
    assert not any("sudo" in c for c in sysm.calls)            # printed, never run


def test_missing_udev_rule_packaged(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.udev_dirs = (tmp / "nothing",)
    ctx.repo = None
    ctx.packaged_unit.parent.mkdir(parents=True)
    ctx.packaged_unit.write_text("[Unit]\n")
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "sudo pacman -S tuxthing" in text


def test_missing_udev_rule_packaged_fedora(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.udev_dirs = (tmp / "nothing",)
    ctx.repo = None
    ctx.which = lambda name: None if name in ("pacman", "apt") else f"/usr/bin/{name}"
    ctx.packaged_unit.parent.mkdir(parents=True)
    ctx.packaged_unit.write_text("[Unit]\n")
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "sudo dnf reinstall tuxthing" in text
    assert "pacman" not in text


def test_missing_packaged_unit_hint_follows_package_manager(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.repo = None
    ctx.which = lambda name: None if name in ("pacman", "apt") else f"/usr/bin/{name}"
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "is missing" in text
    assert "sudo dnf reinstall tuxthing" in text
    assert "pacman" not in text


def test_udev_rule_detection(tmp_path: Path) -> None:
    d = tmp_path / "r"
    d.mkdir()
    (d / "99-other.rules").write_text("1d6b 1014")                 # wrong name
    (d / "60-superbird.rules").write_text("idVendor 18d1 4e40")    # wrong ids
    assert st.find_udev_rule((d,)) is None
    (d / "60-tuxthing.rules").write_text('ATTRS{idVendor}=="1d6b", ATTRS{idProduct}=="1014"')
    assert st.find_udev_rule((tmp_path / "missing", d)) == d / "60-tuxthing.rules"


def test_no_wait_without_device(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.adb_frames = [[]]
    rc, text = run_setup(ctx, wait=False)
    assert rc == 0, text
    assert installs == []
    assert "[WARN] No Car Thing connected — skipped the device steps" in text
    assert "tuxthing setup --device-only" in text


def test_device_appears_later(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.adb_frames = [[], [], [NOPERM_LINE], [NOPERM_LINE], [CT_LINE]]
    rc, text = run_setup(ctx)
    assert rc == 0, text
    assert installs == [(PORT, 600, 20)]
    assert text.count("Waiting for the Car Thing") == 1
    assert text.count("has no permission") == 1


def test_ctrl_c_while_waiting(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.adb_frames = [[]]

    async def interrupt(_s):
        raise KeyboardInterrupt

    ctx.sleep = interrupt
    rc, text = run_setup(ctx, device_only=True)
    assert rc == 130
    assert "Cancelled." in text
    assert installs == []


def test_device_only_skips_service(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.active = sysm.enabled = True
    rc, text = run_setup(ctx, device_only=True)
    assert rc == 0, text
    assert sysm.systemctl_calls() == []
    assert "Background service" not in text
    assert installs == [(PORT, 600, 20)]


def test_device_only_with_server_down_warns(env) -> None:
    sysm, ctx, installs, tmp = env
    rc, text = run_setup(ctx, device_only=True)
    assert rc == 0, text
    assert "[WARN] Server not reachable" in text


def test_service_start_failure(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.start_fails = True
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "[FAIL] could not enable/start tuxthing.service" in text
    assert "journalctl --user -u tuxthing.service -n 50" in text


def test_server_not_answering_mentions_port(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.server_works = False
    ctx.port_in_use = lambda p: True
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "Port 8780 is in use" in text


def test_install_failure_reported(env) -> None:
    sysm, ctx, installs, tmp = env

    async def boom(*a):
        raise RuntimeError("adb push index.html failed (rc=1): device offline")

    ctx.install = boom
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "[FAIL] Installing on the Car Thing failed: adb push index.html failed" in text


def test_packaged_mode_warns_about_shadowing_dev_unit(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.repo = None
    ctx.packaged_unit.parent.mkdir(parents=True)
    ctx.packaged_unit.write_text("[Unit]\n")
    ctx.user_unit_dir.mkdir(parents=True)
    (ctx.user_unit_dir / st.UNIT).write_text("[Unit]\n")
    rc, text = run_setup(ctx)
    assert rc == 0, text
    assert "overrides the packaged service" in text
    assert (ctx.user_unit_dir / st.UNIT).exists()             # not removed automatically


def test_packaged_mode_clean(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.repo = None
    ctx.packaged_unit.parent.mkdir(parents=True)
    ctx.packaged_unit.write_text("[Unit]\n")
    rc, text = run_setup(ctx)
    assert rc == 0, text
    assert "Packaged service found" in text
    assert not (ctx.user_unit_dir / st.UNIT).exists()


def test_missing_deps(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.which = lambda name: "/usr/bin/pacman" if name == "pacman" else None
    ctx.module_available = lambda m: m != "dbus_next"
    rc, text = run_setup(ctx)
    assert rc == 1
    assert "sudo pacman -S android-tools" in text
    assert "sudo pacman -S libpulse" in text                  # pactl is required
    assert "wpctl not found: system volume uses pactl instead" in text  # wpctl is optional
    assert "Python modules missing: dbus_next" in text
    assert installs == []                                     # no adb → no device steps


def test_install_hints_follow_the_package_manager() -> None:
    def only(pm):
        return lambda name: f"/usr/bin/{pm}" if name == pm else None
    assert st.install_hint(only("apt"), "adb", "aiohttp") == "sudo apt install adb python3-aiohttp"
    assert st.install_hint(only("dnf"), "pactl") == "sudo dnf install pulseaudio-utils"
    assert st.install_hint(only("zypper"), "dbus_next") == "sudo zypper install python3-dbus-next"
    assert st.install_hint(lambda n: None, "adb") == "install adb with your package manager"
    assert st.install_hint(only("dnf"), "adb", "dbus_next") == \
        "sudo dnf install android-tools python3-dbus-next"


def test_reinstall_hints_follow_the_package_manager() -> None:
    def only(pm):
        return lambda name: f"/usr/bin/{pm}" if name == pm else None
    assert st.reinstall_hint(only("pacman")) == "sudo pacman -S tuxthing"
    assert st.reinstall_hint(only("dnf")) == "sudo dnf reinstall tuxthing"
    assert st.reinstall_hint(only("apt")) == "sudo apt install --reinstall tuxthing"
    assert st.reinstall_hint(only("zypper")) == "sudo zypper install -f tuxthing"
    assert "package manager" in st.reinstall_hint(lambda n: None)


def test_timings_default_without_config(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.config_file = tmp / "missing.toml"
    assert run_setup(ctx)[0] == 0
    assert installs == [(PORT, 1800, 30)]


def test_fancy_output_markers() -> None:
    buf = io.StringIO()
    out = st.Out(buf, fancy=True)
    out.ok("good")
    out.fail("bad", "hint")
    out.warn("meh")
    text = buf.getvalue()
    assert "✓" in text and "✗" in text and "!" in text and "\033[32m" in text
    assert (out.fails, out.warns) == (1, 1)


def test_default_install_calls_device_install_loader(monkeypatch) -> None:
    seen = {}

    async def fake_install_loader(port, adb="adb", **kw):
        seen.update(port=port, adb=adb, **kw)

    monkeypatch.setattr(dev, "install_loader", fake_install_loader)
    ctx = st.Ctx(port=8790, adb="/opt/adb")
    asyncio.run(ctx.do_install(120, 15))
    assert seen["port"] == 8790 and seen["adb"] == "/opt/adb"
    assert seen["sleep_after_s"] == 120 and seen["wake_for_s"] == 15


# --------------------------------------------------------------------- doctor

def _healthy(sysm: FakeSystem, ctx: st.Ctx) -> None:
    sysm.enabled = sysm.active = True
    ctx.user_unit_dir.mkdir(parents=True, exist_ok=True)
    (ctx.user_unit_dir / st.UNIT).symlink_to(ctx.repo / "systemd" / st.UNIT)


def test_doctor_all_good(env) -> None:
    sysm, ctx, installs, tmp = env
    _healthy(sysm, ctx)
    rc, text = run_doctor(ctx)
    print(text)
    assert rc == 0, text
    assert "[FAIL]" not in text
    for line in ("tuxthing.service enabled", "tuxthing.service running",
                 "Server answering", f"Car Thing connected ({SERIAL})",
                 "Port forwarding (adb reverse) active", "screen is connected",
                 "Loader page installed", "Sleep daemon (tuxthing-sleepd) running",
                 "Unused stock daemons disabled", "No problems found"):
        assert line in text, line
    # doctor is read-only
    calls = sysm.systemctl_calls()
    assert all(c[0] in ("is-enabled", "is-active") for c in calls), calls
    assert installs == []


def test_doctor_reports_problems(env) -> None:
    sysm, ctx, installs, tmp = env
    _healthy(sysm, ctx)
    _legacy(ctx, tmp)
    sysm.device_connected = False
    sysm.clients = 0
    sysm.loader_installed = False
    sysm.supervisor = SUPERVISOR_OK.replace(
        "superbird                        STOPPED", "superbird                        RUNNING"
    ).replace("tuxthing-sleepd                  RUNNING   pid 304, uptime 1:00:00\n",
              "ctp-sleepd                       RUNNING   pid 299, uptime 1:00:00\n")
    rc, text = run_doctor(ctx)
    print(text)
    assert rc == 1
    assert "[WARN] Old carthing-player.service still installed" in text
    assert "[FAIL] The server doesn't see the Car Thing as connected" in text
    assert "[WARN] No screen connected" in text
    assert "[FAIL] Loader page not installed" in text
    assert "[FAIL] Sleep daemon tuxthing-sleepd is not installed" in text
    assert "[WARN] Old ctp-sleepd still installed on the device" in text
    assert "[WARN] Stock daemons running: superbird" in text
    assert "problem(s)" in text
    assert not _legacy_removed(ctx)


def _legacy_removed(ctx) -> bool:
    return not (ctx.user_unit_dir / st.LEGACY_UNIT).is_symlink()


def test_doctor_no_permissions_and_service_down(env) -> None:
    sysm, ctx, installs, tmp = env
    ctx.user_unit_dir.mkdir(parents=True)
    (ctx.user_unit_dir / st.UNIT).symlink_to(ctx.repo / "systemd" / st.UNIT)
    sysm.adb_frames = [[NOPERM_LINE]]
    ctx.port_in_use = lambda p: True
    rc, text = run_doctor(ctx)
    print(text)
    assert rc == 1
    assert "[FAIL] tuxthing.service is inactive" in text
    assert "[FAIL] Port 8780 is taken but tuxthing isn't answering there" in text
    assert f"[FAIL] adb has no permission for {SERIAL}" in text


def test_doctor_service_not_installed(env) -> None:
    sysm, ctx, installs, tmp = env
    rc, text = run_doctor(ctx)
    assert rc == 1
    assert "[FAIL] tuxthing.service is not installed" in text
    assert "[FAIL] Nothing listening on http://127.0.0.1:8780" in text


def test_parse_supervisor_status() -> None:
    assert st._parse_supervisor_status(SUPERVISOR_OK)["superbird"] == "STOPPED"
    assert st._parse_supervisor_status("unix:///var/run/supervisor.sock no such file") == {}


# ------------------------------------------------------------- PKGBUILD lint

PKG = Path(__file__).resolve().parent.parent / "packaging"


def test_packaging_files_consistent() -> None:
    pkgbuild = (PKG / "arch" / "PKGBUILD").read_text()
    for needle in ("pkgname=tuxthing", "arch=('any')", "python-aiohttp", "python-dbus-next",
                   "android-tools", "pipewire-pulse", "wireplumber", "nvidia-utils",
                   "python-build", "python-installer", "python-setuptools",
                   "install=tuxthing.install"):
        assert needle in pkgbuild, needle
    unit = (PKG / "arch" / "tuxthing.service").read_text()
    assert "ExecStart=/usr/bin/tuxthing serve" in unit
    assert "Restart=on-failure" in unit and "TimeoutStopSec=5" in unit
    rules = (PKG / "arch" / "60-tuxthing.rules").read_text()
    repo_rules = (PKG.parent / "udev" / "60-superbird.rules").read_text()
    assert rules == repo_rules
    assert st.find_udev_rule((PKG / "arch",)) == PKG / "arch" / "60-tuxthing.rules"
    desktop = (PKG / "tuxthing-settings.desktop").read_text()
    assert "xdg-open http://127.0.0.1:8780/settings" in desktop
    assert "tuxthing setup" in (PKG / "arch" / "tuxthing.install").read_text()


def test_pkgbuild_namcap_if_available() -> None:
    import shutil
    import subprocess

    if not shutil.which("namcap"):
        pytest.skip("namcap not installed")
    r = subprocess.run(["namcap", str(PKG / "arch" / "PKGBUILD")], capture_output=True, text=True)
    assert "E:" not in r.stdout, r.stdout


def test_pkgbuild_bash_syntax() -> None:
    import subprocess

    subprocess.run(["bash", "-n", str(PKG / "arch" / "PKGBUILD")], check=True)
    subprocess.run(["bash", "-n", str(PKG / "arch" / "tuxthing.install")], check=True)


def test_doctor_no_device_even_after_other_failures(env) -> None:
    sysm, ctx, installs, tmp = env
    sysm.adb_frames = [[]]
    rc, text = run_doctor(ctx)                 # service also missing -> earlier failures
    assert rc == 1
    assert "[FAIL] No Car Thing connected" in text


# ------------------------------------------------------- v8: stock firmware is back

SUPERVISOR_STOCK = """\
backlight                        RUNNING   pid 301, uptime 0:01:00
bluetoothd                       RUNNING   pid 305, uptime 0:01:00
chromium                         RUNNING   pid 302, uptime 0:01:00
earlyoom                         RUNNING   pid 303, uptime 0:01:00
superbird                        RUNNING   pid 306, uptime 0:01:00
swupdate                         RUNNING   pid 307, uptime 0:01:00
"""


def test_doctor_stock_firmware_back_with_slot(env) -> None:
    sysm, ctx, installs, tmp = env
    _healthy(sysm, ctx)
    sysm.loader_installed = False
    sysm.supervisor = SUPERVISOR_STOCK
    sysm.cmdline = "console=ttyS0 androidboot.slot_suffix=_b rootwait\n"
    rc, text = run_doctor(ctx)
    print(text)
    assert rc == 1
    assert "[FAIL] The Car Thing is running its stock Spotify software again (system slot _b)" in text
    assert "switch to its other system slot" in text
    assert "tuxthing setup --device-only or Settings → System → Reinstall loader" in text
    # one explanation instead of three separate complaints
    assert "Loader page not installed" not in text
    assert "Sleep daemon tuxthing-sleepd is not installed" not in text
    assert "Stock daemons running" not in text
    assert installs == []                       # still read-only


@pytest.mark.parametrize("cmdline", ["console=ttyS0 rootwait", "androidboot.slot_suffix=_c",
                                     "androidboot.slot_suffix=_b$(reboot)", ""])
def test_doctor_stock_firmware_back_without_valid_slot(env, cmdline) -> None:
    sysm, ctx, installs, tmp = env
    _healthy(sysm, ctx)
    sysm.loader_installed = False
    sysm.supervisor = SUPERVISOR_STOCK
    sysm.cmdline = cmdline
    rc, text = run_doctor(ctx)
    assert "[FAIL] The Car Thing is running its stock Spotify software again\n" in text
    assert "system slot" not in text.split("software again", 1)[1].splitlines()[0]


def test_parse_slot() -> None:
    assert st.parse_slot("a=1 androidboot.slot_suffix=_a b=2") == "_a"
    assert st.parse_slot("androidboot.slot_suffix=_b") == "_b"
    assert st.parse_slot("androidboot.slot_suffix=_bb") is None
    assert st.parse_slot("xandroidboot.slot_suffix=_a") is None
    assert st.parse_slot("") is None


def test_doctor_loader_missing_but_not_stock(env) -> None:
    """Loader gone but the sleep daemon is there: the generic message, not 'stock is back'."""
    sysm, ctx, installs, tmp = env
    _healthy(sysm, ctx)
    sysm.loader_installed = False
    rc, text = run_doctor(ctx)
    assert "[FAIL] Loader page not installed" in text
    assert "stock Spotify software" not in text


def test_setup_records_the_device(env, monkeypatch, tmp_path) -> None:
    state = tmp_path / "xdg-state"
    monkeypatch.setenv("XDG_STATE_HOME", str(state))
    sysm, ctx, installs, tmp = env
    assert run_setup(ctx, device_only=True)[0] in (0, 1)
    assert installs
    assert dev.known_devices() == [SERIAL]
    assert (state / "tuxthing" / "devices.json").is_file()


def test_setup_failed_install_does_not_record(env) -> None:
    sysm, ctx, installs, tmp = env

    async def boom(port, sleep_after_s, wake_for_s):
        raise RuntimeError("adb push failed")

    ctx.install = boom
    rc, text = run_setup(ctx, device_only=True)
    assert rc == 1
    assert dev.known_devices() == []
