"""Pure matching of an MPRIS player to its PipeWire sink-inputs (no I/O).

Input is the parsed output of ``pactl -f json list sink-inputs``.

Rules (SPEC v5):
1. PID: the player's bus-owner PID equals the stream's ``application.process.id``.
2. Else name: case-insensitive match between the stream's ``application.name`` /
   ``application.process.binary`` and the player's Identity or bus-name suffix
   (equal, or one contains the other).
All matched streams are targets; the reported level/mute is that of the first
uncorked matched stream (else the first matched).
"""

from __future__ import annotations

import re
from dataclasses import dataclass

MPRIS_PREFIX = "org.mpris.MediaPlayer2."
PA_NORM = 65536  # 100 %
MIN_CONTAINS = 3  # shortest name allowed for "one contains the other" matching


@dataclass(frozen=True)
class StreamMatch:
    indices: tuple[int, ...]  # all matched sink-input indices (pactl order)
    level: int  # 0..100 of the reported stream
    muted: bool
    by: str  # "pid" | "name"


def bus_suffix(player_id: str) -> str:
    """org.mpris.MediaPlayer2.firefox.instance_1_109 -> 'firefox'."""
    s = player_id[len(MPRIS_PREFIX):] if player_id.startswith(MPRIS_PREFIX) else player_id
    s = re.sub(r"\.instance_?\d.*$", "", s)
    return s


def stream_level(si: dict) -> int:
    """Average channel volume as integer percent, clamped 0..100."""
    vol = si.get("volume")
    vals: list[float] = []
    if isinstance(vol, dict):
        for ch in vol.values():
            if not isinstance(ch, dict):
                continue
            v = ch.get("value")
            if isinstance(v, (int, float)) and not isinstance(v, bool):
                vals.append(v * 100.0 / PA_NORM)
                continue
            vp = ch.get("value_percent")
            if isinstance(vp, str):
                try:
                    vals.append(float(vp.strip().rstrip("%")))
                except ValueError:
                    pass
    if not vals:
        return 0
    return max(0, min(100, int(round(sum(vals) / len(vals)))))


def _pid(si: dict) -> int | None:
    v = (si.get("properties") or {}).get("application.process.id")
    try:
        return int(v) if v not in (None, "") else None
    except (TypeError, ValueError):
        return None


def _names_match(a: str, b: str) -> bool:
    a, b = a.casefold().strip(), b.casefold().strip()
    if not a or not b:
        return False
    if a == b:
        return True
    short, long_ = (a, b) if len(a) <= len(b) else (b, a)
    if len(short) < MIN_CONTAINS:
        return False
    # whole-word containment: "firefox" in "mozilla firefox", not "vlc" in "vlcsomething"
    return re.search(r"(?<![a-z0-9])" + re.escape(short) + r"(?![a-z0-9])", long_) is not None


def _name_matches(si: dict, player_names: list[str]) -> bool:
    props = si.get("properties") or {}
    stream_names = [
        props.get("application.name"),
        props.get("application.process.binary"),
    ]
    stream_names = [s for s in stream_names if isinstance(s, str) and s.strip()]
    return any(_names_match(s, p) for s in stream_names for p in player_names)


def resolve_player_streams(
    player_id: str,
    identity: str,
    owner_pid: int | None,
    sink_inputs: list,
) -> StreamMatch | None:
    """Match a player to its sink-inputs. None -> no stream (use the system sink)."""
    streams = [si for si in sink_inputs if isinstance(si, dict) and isinstance(si.get("index"), int)]
    matched: list[dict] = []
    by = ""
    if owner_pid is not None:
        matched = [si for si in streams if _pid(si) == owner_pid]
        by = "pid"
    if not matched:
        names = [n for n in (identity, bus_suffix(player_id)) if n]
        matched = [si for si in streams if _name_matches(si, names)]
        by = "name"
    if not matched:
        return None
    reported = next((si for si in matched if not si.get("corked")), matched[0])
    return StreamMatch(
        indices=tuple(si["index"] for si in matched),
        level=stream_level(reported),
        muted=bool(reported.get("mute")),
        by=by,
    )
