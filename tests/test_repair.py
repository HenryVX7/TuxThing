"""v8: automatic repair after the Car Thing comes back on stock firmware (slot switch)."""

from __future__ import annotations

import asyncio
import json
import logging
from pathlib import Path

import pytest

from tuxthing import device as dev
from tuxthing.server import Hub
from tuxthing.settings import Settings
from tuxthing.volume import Volume

from test_device import PORT, SERIAL, FakeAdb, assert_no_list, make
from test_server import FakeMpris
from test_volume import FakeWpctl

OTHER = "SB0000000002"


class RepairModule:
    """tuxthing.device stand-in: fake install_loader, real set-up record."""

    is_known_device = staticmethod(dev.is_known_device)
    remember_device = staticmethod(dev.remember_device)

    def __init__(self, fake: FakeAdb) -> None:
        self.fake = fake
        self.installs: list[tuple] = []
        self.fail: Exception | None = None

    async def install_loader(self, port, sleep_after_s=1800, wake_for_s=30, serial=None):
        self.installs.append((port, sleep_after_s, wake_for_s, serial))
        if self.fail is not None:
            raise self.fail
        d = self.fake.devices[serial]
        d["loader"] = d["sleepd"] = True


def make_hub(fake: FakeAdb, settings: Settings | None = None):
    m = make(fake)
    mod = RepairModule(fake)
    hub = Hub(FakeMpris(), Volume(runner=FakeWpctl(0.4)), device=m, device_module=mod,
              settings=settings or Settings(data={"device": {"sleep_after_min": 10,
                                                             "wake_for_s": 20}}),
              port=PORT)
    return hub, m, mod


async def settle(hub: Hub) -> list:
    """Wait for the spawned attach checks; return their results."""
    results, seen = [], set()
    while pending := [t for t in hub._tasks if t not in seen]:
        seen.update(pending)
        results += await asyncio.gather(*pending, return_exceptions=True)
    return results


def stock(fake: FakeAdb, serial: str = SERIAL) -> None:
    fake.devices[serial].update(loader=False, sleepd=False)


# ------------------------------------------------------------------ record

def test_state_file_honours_xdg_state_home(tmp_path, monkeypatch) -> None:
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "st"))
    assert dev.known_devices_path() == tmp_path / "st" / "tuxthing" / "devices.json"
    assert dev.known_devices() == []
    assert dev.remember_device(SERIAL) and dev.remember_device(SERIAL)
    assert dev.remember_device(OTHER)
    data = json.loads((tmp_path / "st" / "tuxthing" / "devices.json").read_text())
    assert data["serials"] == [SERIAL, OTHER]
    assert dev.is_known_device(OTHER) and not dev.is_known_device("NOPE")
    dev.forget_device(SERIAL)
    assert dev.known_devices() == [OTHER]


def test_state_dir_default_is_local_state(tmp_path, monkeypatch) -> None:
    monkeypatch.delenv("XDG_STATE_HOME", raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    assert dev.known_devices_path() == tmp_path / ".local" / "state" / "tuxthing" / "devices.json"


def test_state_file_garbage_is_empty(tmp_path, monkeypatch) -> None:
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path))
    p = dev.known_devices_path()
    p.parent.mkdir(parents=True)
    p.write_text("{not json")
    assert dev.known_devices() == []
    p.write_text('{"serials": [1, "", "SBX"]}')
    assert dev.known_devices() == ["SBX"]


def test_parse_probe() -> None:
    assert dev.parse_probe("loader=1\nsleepd=0\n") == {"loader": True, "sleepd": False}
    assert dev.parse_probe("loader=0\r\nsleepd=1\r\n") == {"loader": False, "sleepd": True}
    assert dev.parse_probe("loader=1\n") is None
    assert dev.parse_probe("") is None
    assert "remount" not in dev.PROBE_CMD and dev.SLEEPD_CONF_REMOTE in dev.PROBE_CMD


async def test_install_loader_records_and_uninstall_forgets(tmp_path) -> None:
    from test_device import _loader

    fake = FakeAdb()
    fake.add(SERIAL)
    src = _loader(tmp_path)
    await dev.install_loader(PORT, runner=fake, loader_dir=src)
    assert dev.known_devices() == [SERIAL]
    await dev.uninstall_device(runner=fake)
    assert dev.known_devices() == []
    assert_no_list(fake)


# ------------------------------------------------------------- on_attach hook

async def test_on_attach_once_per_attach_after_reverse() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    m = make(fake)
    seen = []
    m.on_attach = lambda s: seen.append((s, fake.reverse_applies()))
    await m.poll_once()
    await m.poll_once()
    assert seen == [(SERIAL, 1)]                 # after the reverse rule, once
    saved = fake.unplug(SERIAL)
    await m.poll_once()
    fake.replug(SERIAL, saved)
    await m.poll_once()
    assert [s for s, _ in seen] == [SERIAL, SERIAL]
    fake.restart_server(announce=True)          # adb restart: not a new attach
    await m.poll_once()
    assert len(seen) == 2


