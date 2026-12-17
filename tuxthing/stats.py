"""PC stats (CPU load/temp, RAM, NVIDIA GPU) sampled only while someone watches.

Paths and the nvidia-smi spawner are injectable for tests.
"""

from __future__ import annotations

import asyncio
import logging
import time
from pathlib import Path
from typing import Awaitable, Callable

log = logging.getLogger(__name__)

NVIDIA_ARGV = [
    "nvidia-smi",
    "--query-gpu=utilization.gpu,temperature.gpu,memory.used,memory.total",
    "--format=csv,noheader,nounits",
    "-lms",
    "1000",
]
GPU_STALE_S = 3.5
NVIDIA_RETRY_S = 30.0

Spawner = Callable[[], Awaitable[asyncio.subprocess.Process]]


# ------------------------------------------------------------------ parsers
def parse_cpu_times(stat_text: str) -> tuple[int, int] | None:
    """(idle, total) jiffies from the aggregate `cpu` line of /proc/stat."""
    for line in stat_text.splitlines():
        if line.startswith("cpu "):
            vals = [int(x) for x in line.split()[1:]]
            if len(vals) < 4:
                return None
            # user nice system idle iowait irq softirq steal [guest guest_nice]
            # guest time is already included in user/nice.
            vals = vals[:8]
            idle = vals[3] + (vals[4] if len(vals) > 4 else 0)
            return idle, sum(vals)
    return None


def cpu_load(prev: tuple[int, int] | None, cur: tuple[int, int] | None) -> float | None:
    if prev is None or cur is None:
        return None
    didle, dtotal = cur[0] - prev[0], cur[1] - prev[1]
    if dtotal <= 0:
        return None
    return round(max(0.0, min(100.0, 100.0 * (dtotal - didle) / dtotal)), 1)


