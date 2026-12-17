import asyncio
import os
import re
import time

import pytest

from tuxthing import config
from tuxthing.macros import DEFAULT_FILE, Macros, parse_macros


class Reports:
    def __init__(self):
        self.msgs = []

    async def __call__(self, msg):
        self.msgs.append(msg)

    async def wait(self, n, timeout=3.0):
        end = time.monotonic() + timeout
        while len(self.msgs) < n and time.monotonic() < end:
            await asyncio.sleep(0.01)
        return self.msgs


def write(path, text):
    path.write_text(text)
    # make sure the mtime differs even on coarse filesystems
    st = path.stat()
    os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000))


@pytest.fixture
def mpath(tmp_path):
    return tmp_path / "cfg" / "macros.toml"


def test_default_file_created_and_never_overwritten(mpath):
    m = Macros(path=mpath)
    m.ensure_file()
    assert mpath.read_text() == DEFAULT_FILE
    assert m.get(1) is None  # examples are commented out
    mpath.write_text('[macros.1]\ncommand = "true"\n')
    m.ensure_file()
    assert "true" in mpath.read_text()


def test_default_file_is_valid_toml_when_uncommented():
    example = re.compile(r"^# (\[|\w+ = )")
    text = "\n".join(l[2:] if example.match(l) else l for l in DEFAULT_FILE.splitlines())
    macros = parse_macros(text)
    assert macros[1].label == "Open Discord" and macros[1].command == "discord"
    assert set(macros) == {1, 3, 4}


def test_config_dir_env_override(monkeypatch, tmp_path):
    monkeypatch.setenv("TUXTHING_CONFIG_DIR", str(tmp_path))
    assert config.macros_path() == tmp_path / "macros.toml"
    assert Macros().path == tmp_path / "macros.toml"


def test_parse_skips_bad_entries():
    m = parse_macros(
        '[macros.1]\nlabel = "A"\ncommand = "a"\n'
        '[macros.x]\ncommand = "b"\n'
        '[macros.3]\nlabel = "no command"\n'
        '[macros.4]\ncommand = "c"\n'
    )
    assert set(m) == {1, 4}
    assert m[4].label == "Macro 4"


def test_reload_on_mtime_change_and_bad_toml_keeps_previous(mpath):
    mpath.parent.mkdir(parents=True)
    write(mpath, '[macros.1]\nlabel = "One"\ncommand = "true"\n')
    m = Macros(path=mpath)
    assert m.get(1).label == "One"
    write(mpath, '[macros.1]\nlabel = "Uno"\ncommand = "true"\n')
    assert m.get(1).label == "Uno"
    write(mpath, "[macros.1\nbroken")
    assert m.get(1).label == "Uno"
    mpath.unlink()
    assert m.get(1) is None


async def test_unconfigured_slot_toast(mpath):
    m = Macros(path=mpath)
    m.ensure_file()
    r = Reports()
    assert await m.run(3, r) is False
    assert r.msgs == [{"type": "toast", "text": "Macro 3 not set"}]


async def test_success_reports_started_only(mpath, tmp_path):
    mpath.parent.mkdir(parents=True)
    marker = tmp_path / "ran"
    write(mpath, f'[macros.1]\nlabel = "Touch"\ncommand = "pwd > {marker}"\n')
    m = Macros(path=mpath, fail_window=1.0, poll_interval=0.02, cwd=str(tmp_path))
    r = Reports()
    assert await m.run(1, r) is True
    await asyncio.sleep(0.3)
    assert r.msgs == [{"type": "macro_result", "slot": 1, "label": "Touch", "phase": "started"}]
    assert marker.read_text().strip() == str(tmp_path)  # cwd honoured


async def test_failure_within_window(mpath):
    mpath.parent.mkdir(parents=True)
    write(mpath, '[macros.4]\nlabel = "Nope"\ncommand = "sleep 0.2; exit 3"\n')
    m = Macros(path=mpath, fail_window=2.0, poll_interval=0.02)
    r = Reports()
    await m.run(4, r)
    msgs = await r.wait(2)
    assert msgs == [
        {"type": "macro_result", "slot": 4, "label": "Nope", "phase": "started"},
        {"type": "macro_result", "slot": 4, "label": "Nope", "phase": "failed", "code": 3},
    ]


async def test_false_and_missing_command_fail(mpath):
    mpath.parent.mkdir(parents=True)
    write(mpath, '[macros.1]\ncommand = "false"\n[macros.3]\ncommand = "definitely-not-a-command-xyz"\n')
    m = Macros(path=mpath, fail_window=2.0, poll_interval=0.02)
    r = Reports()
    await m.run(1, r)
    await m.run(3, r)
    msgs = await r.wait(4)
    failed = {x["slot"]: x["code"] for x in msgs if x["phase"] == "failed"}
    assert failed == {1: 1, 3: 127}


async def test_failure_after_window_not_reported(mpath):
    mpath.parent.mkdir(parents=True)
    write(mpath, '[macros.1]\ncommand = "sleep 0.3; false"\n')
    m = Macros(path=mpath, fail_window=0.1, poll_interval=0.02)
    r = Reports()
    await m.run(1, r)
    await asyncio.sleep(0.6)
    assert [x["phase"] for x in r.msgs] == ["started"]


async def test_detached_own_session(mpath, tmp_path):
    mpath.parent.mkdir(parents=True)
    out = tmp_path / "ids"
    write(mpath, f'[macros.1]\ncommand = "echo $$ $(ps -o sid= -p $$) > {out}"\n')
    m = Macros(path=mpath, fail_window=1.0, poll_interval=0.02)
    await m.run(1, Reports())
    for _ in range(100):
        if out.exists() and out.read_text().strip():
            break
        await asyncio.sleep(0.02)
    pid, sid = out.read_text().split()
    assert pid == sid  # session leader -> not in the service's process group
    assert int(sid) != os.getsid(0)
    await m.stop()
