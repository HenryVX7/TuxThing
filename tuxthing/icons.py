"""Resolve an MPRIS player's icon to a file on disk.

DesktopEntry -> <entry>.desktop in XDG data dirs (incl. flatpak exports) ->
Icon= -> absolute path, or icon-theme lookup (current theme + hicolor, largest
png <= 512 or scalable svg) or /usr/share/pixmaps.
"""

from __future__ import annotations

import configparser
import logging
import os
import re
from pathlib import Path

log = logging.getLogger(__name__)

ICON_EXTS = (".png", ".svg")
CONTENT_TYPES = {".png": "image/png", ".svg": "image/svg+xml"}
MAX_PNG = 512
GOOD_PNG = 96  # below this, prefer a scalable svg if there is one


def content_type_for(path: Path) -> str:
    return CONTENT_TYPES.get(path.suffix.lower(), "application/octet-stream")


def xdg_data_dirs(env: dict | None = None, home: Path | None = None) -> list[Path]:
    env = os.environ if env is None else env
    home = Path(env.get("HOME", str(Path.home()))) if home is None else home
    data_home = Path(env.get("XDG_DATA_HOME") or home / ".local/share")
    dirs = [data_home]
    raw = env.get("XDG_DATA_DIRS") or "/usr/local/share:/usr/share"
    dirs += [Path(d) for d in raw.split(":") if d]
    dirs += [
        home / ".local/share/flatpak/exports/share",
        Path("/var/lib/flatpak/exports/share"),
        Path("/usr/local/share"),
        Path("/usr/share"),
    ]
    seen: set[Path] = set()
    out = []
    for d in dirs:
        if d not in seen:
            seen.add(d)
            out.append(d)
    return out


def read_desktop_file(path: Path) -> dict[str, str]:
    """Return the [Desktop Entry] section keys (non-localized)."""
    cp = configparser.RawConfigParser(strict=False, interpolation=None)
    cp.optionxform = str  # keep key case
    try:
        cp.read_string(path.read_text(errors="replace"))
    except (OSError, configparser.Error):
        return {}
    if not cp.has_section("Desktop Entry"):
        return {}
    return dict(cp.items("Desktop Entry"))


def _iter_desktop_files(data_dirs: list[Path]):
    for d in data_dirs:
        apps = d / "applications"
        if not apps.is_dir():
            continue
        try:
            yield from sorted(apps.rglob("*.desktop"))
        except OSError:
            continue


def find_desktop_file(candidates: list[str], data_dirs: list[Path]) -> Path | None:
    """Find a .desktop file for any of ``candidates`` (desktop ids / app names)."""
    cands = [c for c in candidates if c]
    # 1. exact desktop id (subdir-prefixed ids use '-' for '/')
    for c in cands:
        for d in data_dirs:
            apps = d / "applications"
            for rel in {f"{c}.desktop", f"{c.replace('-', '/', 1)}.desktop"}:
                p = apps / rel
                if p.is_file():
                    return p
    # 2. fuzzy: case-insensitive stem, reverse-DNS last component, StartupWMClass, "<c>-..." stems
    lowered = [c.lower() for c in cands]
    files = list(_iter_desktop_files(data_dirs))
    for c in lowered:
        for p in files:
            stem = p.stem.lower()
            if stem == c or stem.endswith("." + c):
                return p
    for c in lowered:
        for p in files:
            entry = read_desktop_file(p)
            if entry.get("StartupWMClass", "").lower() == c:
                return p
    for c in lowered:
        for p in files:
            if p.stem.lower().startswith(c + "-"):
                return p
    return None


_SIZE_RE = re.compile(r"^(\d+)(?:x\d+)?(?:@\d+)?$")


def _theme_candidates(name: str, theme_dir: Path) -> list[tuple[int | None, Path]]:
    """All (size or None for scalable, path) for ``name`` inside one theme dir."""
    found = []
    if not theme_dir.is_dir():
        return found
    try:
        size_dirs = list(theme_dir.iterdir())
    except OSError:
        return found
    for sd in size_dirs:
        if not sd.is_dir():
            continue
        m = _SIZE_RE.match(sd.name)
        size: int | None
        if m:
            size = int(m.group(1))
        elif sd.name == "scalable":
            size = None
        else:
            continue
        try:
            ctx_dirs = [c for c in sd.iterdir() if c.is_dir()]
        except OSError:
            continue
        for ctx in ctx_dirs:
            for ext in ICON_EXTS:
                p = ctx / f"{name}{ext}"
                if p.is_file():
                    found.append((size if ext == ".png" else None, p))
    # Some themes use <context>/<size>/ layout (e.g. Papirus: 64x64/apps, also apps/64)
    return found


