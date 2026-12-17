import asyncio
from pathlib import Path

import pytest

from tuxthing.stats import (
    NvidiaSmi,
    Stats,
    cpu_load,
    find_hwmon,
    parse_cpu_times,
    parse_meminfo,
    parse_nvidia_line,
)

STAT1 = "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 1 2 3 4\n"
STAT2 = "cpu  150 0 150 900 0 0 0 0 0 0\n"  # +100 busy, +100 idle -> 50 %
MEMINFO = "MemTotal:       131797572 kB\nMemFree:        121037768 kB\nMemAvailable:   125850480 kB\n"


class FakeNvProc:
    """Long-running fake nvidia-smi: emits a line every `period` until killed."""

    instances = []

    def __init__(self, lines, period=0.02):
        self.stdout = asyncio.StreamReader()
        self.returncode = None
        self.killed = False
        self._done = asyncio.Event()
        self._feeder = asyncio.ensure_future(self._feed(lines, period))
        FakeNvProc.instances.append(self)

    async def _feed(self, lines, period):
        while self.returncode is None:
            for line in lines:
                self.stdout.feed_data(line.encode() + b"\n")
                await asyncio.sleep(period)

    def kill(self):
        if self.returncode is None:
            self.killed = True
            self.returncode = -9
            self._feeder.cancel()
            self.stdout.feed_eof()
            self._done.set()

    async def wait(self):
        await self._done.wait()
        return self.returncode


def nv_spawner(lines=("31, 62.50, 1351, 8192",)):
    async def spawn():
        return FakeNvProc(list(lines))

    return spawn


@pytest.fixture
def fake_sys(tmp_path):
    proc = tmp_path / "proc"
    proc.mkdir()
    (proc / "stat").write_text(STAT1)
    (proc / "meminfo").write_text(MEMINFO)
    hw = tmp_path / "hwmon"
    for i, name in enumerate(["nvme", "k10temp", "asus"]):
        d = hw / f"hwmon{i}"
        d.mkdir(parents=True)
        (d / "name").write_text(name + "\n")
        (d / "temp1_input").write_text(f"{40000 + i * 1000 + 125}\n")
    return proc, hw


def test_parsers():
    a, b = parse_cpu_times(STAT1), parse_cpu_times(STAT2)
    assert a == (800, 1000)
    assert cpu_load(a, b) == 50.0
    assert cpu_load(None, b) is None
    assert cpu_load(b, b) is None
    assert parse_meminfo(MEMINFO) == {"usedMb": (131797572 - 125850480) // 1024, "totalMb": 131797572 // 1024}
    assert parse_meminfo("MemTotal: 1 kB\n") is None
    assert parse_nvidia_line("31, 62.50, 1351, 8192") == {"load": 31, "temp": 62, "vramUsedMb": 1351, "vramTotalMb": 8192}
    assert parse_nvidia_line("[N/A], 45, 100, 8192")["load"] is None
    assert parse_nvidia_line("garbage") is None


def test_find_hwmon_by_name(fake_sys):
    _, hw = fake_sys
    assert find_hwmon("k10temp", hw) == hw / "hwmon1"
    assert find_hwmon("coretemp", hw) is None
    assert find_hwmon("k10temp", hw / "missing") is None


async def test_sample_shape(fake_sys):
    proc, hw = fake_sys
    st = Stats(proc_root=proc, hwmon_root=hw, nvidia=NvidiaSmi(spawn=nv_spawner()), clock=lambda: 123)
    st.start()
    try:
        (proc / "stat").write_text(STAT2)
        await asyncio.sleep(0.1)
        s = st.sample()
        assert s == {
            "type": "stats",
            "t": 123,
            "cpu": {"load": 50.0, "temp": 41.1},
            "gpu": {"load": 31, "temp": 62, "vramUsedMb": 1351, "vramTotalMb": 8192},
            "ram": {"usedMb": 5807, "totalMb": 128708},
        }
    finally:
        await st.stop()


async def test_graceful_nulls(tmp_path):
    async def missing():
        raise FileNotFoundError("nvidia-smi")

    st = Stats(proc_root=tmp_path / "nope", hwmon_root=tmp_path / "nohw", nvidia=NvidiaSmi(spawn=missing))
    st.start()
    await asyncio.sleep(0.02)
    s = st.sample()
    assert s["cpu"] == {"load": None, "temp": None}
    assert s["gpu"] is None and s["ram"] is None
    await st.stop()


async def test_nvidia_started_and_killed():
    FakeNvProc.instances.clear()
    nv = NvidiaSmi(spawn=nv_spawner())
    nv.start()
    nv.start()  # idempotent
    await asyncio.sleep(0.08)
    assert len(FakeNvProc.instances) == 1
    assert nv.sample()["load"] == 31
    await nv.stop()
    assert FakeNvProc.instances[0].killed
    assert nv.sample() is None
    assert not nv.running


async def test_nvidia_restarts_after_exit():
    FakeNvProc.instances.clear()
    nv = NvidiaSmi(spawn=nv_spawner(), retry_s=0.05)
    nv.start()
    await asyncio.sleep(0.05)
    FakeNvProc.instances[0].kill()  # process dies on its own
    await asyncio.sleep(0.2)
    assert len(FakeNvProc.instances) >= 2
    await nv.stop()
    assert all(p.returncode is not None for p in FakeNvProc.instances)


async def test_cpu_temp_missing_k10temp(tmp_path, fake_sys):
    proc, _ = fake_sys
    hw = tmp_path / "hw2"
    (hw / "hwmon0").mkdir(parents=True)
    (hw / "hwmon0" / "name").write_text("coretemp\n")

    async def missing():
        raise FileNotFoundError

    st = Stats(proc_root=proc, hwmon_root=hw, nvidia=NvidiaSmi(spawn=missing))
    assert st.sample()["cpu"]["temp"] is None
