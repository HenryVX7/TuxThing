"""User macros (~/.config/tuxthing/macros.toml) run detached from the service.

Commands run as ``sh -c <command>`` in their own session/process group with
stdio on /dev/null and cwd $HOME, so they survive a service restart. We use
``subprocess.Popen`` rather than asyncio subprocesses on purpose: an asyncio
subprocess transport kills its child when closed (e.g. at service shutdown).
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import subprocess
import threading
import time
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Awaitable, Callable

from . import config

log = logging.getLogger(__name__)

DEFAULT_FILE = """\
# tuxthing macros: long-press buttons 1, 3 and 4 on the Car Thing.
# Each command runs as `sh -c "<command>"` in your home directory, detached
# from the service. The file is reloaded automatically when it changes.
#
# [macros.1]
# label = "Open Discord"
# command = "discord"
#
# [macros.3]
# label = "Screenshot"
# command = "spectacle -b -n"
#
# [macros.4]
# label = "Lock screen"
# command = "loginctl lock-session"
"""

# Report callback: receives a message dict for the requesting connection.
Report = Callable[[dict], Awaitable[None]]


@dataclass(frozen=True)
class Macro:
    slot: int
    label: str
    command: str


def parse_macros(text: str) -> dict[int, Macro]:
    """Parse macros.toml text. Raises tomllib.TOMLDecodeError on bad TOML;
    invalid entries are skipped with a warning."""
    data = tomllib.loads(text)
    table = data.get("macros", {})
    out: dict[int, Macro] = {}
    if not isinstance(table, dict):
        return out
    for key, entry in table.items():
        try:
            slot = int(key)
        except (TypeError, ValueError):
            log.warning("macros: ignoring non-numeric slot %r", key)
            continue
        if not isinstance(entry, dict):
            continue
        cmd = entry.get("command")
        if not isinstance(cmd, str) or not cmd.strip():
            log.warning("macros: slot %s has no command", slot)
            continue
        label = entry.get("label")
        if not isinstance(label, str) or not label.strip():
            label = f"Macro {slot}"
        out[slot] = Macro(slot, label.strip(), cmd)
    return out


def dump_macros(slots: dict) -> str:
    """TOML for {"1": {"label", "command"}, ...} (header comment + examples kept short)."""
    lines = [
        "# TuxThing macros: long-press buttons 1, 3 and 4 on the Car Thing.",
        "# Each command runs as `sh -c \"<command>\"` in your home directory, detached.",
        "# Edited by the settings page; safe to edit by hand (reloaded automatically).",
    ]
    for key in sorted(slots, key=int):
        entry = slots[key]
        lines += ["", f"[macros.{int(key)}]"]
        if entry.get("label"):
            lines.append(f"label = {json.dumps(entry['label'], ensure_ascii=False)}")
        lines.append(f"command = {json.dumps(entry['command'], ensure_ascii=False)}")
    return "\n".join(lines) + "\n"


def _spawn_detached(command: str, cwd: str) -> subprocess.Popen:
    return subprocess.Popen(
        ["sh", "-c", command],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        cwd=cwd,
        start_new_session=True,
        close_fds=True,
    )


class Macros:
    def __init__(
        self,
        path: Path | None = None,
        fail_window: float = config.MACRO_FAIL_WINDOW_S,
        poll_interval: float = 0.1,
        cwd: str | None = None,
    ) -> None:
        self.path = Path(path) if path is not None else config.macros_path()
        self.fail_window = fail_window
        self.poll_interval = poll_interval
        self.cwd = cwd or os.path.expanduser("~")
        self.macros: dict[int, Macro] = {}
        self._mtime: float | None = None
        self._tasks: set[asyncio.Task] = set()

    # ---------------------------------------------------------------- file
    def ensure_file(self) -> None:
        """Create the commented default file if missing (never overwrites)."""
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with open(self.path, "x") as f:
                f.write(DEFAULT_FILE)
            log.info("created %s", self.path)
        except FileExistsError:
            pass
        except OSError as e:
            log.warning("cannot create %s: %s", self.path, e)

    def reload_if_changed(self) -> bool:
        """Reload when the file's mtime changed. Returns True if reloaded."""
        try:
            st = self.path.stat()
            mtime = st.st_mtime_ns
        except OSError:
            if self._mtime is not None or self.macros:
                log.info("macros file %s is gone; no macros", self.path)
            self._mtime = None
            self.macros = {}
            return False
        if mtime == self._mtime:
            return False
        self._mtime = mtime
        try:
            self.macros = parse_macros(self.path.read_text(errors="replace"))
            log.info("loaded %d macro(s) from %s", len(self.macros), self.path)
        except (tomllib.TOMLDecodeError, OSError) as e:
            log.warning("cannot load %s (keeping previous macros): %s", self.path, e)
        return True

    async def watch(self, interval: float = config.MACRO_RELOAD_S) -> None:
        while True:
            try:
                self.reload_if_changed()
            except Exception:
                log.exception("macro reload failed")
            await asyncio.sleep(interval)

    # ------------------------------------------------------------ API
    def to_api(self) -> dict:
        """{"1": {"label", "command"}, "3": …, "4": …} (empty strings = unset)."""
        self.reload_if_changed()
        out = {}
        for slot in config.MACRO_SLOTS:
            m = self.macros.get(slot)
            out[str(slot)] = {"label": m.label if m else "", "command": m.command if m else ""}
        return out

    def save_api(self, data: dict) -> dict:
        """Replace the configured slots from an API object and write the file.

        Slots not mentioned keep their current value; an empty command unsets a
        slot. Raises ValueError on a malformed object."""
        if not isinstance(data, dict):
            raise ValueError("expected an object of slots")
        self.reload_if_changed()
        current = {str(k): {"label": m.label, "command": m.command} for k, m in self.macros.items()}
        for key, entry in data.items():
            try:
                slot = int(key)
            except (TypeError, ValueError):
                raise ValueError(f"bad slot {key!r}") from None
            if slot not in config.MACRO_SLOTS:
                raise ValueError(f"slot {slot} is not a macro slot ({', '.join(map(str, config.MACRO_SLOTS))})")
            if entry is None:
                entry = {}
            if not isinstance(entry, dict):
                raise ValueError(f"slot {slot} must be an object")
            label, command = entry.get("label", ""), entry.get("command", "")
            if not isinstance(label, str) or not isinstance(command, str):
                raise ValueError(f"slot {slot}: label/command must be strings")
            if len(label) > 200 or len(command) > 4000:
                raise ValueError(f"slot {slot}: too long")
            if command.strip():
                current[str(slot)] = {"label": label.strip(), "command": command}
            else:
                current.pop(str(slot), None)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_name(self.path.name + ".tmp")
        tmp.write_text(dump_macros(current))
        os.replace(tmp, self.path)
        self._mtime = None  # force reload
        self.reload_if_changed()
        return self.to_api()

    def get(self, slot: int) -> Macro | None:
        self.reload_if_changed()
        return self.macros.get(slot)

    # ----------------------------------------------------------------- run
    async def run(self, slot: int, report: Report, *, expected: str | None = None) -> bool:
        """Run macro ``slot``; ``report`` gets toast / macro_result messages.

        Returns once the macro is started (the failure watch continues in the
        background). Returns False if the slot is unconfigured or spawn failed.
        """
        macro = self.get(slot)
        if expected is not None and (macro is None or macro.command != expected):
            raise ValueError("Saved command changed. Reload settings before testing.")
        if macro is None:
            await report({"type": "toast", "text": f"Macro {slot} not set"})
            return False
        base = {"type": "macro_result", "slot": slot, "label": macro.label}
        try:
            proc = _spawn_detached(macro.command, self.cwd)
        except OSError as e:
            log.warning("macro %s (%s) failed to start: %s", slot, macro.label, e)
            await report({**base, "phase": "failed", "code": 127})
            return False
        log.info("macro %s (%s) started: pid %d", slot, macro.label, proc.pid)
        await report({**base, "phase": "started"})
        t = asyncio.ensure_future(self._watch_exit(proc, base, report))
        self._tasks.add(t)
        t.add_done_callback(self._tasks.discard)
        return True

    async def _watch_exit(self, proc: subprocess.Popen, base: dict, report: Report) -> None:
        deadline = time.monotonic() + self.fail_window
        try:
            while time.monotonic() < deadline:
                code = proc.poll()
                if code is not None:
                    if code != 0:
                        log.warning("macro %s (%s) exited with %s", base["slot"], base["label"], code)
                        await report({**base, "phase": "failed", "code": code})
                    return
                await asyncio.sleep(self.poll_interval)
        finally:
            if proc.returncode is None:
                # Still running (long-lived app): reap it whenever it exits.
                threading.Thread(target=proc.wait, name=f"macro-reap-{proc.pid}", daemon=True).start()

    async def stop(self) -> None:
        """Stop failure watches (the macro processes themselves keep running)."""
        for t in list(self._tasks):
            t.cancel()
        await asyncio.gather(*self._tasks, return_exceptions=True)
