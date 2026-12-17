"""PC microphone mute for a pinned source (matched by description/nick), via pactl.

The command runner is injectable (same shape as volume.run_command) so tests
never touch the real mic.
"""

from __future__ import annotations

import json
import logging
import re
from typing import Callable

from .volume import Runner, run_command

log = logging.getLogger(__name__)

_MUTE_RE = re.compile(r"Mute:\s*(yes|no)", re.I)


def _is_monitor(src: dict) -> bool:
    props = src.get("properties") or {}
    return (
        str(src.get("name", "")).endswith(".monitor")
        or props.get("device.class") == "monitor"
        or bool(src.get("monitor_of_sink") not in (None, "", "n/a"))
    )


def find_source(sources: list, match: str) -> str | None:
    """Pick the first non-monitor source whose description / node.nick /
    device.description / device.product.name contains ``match`` (case-insensitive)."""
    needle = match.lower()
    for src in sources:
        if not isinstance(src, dict) or _is_monitor(src):
            continue
        props = src.get("properties") or {}
        fields = (
            src.get("description"),
            props.get("node.nick"),
            props.get("device.description"),
            props.get("device.product.name"),
            props.get("node.description"),
        )
        if any(isinstance(f, str) and needle in f.lower() for f in fields):
            name = src.get("name")
            if name:
                return str(name)
    return None


def parse_mute(text: str) -> bool | None:
    m = _MUTE_RE.search(text)
    return None if m is None else m.group(1).lower() == "yes"


DEFAULT_LABEL = "Microphone"


def _label(src: dict) -> str:
    props = src.get("properties") or {}
    for v in (props.get("node.nick"), src.get("description"), props.get("device.description"), src.get("name")):
        if isinstance(v, str) and v.strip():
            return v.strip()
    return DEFAULT_LABEL


class Mic:
    """The mic whose mute M toggles.

    ``match`` = substring of the source description/nick (pinned source), or ""
    for the system default input (`pactl get-default-source`). Settable live.
    """

    def __init__(
        self,
        runner: Runner = run_command,
        match: str = "",
        on_change: Callable[[], None] | None = None,
    ) -> None:
        self._run = runner
        self.match = match
        self.on_change = on_change
        self.source: str | None = None  # pactl source name when present
        self.label: str = match or DEFAULT_LABEL
        self.muted = False

    @property
    def present(self) -> bool:
        return self.source is not None

    def to_json(self) -> dict:
        return {"present": self.present, "muted": bool(self.muted) if self.present else False, "name": self.label}

    async def _sources(self) -> list | None:
        rc, out = await self._run(["pactl", "-f", "json", "list", "sources"])
        if rc != 0:
            return None
        try:
            sources = json.loads(out)
        except ValueError:
            log.debug("cannot parse pactl sources JSON")
            return None
        return sources if isinstance(sources, list) else []

    async def default_source(self) -> str | None:
        rc, out = await self._run(["pactl", "get-default-source"])
        name = out.strip() if rc == 0 else ""
        return name or None

    async def _resolve(self) -> tuple[str | None, str]:
        sources = await self._sources()
        if sources is None:
            return None, self.match or DEFAULT_LABEL
        if self.match:
            return find_source(sources, self.match), self.match
        name = await self.default_source()
        if name is None:
            return None, DEFAULT_LABEL
        src = next((s for s in sources if isinstance(s, dict) and s.get("name") == name), None)
        if src is None:
            return None, DEFAULT_LABEL  # e.g. default points at a source that is gone
        return name, _label(src)

    async def list_sources(self) -> list[dict]:
        """Non-monitor sources: [{name, description, is_default, muted}]."""
        sources = await self._sources() or []
        default = await self.default_source()
        out = []
        for src in sources:
            if not isinstance(src, dict) or _is_monitor(src) or not src.get("name"):
                continue
            out.append(
                {
                    "name": str(src["name"]),
                    "description": _label(src) if not src.get("description") else str(src["description"]),
                    "is_default": src.get("name") == default,
                    "muted": bool(src.get("mute")),
                }
            )
        return out

    async def source_exists(self, match: str) -> bool:
        return find_source(await self._sources() or [], match) is not None

    def set_match(self, match: str) -> bool:
        """Change the target; returns True if it changed (caller should refresh)."""
        match = (match or "").strip()
        if match == self.match:
            return False
        self.match = match
        return True

    async def refresh(self) -> bool:
        """Re-resolve the source and re-read its mute. Returns True if state changed."""
        before = self.to_json()
        source, label = await self._resolve()
        muted = self.muted
        if source is not None:
            rc, out = await self._run(["pactl", "get-source-mute", source])
            parsed = parse_mute(out) if rc == 0 else None
            if parsed is None:
                source = None  # vanished between the two calls
            else:
                muted = parsed
        self.source, self.label, self.muted = source, label, (muted if source else False)
        changed = self.to_json() != before
        if changed:
            log.info("mic %s: present=%s muted=%s", self.label, self.present, self.muted)
            if self.on_change:
                self.on_change()
        return changed

    async def toggle(self) -> bool:
        """Toggle mute. Returns False (and does nothing) if the mic isn't present."""
        if self.source is None:
            await self.refresh()
        if self.source is None:
            return False
        rc, _ = await self._run(["pactl", "set-source-mute", self.source, "toggle"])
        await self.refresh()
        return rc == 0 and self.present
