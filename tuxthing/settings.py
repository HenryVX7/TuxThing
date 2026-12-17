"""User settings: ~/.config/tuxthing/config.toml (load / validate+clamp / save / watch).

Missing file or keys = defaults. Unknown keys are dropped, wrong types keep the
previous value, numbers are clamped into range. Writing uses a tiny TOML writer
(the schema is flat: sections of scalars), atomically via a temp file + rename.
"""

from __future__ import annotations

import asyncio
import copy
import json
import logging
import os
import tomllib
from pathlib import Path
from typing import Any, Callable

from . import config

log = logging.getLogger(__name__)

DEFAULTS: dict[str, dict[str, Any]] = {
    "knob": {"volume_step": 2, "target": "player"},
    "seek": {"step_s": 5, "idle_s": 5},
    "idle": {"auto_clock_s": 30, "dim_min": 10},
    "device": {"sleep_after_min": 30, "wake_for_s": 30, "auto_repair": True},
    "mic": {"match": ""},
    "features": {"lyrics": True, "stats": True},
    "discord": {"enabled": False, "client_id": "", "demo": False},
}

# (section, key) -> spec
#   ("int", lo, hi) | ("enum", (choices...)) | ("bool",) | ("str", maxlen) | ("digits", maxlen)
SCHEMA: dict[tuple[str, str], tuple] = {
    ("knob", "volume_step"): ("int", 1, 10),
    ("knob", "target"): ("enum", ("player", "system")),
    ("seek", "step_s"): ("int", 1, 30),
    ("seek", "idle_s"): ("int", 1, 60),
    ("idle", "auto_clock_s"): ("int", 0, 3600),  # 0 = never
    ("idle", "dim_min"): ("int", 0, 240),  # 0 = never
    ("device", "sleep_after_min"): ("int", 1, 1440),
    ("device", "wake_for_s"): ("int", 5, 600),
    ("device", "auto_repair"): ("bool",),
    ("mic", "match"): ("str", 200),
    ("features", "lyrics"): ("bool",),
    ("features", "stats"): ("bool",),
    ("discord", "enabled"): ("bool",),
    ("discord", "client_id"): ("digits", 32),
    ("discord", "demo"): ("bool",),
}

COMMENTS = {
    ("knob", "volume_step"): "% per detent (1..10)",
    ("knob", "target"): '"player" (current player\'s stream, falls back to system) | "system"',
    ("seek", "step_s"): "knob seek-mode step in seconds (1..30)",
    ("seek", "idle_s"): "leave seek mode after this many idle seconds (1..60)",
    ("idle", "auto_clock_s"): "show the clock after this long paused (0 = never)",
    ("idle", "dim_min"): "dim the screen after this many idle minutes (0 = never)",
    ("device", "sleep_after_min"): "PC unreachable -> backlight off after this many minutes",
    ("device", "wake_for_s"): "touch/button wakes the sleeping screen for this many seconds",
    ("device", "auto_repair"): "true = reinstall TuxThing when a set-up Car Thing is back on stock software",
    ("mic", "match"): '"" = system default input; else a substring of the mic\'s name',
    ("features", "lyrics"): "false = lyrics page hidden, lrclib.net is never contacted",
    ("features", "stats"): "false = stats page hidden",
    ("discord", "enabled"): "true = show who is speaking in your Discord call (local RPC only)",
    ("discord", "client_id"): '"" or your Discord application\'s client id (digits)',
    ("discord", "demo"): "true = fake call with fictional people instead of Discord (to try the page)",
}


def defaults() -> dict:
    return copy.deepcopy(DEFAULTS)


