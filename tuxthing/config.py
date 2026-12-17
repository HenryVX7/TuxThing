"""Static constants and paths. User-tunable values live in settings.py (config.toml)."""

from __future__ import annotations

import os
from pathlib import Path

DEFAULT_PORT = 8780
BIND_HOST = "127.0.0.1"

VOLUME_STEP = 2  # percent per knob detent
SEEK_STEP_MS = 5000
LONG_PRESS_MS = 600
AUTO_CLOCK_MS = 30000
DIM_MS = 600000
SEEK_IDLE_MS = 5000

BROADCAST_DEBOUNCE_S = 0.05
PERIODIC_STATE_S = 5.0

ART_ALLOW_MAX = 50  # LRU of art URLs reported by players
ART_CACHE_MAX = 30  # LRU of fetched art bodies kept in memory

# --- v2 -------------------------------------------------------------------

MACRO_SLOTS = (1, 3, 4)
MACRO_FAIL_WINDOW_S = 10.0  # non-zero exit within this window -> "failed"
MACRO_RELOAD_S = 5.0

LYRICS_API = "https://lrclib.net/api"
LYRICS_TIMEOUT_S = 8.0
LYRICS_CACHE_MAX = 100
LYRICS_DEBOUNCE_S = 0.3
USER_AGENT = "tuxthing"

STATS_INTERVAL_S = 1.0
TOPICS = ("lyrics", "stats")


LEGACY_CONFIG_NAME = "carthing-player"  # pre-rename config dir, migrated once


def config_dir() -> Path:
    """~/.config/tuxthing (override with $TUXTHING_CONFIG_DIR).

    On first use, files from the pre-rename ~/.config/carthing-player are copied over
    (never overwriting anything that already exists in the new dir).
    """
    env = os.environ.get("TUXTHING_CONFIG_DIR")
    if env:
        return Path(env)
    base = Path(os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config"))
    new = base / "tuxthing"
    migrate_legacy_config(base / LEGACY_CONFIG_NAME, new)
    return new


def migrate_legacy_config(old: Path, new: Path) -> bool:
    """Copy files from the legacy config dir into ``new`` if ``new`` doesn't exist yet."""
    if new.exists() or not old.is_dir():
        return False
    import shutil

    try:
        shutil.copytree(old, new)
    except OSError:
        return False
    return True


def macros_path() -> Path:
    return config_dir() / "macros.toml"


def config_path() -> Path:
    return config_dir() / "config.toml"


PACKAGE_DIR = Path(__file__).resolve().parent
REPO_DIR = PACKAGE_DIR.parent
SYSTEM_DATA_DIR = Path("/usr/share/tuxthing")


def data_dir() -> Path:
    """Directory containing ``web/`` and ``device/``.

    Order: $TUXTHING_DATA_DIR, then the repo checkout (dev: <pkg>/../web/index.html
    exists), then /usr/share/tuxthing (package install).
    """
    env = os.environ.get("TUXTHING_DATA_DIR")
    if env:
        return Path(env)
    if (REPO_DIR / "web" / "index.html").is_file():
        return REPO_DIR
    return SYSTEM_DATA_DIR


def web_dir() -> Path:
    return data_dir() / "web"


def device_dir() -> Path:
    return data_dir() / "device"


def client_config() -> dict:
    """`hello.config` with built-in defaults (the live values come from Settings)."""
    return {
        "volumeStep": VOLUME_STEP,
        "seekStepMs": SEEK_STEP_MS,
        "longPressMs": LONG_PRESS_MS,
        "autoClockMs": AUTO_CLOCK_MS,
        "dimMs": DIM_MS,
        "seekIdleMs": SEEK_IDLE_MS,
        "pages": ["nowplaying", "lyrics", "stats"],
    }