def parse_meminfo(text: str) -> dict | None:
    vals = {}
    for line in text.splitlines():
        key, _, rest = line.partition(":")
        if key in ("MemTotal", "MemAvailable"):
            try:
                vals[key] = int(rest.split()[0])  # kB
            except (IndexError, ValueError):
                pass
    if "MemTotal" not in vals or "MemAvailable" not in vals:
        return None
    return {
        "usedMb": int((vals["MemTotal"] - vals["MemAvailable"]) // 1024),
        "totalMb": int(vals["MemTotal"] // 1024),
    }


def _num(s: str) -> float | None:
    try:
        return float(s.strip())
    except ValueError:
        return None  # "[N/A]", "[Not Supported]"


def parse_nvidia_line(line: str) -> dict | None:
    """`12, 48.50, 1534, 8192` -> gpu dict (first GPU only). None if unparsable."""
    parts = line.strip().split(",")
    if len(parts) < 4:
        return None
    load, temp, used, total = (_num(p) for p in parts[:4])
    if load is None and temp is None and used is None:
        return None
    rnd = lambda v: None if v is None else int(round(v))  # noqa: E731
    return {"load": rnd(load), "temp": rnd(temp), "vramUsedMb": rnd(used), "vramTotalMb": rnd(total)}


def find_hwmon(name: str, root: Path) -> Path | None:
    try:
        dirs = sorted(root.iterdir())
    except OSError:
        return None
    for d in dirs:
        try:
            if (d / "name").read_text().strip() == name:
                return d
        except OSError:
            continue
    return None


def read_temp_c(path: Path | None) -> float | None:
    if path is None:
        return None
    try:
        return round(int(path.read_text().strip()) / 1000.0, 1)
    except (OSError, ValueError):
        return None


# ------------------------------------------------------------- nvidia-smi
async def _spawn_nvidia() -> asyncio.subprocess.Process:
    return await asyncio.create_subprocess_exec(
        *NVIDIA_ARGV,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )


class NvidiaSmi:
    """Long-running `nvidia-smi -lms 1000`; keeps the latest sample."""

    def __init__(self, spawn: Spawner = _spawn_nvidia, retry_s: float = NVIDIA_RETRY_S) -> None:
        self._spawn = spawn
        self.retry_s = retry_s
        self.latest: dict | None = None
        self.latest_at = 0.0
        self.proc: asyncio.subprocess.Process | None = None
        self._task: asyncio.Task | None = None

    @property
    def running(self) -> bool:
        return self._task is not None and not self._task.done()

    def start(self) -> None:
        if not self.running:
            self._task = asyncio.ensure_future(self._run())

    def sample(self) -> dict | None:
        if self.latest is None or time.monotonic() - self.latest_at > GPU_STALE_S:
            return None
        return dict(self.latest)

    async def _run(self) -> None:
        while True:
            try:
                self.proc = await self._spawn()
            except (OSError, ValueError) as e:
                log.info("nvidia-smi unavailable (%s); GPU stats disabled for %.0f s", e, self.retry_s)
                self.proc = None
                await asyncio.sleep(self.retry_s)
                continue
            try:
                assert self.proc.stdout is not None
                while True:
                    line = await self.proc.stdout.readline()
                    if not line:
                        break
                    gpu = parse_nvidia_line(line.decode(errors="replace"))
                    if gpu is not None:
                        self.latest, self.latest_at = gpu, time.monotonic()
                rc = await self.proc.wait()
                log.warning("nvidia-smi exited (rc=%s); retrying in %.0f s", rc, min(self.retry_s, 5))
            finally:
                await self._kill()
            await asyncio.sleep(min(self.retry_s, 5))

    async def _kill(self) -> None:
        proc, self.proc = self.proc, None
        if proc is not None and proc.returncode is None:
            try:
                proc.kill()
            except ProcessLookupError:
                pass
            try:
                await asyncio.wait_for(proc.wait(), 2)
            except (asyncio.TimeoutError, Exception):
                pass

    async def stop(self) -> None:
        task, self._task = self._task, None
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        await self._kill()  # in case cancellation landed before the finally
        self.latest = None


# ------------------------------------------------------------------ sampler
class Stats:
    def __init__(
        self,
        proc_root: Path = Path("/proc"),
        hwmon_root: Path = Path("/sys/class/hwmon"),
        nvidia: NvidiaSmi | None = None,
        clock: Callable[[], int] | None = None,
    ) -> None:
        self.proc_root = Path(proc_root)
        self.hwmon_root = Path(hwmon_root)
        self.nvidia = nvidia if nvidia is not None else NvidiaSmi()
        self._clock = clock or (lambda: int(time.time() * 1000))
        self._prev_cpu: tuple[int, int] | None = None
        self._cpu_temp_path: Path | None = None
        self._hwmon_checked = False

    def _read(self, name: str) -> str:
        try:
            return (self.proc_root / name).read_text()
        except OSError:
            return ""

    def _cpu_temp(self) -> float | None:
        if not self._hwmon_checked or (self._cpu_temp_path is not None and not self._cpu_temp_path.exists()):
            self._hwmon_checked = True
            d = find_hwmon("k10temp", self.hwmon_root)
            self._cpu_temp_path = d / "temp1_input" if d is not None else None
        return read_temp_c(self._cpu_temp_path)

    def start(self) -> None:
        """Prime CPU deltas and start nvidia-smi."""
        self._prev_cpu = parse_cpu_times(self._read("stat"))
        self.nvidia.start()

    async def stop(self) -> None:
        self._prev_cpu = None
        await self.nvidia.stop()

    def sample(self) -> dict:
        cur = parse_cpu_times(self._read("stat"))
        load = cpu_load(self._prev_cpu, cur)
        if cur is not None:
            self._prev_cpu = cur
        return {
            "type": "stats",
            "t": self._clock(),
            "cpu": {"load": load, "temp": self._cpu_temp()},
            "gpu": self.nvidia.sample(),
            "ram": parse_meminfo(self._read("meminfo")),
        }