async def test_on_attach_waits_for_reverse() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    fake.reverse_fail = True
    m = make(fake)
    seen = []
    m.on_attach = seen.append
    await m.poll_once()
    assert seen == []
    fake.reverse_fail = False
    await m.poll_once()
    await m.poll_once()
    assert seen == [SERIAL]


# -------------------------------------------------------------------- repair

async def test_repairs_recorded_device_with_loader_missing(caplog) -> None:
    caplog.set_level(logging.INFO)
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    dev.remember_device(SERIAL)
    hub, m, mod = make_hub(fake)
    await m.poll_once()
    assert await settle(hub) == ["repaired"]
    assert mod.installs == [(PORT, 600, 20, SERIAL)]
    assert fake.probes == 1
    assert "Car Thing was back on its stock software (it may have switched system slots); " \
           "TuxThing reinstalled it" in caplog.text
    # the probe is one read-only shell call, never a remount
    shells = [c for c in fake.shell_calls() if "cat" not in c[-1]]
    assert shells == [["adb", "-s", SERIAL, "shell", dev.PROBE_CMD]]
    assert_no_list(fake)


async def test_no_repair_for_unknown_device(caplog) -> None:
    caplog.set_level(logging.INFO)
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    dev.remember_device(OTHER)
    hub, m, mod = make_hub(fake)
    await m.poll_once()
    assert await settle(hub) == ["not-set-up"]
    assert mod.installs == []
    assert dev.known_devices() == [OTHER]


async def test_records_device_when_loader_found() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)                            # loader + sleepd present
    hub, m, mod = make_hub(fake)
    await m.poll_once()
    assert await settle(hub) == ["ok"]
    assert dev.known_devices() == [SERIAL]
    assert mod.installs == []


async def test_loader_without_sleepd_is_not_recorded() -> None:
    """After `tuxthing uninstall-device` the loader stays but the sleep daemon is gone."""
    fake = FakeAdb()
    fake.add(SERIAL)
    fake.devices[SERIAL]["sleepd"] = False
    hub, m, mod = make_hub(fake)
    await m.poll_once()
    assert await settle(hub) == ["ok"]
    assert dev.known_devices() == []


async def test_failed_repair_not_retried_in_same_attach(caplog) -> None:
    caplog.set_level(logging.INFO)
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    dev.remember_device(SERIAL)
    hub, m, mod = make_hub(fake)
    mod.fail = RuntimeError("adb push failed (secret detail)")
    await m.poll_once()
    assert await settle(hub) == ["failed"]
    for _ in range(3):
        await m.poll_once()
    assert await settle(hub) == []
    assert len(mod.installs) == 1 and fake.probes == 1
    assert "failed (RuntimeError)" in caplog.text
    # next attach: tries again (and succeeds)
    mod.fail = None
    saved = fake.unplug(SERIAL)
    await m.poll_once()
    fake.replug(SERIAL, saved)
    await m.poll_once()
    assert await settle(hub) == ["repaired"]
    assert len(mod.installs) == 2


async def test_auto_repair_false_does_nothing() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    dev.remember_device(SERIAL)
    settings = Settings(data={"device": {"auto_repair": False}})
    hub, m, mod = make_hub(fake, settings)
    await m.poll_once()
    assert await settle(hub) == ["off"]
    assert mod.installs == [] and fake.probes == 0


async def test_unreadable_probe_does_nothing() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    fake.probe_fail = True
    dev.remember_device(SERIAL)
    hub, m, mod = make_hub(fake)
    await m.poll_once()
    assert await settle(hub) == ["unknown"]
    assert mod.installs == []


async def test_repair_holds_device_lock() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    stock(fake)
    dev.remember_device(SERIAL)
    hub, m, mod = make_hub(fake)
    held = []
    orig = mod.install_loader

    async def install(port, sleep_after_s=1800, wake_for_s=30, serial=None):
        held.append(hub.device_lock.locked())
        await orig(port, sleep_after_s, wake_for_s, serial)

    mod.install_loader = install
    await hub.device_lock.acquire()
    await m.poll_once()
    await asyncio.sleep(0.01)
    assert fake.probes == 0                     # waits for e.g. a Settings reinstall
    hub.device_lock.release()
    assert await settle(hub) == ["repaired"]
    assert held == [True]


async def test_auto_repair_toggle_does_not_push_sleepd() -> None:
    fake = FakeAdb()
    fake.add(SERIAL)
    hub, m, mod = make_hub(fake)
    hub.sleepd_debounce = 0.01
    hub.settings.update({"device": {"auto_repair": False}})
    assert hub._sleepd_timer is None
    hub.settings.update({"device": {"wake_for_s": 40}})
    assert hub._sleepd_timer is not None
    hub._sleepd_timer.cancel()


def test_auto_repair_setting_schema() -> None:
    from tuxthing.settings import COMMENTS, SCHEMA, defaults, dumps, validate

    assert defaults()["device"]["auto_repair"] is True
    assert SCHEMA[("device", "auto_repair")] == ("bool",)
    assert ("device", "auto_repair") in COMMENTS
    assert "auto_repair = true" in dumps(defaults())
    cfg, warnings = validate({"device": {"auto_repair": "false"}})
    assert cfg["device"]["auto_repair"] is False and warnings == []
