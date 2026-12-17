import sys
import tomllib
import types
from pathlib import Path

import pytest

import tuxthing
from tuxthing import __main__ as cli


def test_version(capsys):
    with pytest.raises(SystemExit) as e:
        cli.main(["--version"])
    assert e.value.code == 0
    assert capsys.readouterr().out.strip() == f"tuxthing {tuxthing.__version__}"
    metadata = Path(__file__).resolve().parents[1] / "pyproject.toml"
    assert tuxthing.__version__ == tomllib.loads(metadata.read_text())["project"]["version"]


def test_flag_validation():
    with pytest.raises(SystemExit):
        cli.main(["doctor", "--device-only"])
    with pytest.raises(SystemExit):
        cli.main(["setup", "--no-device"])
    with pytest.raises(SystemExit):
        cli.main(["bogus"])


def _fake_module(monkeypatch, name, **funcs):
    mod = types.ModuleType(f"tuxthing.{name}")
    for k, v in funcs.items():
        setattr(mod, k, v)
    monkeypatch.setitem(sys.modules, f"tuxthing.{name}", mod)
    monkeypatch.setattr(tuxthing, name, mod, raising=False)
    return mod


def test_setup_and_doctor_dispatch(monkeypatch):
    seen = {}

    def run_setup(port, device_only=False, no_wait=False):  # sync variant
        seen["setup"] = (port, device_only, no_wait)
        return 0

    async def run_doctor(port=8780):  # async variant
        seen["doctor"] = port
        return 3

    _fake_module(monkeypatch, "setup", run_setup=run_setup, run_doctor=run_doctor)
    assert cli.main(["setup", "--device-only", "--no-wait", "--port", "8781"]) == 0
    assert seen["setup"] == (8781, True, True)
    assert cli.main(["doctor"]) == 3
    assert seen["doctor"] == 8780


def test_setup_missing_is_clear_error(monkeypatch, capsys):
    _fake_module(monkeypatch, "setup")  # module without run_setup
    assert cli.main(["setup"]) == 2
    assert "setup.run_setup is not available" in capsys.readouterr().err


def test_device_commands_dispatch(monkeypatch, tmp_path):
    monkeypatch.setenv("TUXTHING_CONFIG_DIR", str(tmp_path))
    (tmp_path / "config.toml").write_text("[device]\nsleep_after_min = 5\nwake_for_s = 12\n")
    calls = []

    async def uninstall_device():
        calls.append("uninstall")

    async def install_sleepd(port, sleep_after_s=1800, wake_for_s=30):
        calls.append(("sleepd", port, sleep_after_s, wake_for_s))

    async def install_loader(port):  # doesn't take the sleep kwargs
        calls.append(("loader", port))
        raise RuntimeError("no device")

    _fake_module(monkeypatch, "device", uninstall_device=uninstall_device,
                 install_sleepd=install_sleepd, install_loader=install_loader)
    assert cli.main(["uninstall-device"]) == 0
    assert cli.main(["install-sleepd", "--port", "8781"]) == 0
    assert cli.main(["install-loader"]) == 1
    assert calls == ["uninstall", ("sleepd", 8781, 300, 12), ("loader", 8780)]