def _coerce(spec: tuple, value: Any) -> Any:
    """Coerce/clamp ``value`` to ``spec``; raise ValueError if impossible."""
    kind = spec[0]
    if kind == "int":
        if isinstance(value, bool):
            raise ValueError("bool is not a number")
        if isinstance(value, str):
            value = value.strip()
        try:
            num = float(value)
        except (TypeError, ValueError):
            raise ValueError(f"not a number: {value!r}") from None
        if num != num or num in (float("inf"), float("-inf")):
            raise ValueError("not finite")
        return max(spec[1], min(spec[2], int(round(num))))
    if kind == "enum":
        if isinstance(value, str) and value.strip().lower() in spec[1]:
            return value.strip().lower()
        raise ValueError(f"must be one of {', '.join(spec[1])}")
    if kind == "bool":
        if isinstance(value, bool):
            return value
        if isinstance(value, str) and value.strip().lower() in ("true", "false"):
            return value.strip().lower() == "true"
        if isinstance(value, int) and value in (0, 1):
            return bool(value)
        raise ValueError("must be true or false")
    if kind == "str":
        if not isinstance(value, str):
            raise ValueError("must be a string")
        return value.strip()[: spec[1]]
    if kind == "digits":
        if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
            value = str(value)
        if not isinstance(value, str):
            raise ValueError("must be a string of digits")
        value = value.strip()
        if value and not (value.isascii() and value.isdigit()):
            raise ValueError("must contain only digits")
        if len(value) > spec[1]:
            raise ValueError(f"must be at most {spec[1]} digits")
        return value
    raise ValueError("unknown type")


def validate(data: Any, base: dict | None = None) -> tuple[dict, list[str]]:
    """Merge ``data`` (full or partial) over ``base`` (default: defaults).

    Returns (config, warnings). Never raises.
    """
    out = copy.deepcopy(base) if base is not None else defaults()
    warnings: list[str] = []
    if not isinstance(data, dict):
        if data is not None:
            warnings.append("config must be a table/object")
        return out, warnings
    for section, table in data.items():
        if section not in DEFAULTS:
            warnings.append(f"unknown section [{section}]")
            continue
        if not isinstance(table, dict):
            warnings.append(f"[{section}] must be a table")
            continue
        for key, value in table.items():
            spec = SCHEMA.get((section, key))
            if spec is None:
                warnings.append(f"unknown key {section}.{key}")
                continue
            try:
                out[section][key] = _coerce(spec, value)
            except ValueError as e:
                warnings.append(f"{section}.{key}: {e}")
    return out, warnings


# -------------------------------------------------------------- TOML writer
def _toml_value(v: Any) -> str:
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, int):
        return str(v)
    if isinstance(v, str):
        # JSON string escapes are valid TOML basic-string escapes.
        return json.dumps(v, ensure_ascii=False)
    raise TypeError(f"unsupported TOML value {v!r}")


def dumps(cfg: dict) -> str:
    lines = [
        "# TuxThing settings. Edited by the settings page (http://127.0.0.1:8780/settings)",
        "# and safe to edit by hand; changes apply within a few seconds.",
    ]
    for section, keys in DEFAULTS.items():
        lines.append("")
        lines.append(f"[{section}]")
        for key in keys:
            value = cfg.get(section, {}).get(key, DEFAULTS[section][key])
            comment = COMMENTS.get((section, key))
            entry = f"{key} = {_toml_value(value)}"
            lines.append(f"{entry:<24} # {comment}" if comment else entry)
    return "\n".join(lines) + "\n"


def config_path() -> Path:
    return config.config_path()


# ------------------------------------------------------------------ Settings
Listener = Callable[[dict, dict], None]  # (old, new)


