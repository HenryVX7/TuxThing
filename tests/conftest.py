"""Shared test setup: never let a test write the real user's state dir."""

from __future__ import annotations

import pytest


@pytest.fixture(autouse=True)
def _isolated_state_dir(tmp_path_factory, monkeypatch):
    """Point $XDG_STATE_HOME (the set-up devices record) at a per-test temp dir."""
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path_factory.mktemp("state")))