def _pick_best(found: list[tuple[int | None, Path]]) -> Path | None:
    pngs = sorted((s, p) for s, p in found if s is not None and p.suffix == ".png")
    svgs = [p for s, p in found if p.suffix == ".svg"]
    ok = [(s, p) for s, p in pngs if s <= MAX_PNG]
    if ok and ok[-1][0] >= GOOD_PNG:
        return ok[-1][1]
    if svgs:
        return svgs[0]
    if ok:
        return ok[-1][1]
    if pngs:
        return pngs[0][1]
    return None


def current_icon_theme(home: Path | None = None) -> str | None:
    home = Path.home() if home is None else home
    for rel in (".config/gtk-4.0/settings.ini", ".config/gtk-3.0/settings.ini"):
        p = home / rel
        try:
            for line in p.read_text(errors="replace").splitlines():
                k, _, v = line.partition("=")
                if k.strip() == "gtk-icon-theme-name" and v.strip():
                    return v.strip().strip('"')
        except OSError:
            continue
    return None


def lookup_icon(
    name: str, data_dirs: list[Path], themes: list[str] | None = None, home: Path | None = None
) -> Path | None:
    """Look up an icon by theme name (or absolute path)."""
    if not name:
        return None
    if name.startswith("/"):
        p = Path(name)
        return p if p.is_file() and p.suffix.lower() in ICON_EXTS else None
    base = name
    for ext in ICON_EXTS + (".xpm",):
        if base.lower().endswith(ext):
            base = base[: -len(ext)]
    themes = themes or ["hicolor"]
    if "hicolor" not in themes:
        themes = themes + ["hicolor"]
    home = Path.home() if home is None else home
    roots = [home / ".icons"] + [d / "icons" for d in data_dirs]
    for theme in themes:
        found: list[tuple[int | None, Path]] = []
        for r in roots:
            found += _theme_candidates(base, r / theme)
        best = _pick_best(found)
        if best:
            return best
    for d in data_dirs:
        for ext in ICON_EXTS:
            p = d / "pixmaps" / f"{base}{ext}"
            if p.is_file():
                return p
    return None


class IconResolver:
    def __init__(
        self,
        data_dirs: list[Path] | None = None,
        themes: list[str] | None = None,
        home: Path | None = None,
    ) -> None:
        self.home = Path.home() if home is None else home
        self.data_dirs = data_dirs if data_dirs is not None else xdg_data_dirs(home=home)
        if themes is None:
            t = current_icon_theme(self.home)
            themes = [t] if t else []
        self.themes = themes
        self._cache: dict[tuple[str, str, str], Path | None] = {}

    def resolve(self, player_id: str, desktop_entry: str = "", identity: str = "") -> Path | None:
        key = (player_id, desktop_entry, identity)
        if key in self._cache:
            return self._cache[key]
        try:
            path = self._resolve(player_id, desktop_entry, identity)
        except Exception:
            log.exception("icon resolution failed for %s", player_id)
            path = None
        self._cache[key] = path
        log.debug("icon for %s -> %s", player_id, path)
        return path

    def _resolve(self, player_id: str, desktop_entry: str, identity: str) -> Path | None:
        suffix = player_id.rsplit("MediaPlayer2.", 1)[-1]
        suffix = re.sub(r"\.instance_?\d.*$", "", suffix)
        candidates = []
        for c in (desktop_entry, suffix, identity, identity.lower().replace(" ", "-") if identity else ""):
            if c and c not in candidates:
                candidates.append(c)
        desktop = find_desktop_file(candidates, self.data_dirs)
        if desktop is not None:
            icon = read_desktop_file(desktop).get("Icon", "")
            p = lookup_icon(icon, self.data_dirs, self.themes, self.home)
            if p:
                return p
        for c in candidates:
            p = lookup_icon(c, self.data_dirs, self.themes, self.home)
            if p:
                return p
            p = lookup_icon(c.lower(), self.data_dirs, self.themes, self.home)
            if p:
                return p
        return None