class Settings:
    """Current settings + persistence + change notification.

    ``path=None`` keeps everything in memory (tests / no config dir).
    """

    def __init__(self, path: Path | None = None, data: dict | None = None) -> None:
        self.path = Path(path) if path is not None else None
        self.data: dict = validate(data)[0] if data is not None else defaults()
        self._mtime: int | None = None
        self._listeners: list[Listener] = []
        self.raw_keys: dict[str, set[str]] = {}  # keys present in the file (for migration)

    # -- notifications
    def subscribe(self, fn: Listener) -> None:
        self._listeners.append(fn)

    def _notify(self, old: dict, new: dict) -> None:
        if old == new:
            return
        for fn in list(self._listeners):
            try:
                fn(old, new)
            except Exception:
                log.exception("settings listener failed")

    # -- file I/O
    def _stat_mtime(self) -> int | None:
        if self.path is None:
            return None
        try:
            return self.path.stat().st_mtime_ns
        except OSError:
            return None

    def load(self) -> bool:
        """(Re)load from disk. Missing file = defaults. Returns True if values changed.
        A file that fails to parse keeps the current values."""
        old = copy.deepcopy(self.data)
        self._mtime = self._stat_mtime()
        if self.path is None or self._mtime is None:
            self.raw_keys = {}
            new = defaults()
        else:
            try:
                raw = tomllib.loads(self.path.read_text(errors="replace"))
            except (OSError, tomllib.TOMLDecodeError) as e:
                log.warning("cannot read %s (keeping current settings): %s", self.path, e)
                return False
            self.raw_keys = {s: set(t) for s, t in raw.items() if isinstance(t, dict)}
            new, warnings = validate(raw)
            for w in warnings:
                log.warning("%s: %s", self.path, w)
        self.data = new
        if old != new:
            log.info("settings loaded from %s", self.path or "defaults")
        self._notify(old, new)
        return old != new

    def save(self) -> None:
        if self.path is None:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_name(self.path.name + ".tmp")
        tmp.write_text(dumps(self.data))
        os.replace(tmp, self.path)
        self._mtime = self._stat_mtime()
        self.raw_keys = {s: set(k) for s, k in self.data.items()}

    def update(self, partial: Any) -> tuple[dict, list[str]]:
        """Validate+merge ``partial``, save, notify. Returns (config, warnings)."""
        old = copy.deepcopy(self.data)
        new, warnings = validate(partial, base=self.data)
        self.data = new
        try:
            self.save()
        except OSError as e:
            log.error("cannot save %s: %s", self.path, e)
            self.data = old
            raise
        self._notify(old, new)
        return copy.deepcopy(new), warnings

    def check_file(self) -> bool:
        """Reload if the file's mtime changed (hand edits). Returns True if reloaded."""
        if self.path is None:
            return False
        if self._stat_mtime() == self._mtime:
            return False
        self.load()
        return True

    async def watch(self, interval: float = 2.0) -> None:
        while True:
            await asyncio.sleep(interval)
            try:
                self.check_file()
            except Exception:
                log.exception("settings reload failed")

    # -- accessors
    def get(self, section: str, key: str) -> Any:
        return self.data[section][key]

    def pages(self) -> list[str]:
        pages = ["nowplaying"]
        if self.data["features"]["lyrics"]:
            pages.append("lyrics")
        if self.data["features"]["stats"]:
            pages.append("stats")
        return pages

    def client_config(self) -> dict:
        """`hello.config` (camelCase)."""
        d = self.data
        return {
            "volumeStep": d["knob"]["volume_step"],
            "seekStepMs": d["seek"]["step_s"] * 1000,
            "longPressMs": config.LONG_PRESS_MS,
            "autoClockMs": d["idle"]["auto_clock_s"] * 1000,
            "dimMs": d["idle"]["dim_min"] * 60_000,
            "seekIdleMs": d["seek"]["idle_s"] * 1000,
            "pages": self.pages(),
        }


# ---------------------------------------------------------------- migration
def ensure_config_file(settings: Settings) -> bool:
    """Write config.toml with defaults (mic = system default input) if it doesn't exist yet.

    Returns True if the file was written. Never overwrites an existing file.
    """
    if settings.path is None or settings.path.exists():
        return False
    try:
        settings.save()
    except OSError as e:
        log.warning("cannot write %s: %s", settings.path, e)
        return False
    log.info("created %s", settings.path)
    return True
