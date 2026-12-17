from pathlib import Path

import pytest

from tuxthing.icons import (
    IconResolver,
    content_type_for,
    current_icon_theme,
    find_desktop_file,
    lookup_icon,
    read_desktop_file,
    xdg_data_dirs,
)


def write(path: Path, text: str = "x") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


def desktop(icon: str, wmclass: str | None = None) -> str:
    s = f"[Desktop Entry]\nType=Application\nName=App\nIcon={icon}\nExec=app\n"
    if wmclass:
        s += f"StartupWMClass={wmclass}\n"
    s += "\n[Desktop Action new]\nName=New\nIcon=wrong\n"
    return s


@pytest.fixture
def tree(tmp_path):
    home = tmp_path / "home"
    usr = tmp_path / "usr/share"
    flat_user = home / ".local/share/flatpak/exports/share"
    flat_sys = tmp_path / "var/flatpak/exports/share"
    for d in (home / ".local/share", usr, flat_user, flat_sys):
        d.mkdir(parents=True)
    return {
        "home": home,
        "usr": usr,
        "flat_user": flat_user,
        "flat_sys": flat_sys,
        "dirs": [home / ".local/share", flat_user, flat_sys, usr],
    }


def resolver(tree, themes=None):
    return IconResolver(data_dirs=tree["dirs"], themes=themes or [], home=tree["home"])


def test_xdg_data_dirs_includes_flatpak_and_defaults(tmp_path):
    env = {"HOME": str(tmp_path), "XDG_DATA_DIRS": "/opt/share:/usr/share"}
    dirs = xdg_data_dirs(env=env)
    assert dirs[0] == tmp_path / ".local/share"
    assert Path("/opt/share") in dirs
    assert tmp_path / ".local/share/flatpak/exports/share" in dirs
    assert Path("/var/lib/flatpak/exports/share") in dirs
    assert len(dirs) == len(set(dirs))


def test_read_desktop_file_main_section_only(tree):
    p = write(tree["usr"] / "applications/foo.desktop", desktop("foo-icon"))
    assert read_desktop_file(p)["Icon"] == "foo-icon"


def test_desktop_entry_to_hicolor_png_prefers_largest_le_512(tree):
    write(tree["usr"] / "applications/vlc.desktop", desktop("vlc"))
    for size in (16, 48, 256, 1024):
        write(tree["usr"] / f"icons/hicolor/{size}x{size}/apps/vlc.png")
    p = resolver(tree).resolve("org.mpris.MediaPlayer2.vlc", "vlc", "VLC media player")
    assert p == tree["usr"] / "icons/hicolor/256x256/apps/vlc.png"
    assert content_type_for(p) == "image/png"


def test_small_png_loses_to_scalable_svg(tree):
    write(tree["usr"] / "icons/hicolor/32x32/apps/mpv.png")
    write(tree["usr"] / "icons/hicolor/scalable/apps/mpv.svg", "<svg/>")
    p = lookup_icon("mpv", tree["dirs"], [], tree["home"])
    assert p.suffix == ".svg"
    assert content_type_for(p) == "image/svg+xml"


def test_absolute_icon_path(tree):
    icon = write(tree["usr"] / "share-extra/app.png")
    write(tree["usr"] / "applications/app.desktop", desktop(str(icon)))
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.app", "app") == icon


def test_flatpak_user_and_system_exports(tree):
    write(tree["flat_user"] / "applications/org.example.Player.desktop", desktop("org.example.Player"))
    icon = write(tree["flat_user"] / "icons/hicolor/128x128/apps/org.example.Player.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.player", "org.example.Player") == icon

    write(tree["flat_sys"] / "applications/com.other.App.desktop", desktop("com.other.App"))
    icon2 = write(tree["flat_sys"] / "icons/hicolor/scalable/apps/com.other.App.svg", "<svg/>")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.other", "com.other.App") == icon2


def test_desktop_entry_mismatch_found_via_startupwmclass(tree):
    # Spotify reports DesktopEntry "spotify" but ships spotify-launcher.desktop
    write(tree["usr"] / "applications/spotify-launcher.desktop", desktop("spotify-launcher", "Spotify"))
    icon = write(tree["usr"] / "icons/hicolor/512x512/apps/spotify-launcher.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.spotify", "spotify", "Spotify") == icon


def test_reverse_dns_stem_match(tree):
    write(tree["usr"] / "applications/org.gnome.Lollypop.desktop", desktop("lolly"))
    icon = write(tree["usr"] / "icons/hicolor/64x64/apps/lolly.png")
    found = find_desktop_file(["lollypop"], tree["dirs"])
    assert found.name == "org.gnome.Lollypop.desktop"
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.Lollypop", "", "Lollypop") == icon


def test_pixmaps_fallback(tree):
    write(tree["usr"] / "applications/old.desktop", desktop("oldapp"))
    icon = write(tree["usr"] / "pixmaps/oldapp.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.old", "old") == icon


def test_icon_name_fallback_without_desktop_file(tree):
    icon = write(tree["usr"] / "icons/hicolor/256x256/apps/cmus.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.cmus", "", "") == icon


def test_instance_suffix_is_stripped(tree):
    write(tree["usr"] / "applications/firefox.desktop", desktop("firefox"))
    icon = write(tree["usr"] / "icons/hicolor/128x128/apps/firefox.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.firefox.instance_1_42", "", "") == icon


def test_current_theme_preferred_over_hicolor(tree):
    write(tree["usr"] / "icons/hicolor/256x256/apps/app.png")
    themed = write(tree["home"] / ".icons/MyTheme/128x128/apps/app.png")
    assert lookup_icon("app", tree["dirs"], ["MyTheme"], tree["home"]) == themed
    write(tree["home"] / ".config/gtk-3.0/settings.ini", "[Settings]\ngtk-icon-theme-name=MyTheme\n")
    assert current_icon_theme(tree["home"]) == "MyTheme"


def test_none_when_nothing_found(tree):
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.nothing", "nothing", "Nothing") is None


def test_icon_with_extension_in_desktop_file(tree):
    write(tree["usr"] / "applications/ext.desktop", desktop("ext.png"))
    icon = write(tree["usr"] / "icons/hicolor/128x128/apps/ext.png")
    assert resolver(tree).resolve("org.mpris.MediaPlayer2.ext", "ext") == icon
