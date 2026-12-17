"""Installed build version + upgrade detection.

The Arch package writes its full version (e.g. ``0.1.0.r3.g1a2b3c4-1``) to
``<data_dir>/VERSION``. A running service compares that file against what it started
with; when pacman upgrades the package the file changes and the service exits with
RESTART_EXIT_CODE so systemd (Restart=on-failure) starts the new version.
"""

from __future__ import annotations

import asyncio
import logging
from pathlib import Path
from typing import Callable

from . import __version__, config

log = logging.getLogger(__name__)

RESTART_EXIT_CODE = 75  # EX_TEMPFAIL: non-zero so Restart=on-failure restarts us
CHECK_INTERVAL_S = 10.0


def version_file(data_dir: Path | None = None) -> Path:
    return (data_dir or config.data_dir()) / "VERSION"


def read_build_version(data_dir: Path | None = None) -> str | None:
    try:
        text = version_file(data_dir).read_text().strip()
    except OSError:
        return None
    return text or None


def full_version(data_dir: Path | None = None) -> str:
    """Packaged build version if installed from the package, else the Python version."""
    return read_build_version(data_dir) or __version__


async def watch_for_upgrade(
    on_upgrade: Callable[[str, str], None],
    data_dir: Path | None = None,
    interval: float = CHECK_INTERVAL_S,
) -> None:
    """Call ``on_upgrade(old, new)`` once when the installed VERSION file changes.

    Does nothing (returns immediately) when there is no VERSION file, i.e. when running
    from a git checkout.
    """
    started = read_build_version(data_dir)
    if started is None:
        return
    while True:
        await asyncio.sleep(interval)
        now = read_build_version(data_dir)
        if now is not None and now != started:
            log.info("package upgraded (%s -> %s); restarting to load it", started, now)
            on_upgrade(started, now)
            return
