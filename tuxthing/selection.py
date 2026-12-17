"""Pure player-selection logic (no I/O).

Rules (SPEC "Player selection"):
- Follow whichever eligible player most recently *entered* ``Playing``.
- ``cycle()`` pins the next eligible player in stable (discovery) order; the pin
  sticks until that player disappears from the bus.
- Players with no title AND no artist are ignored (not eligible).
"""

from __future__ import annotations

from dataclasses import dataclass


@dataclass
class _Entry:
    id: str
    name: str
    status: str
    has_metadata: bool
    order: int  # discovery order (stable list order)
    played_seq: int = 0  # sequence number of the last transition into Playing (0 = never)


class Selector:
    def __init__(self) -> None:
        self._players: dict[str, _Entry] = {}
        self._order_counter = 0
        self._play_counter = 0
        self.pinned: str | None = None

    # ------------------------------------------------------------- updates
    def update(self, player_id: str, name: str, status: str, has_metadata: bool) -> None:
        """Add or update a player. Call on every change (transitions matter)."""
        entry = self._players.get(player_id)
        if entry is None:
            self._order_counter += 1
            entry = _Entry(player_id, name, status, has_metadata, self._order_counter)
            self._players[player_id] = entry
            if status == "Playing":
                self._mark_playing(entry)
            return
        was_playing = entry.status == "Playing"
        entry.name = name
        entry.status = status
        entry.has_metadata = has_metadata
        if status == "Playing" and not was_playing:
            self._mark_playing(entry)

    def _mark_playing(self, entry: _Entry) -> None:
        self._play_counter += 1
        entry.played_seq = self._play_counter
        # Another player starting playback always takes over: drop a pin on a different player.
        if self.pinned is not None and self.pinned != entry.id:
            self.pinned = None

    def remove(self, player_id: str) -> None:
        self._players.pop(player_id, None)
        if self.pinned == player_id:
            self.pinned = None

    def sync(self, players: list[tuple[str, str, str, bool]]) -> None:
        """Replace the known set with ``players`` [(id, name, status, has_metadata)]."""
        present = {p[0] for p in players}
        for pid in list(self._players):
            if pid not in present:
                self.remove(pid)
        for pid, name, status, has_md in players:
            self.update(pid, name, status, has_md)

    # ------------------------------------------------------------- queries
    def _ordered(self) -> list[_Entry]:
        return sorted(self._players.values(), key=lambda e: e.order)

    def eligible(self) -> list[str]:
        """Eligible player ids in stable order (the pinned player is always listed)."""
        return [e.id for e in self._ordered() if e.has_metadata or e.id == self.pinned]

    def current(self) -> str | None:
        if self.pinned is not None and self.pinned in self._players:
            return self.pinned
        candidates = [e for e in self._ordered() if e.has_metadata]
        if not candidates:
            return None
        # Most recently entered Playing wins; never-played players fall back to
        # discovery order, preferring one that is currently Playing.
        best = max(
            candidates,
            key=lambda e: (e.played_seq, e.status == "Playing", -e.order),
        )
        return best.id

    def cycle(self) -> str | None:
        """Pin the next eligible player after the current one. Returns the new pin."""
        ids = [e.id for e in self._ordered() if e.has_metadata]
        if len(ids) <= 1:
            # Nothing to switch to; don't leave an invisible pin that blocks auto-switching.
            self.pinned = None
            return None
        cur = self.current()
        if cur in ids:
            nxt = ids[(ids.index(cur) + 1) % len(ids)]
        else:
            nxt = ids[0]
        self.pinned = nxt
        return nxt

    def name_of(self, player_id: str) -> str | None:
        e = self._players.get(player_id)
        return e.name if e else None
