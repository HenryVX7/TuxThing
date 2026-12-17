import asyncio

from tuxthing import __version__
from tuxthing.version import full_version, read_build_version, watch_for_upgrade


def test_full_version_prefers_packaged_file(tmp_path):
    assert full_version(tmp_path) == __version__  # git checkout: no VERSION file
    (tmp_path / "VERSION").write_text("0.1.0.r3.g1a2b3c4-1\n")
    assert read_build_version(tmp_path) == "0.1.0.r3.g1a2b3c4-1"
    assert full_version(tmp_path) == "0.1.0.r3.g1a2b3c4-1"


async def test_no_version_file_means_no_watch(tmp_path):
    calls = []
    await asyncio.wait_for(watch_for_upgrade(lambda o, n: calls.append((o, n)), tmp_path, 0.01), 1)
    assert calls == []


async def test_upgrade_detected_once(tmp_path):
    (tmp_path / "VERSION").write_text("0.1.0-1\n")
    calls = []
    task = asyncio.ensure_future(watch_for_upgrade(lambda o, n: calls.append((o, n)), tmp_path, 0.01))
    await asyncio.sleep(0.05)
    assert calls == []                      # unchanged: keeps watching
    (tmp_path / "VERSION").write_text("0.1.0.r1.gabcdef0-1\n")
    await asyncio.wait_for(task, 1)         # returns after reporting the upgrade
    assert calls == [("0.1.0-1", "0.1.0.r1.gabcdef0-1")]


async def test_removed_file_mid_upgrade_is_not_an_upgrade(tmp_path):
    (tmp_path / "VERSION").write_text("0.1.0-1\n")
    calls = []
    task = asyncio.ensure_future(watch_for_upgrade(lambda o, n: calls.append((o, n)), tmp_path, 0.01))
    await asyncio.sleep(0.02)                # let the watcher read the starting version
    (tmp_path / "VERSION").unlink()          # pacman replacing files
    await asyncio.sleep(0.05)
    assert calls == [] and not task.done()
    task.cancel()
