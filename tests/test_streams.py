from tuxthing.streams import bus_suffix, resolve_player_streams, stream_level

from test_volume import sink_input

SPOTIFY = "org.mpris.MediaPlayer2.spotify"
FIREFOX = "org.mpris.MediaPlayer2.firefox.instance_1_109"
CHROMIUM = "org.mpris.MediaPlayer2.chromium.instance12345"

# Mirrors the real `pactl -f json list sink-inputs` on the dev machine.
FF = sink_input(834, "Firefox", pid=2611, binary="firefox", level=67, corked=True)
SP = sink_input(846, "Spotify", level=76)


def test_bus_suffix():
    assert bus_suffix(FIREFOX) == "firefox"
    assert bus_suffix(SPOTIFY) == "spotify"
    assert bus_suffix(CHROMIUM) == "chromium"
    assert bus_suffix("org.mpris.MediaPlayer2.vlc") == "vlc"


def test_stream_level():
    assert stream_level(SP) == 76
    assert stream_level(sink_input(1, "x", level=150)) == 100  # boosted -> reported clamped
    assert stream_level({"volume": {"mono": {"value_percent": "33%"}}}) == 33
    assert stream_level({}) == 0


def test_pid_match_firefox():
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", 2611, [SP, FF])
    assert m.indices == (834,) and m.by == "pid" and m.level == 67 and m.muted is False


def test_pid_wins_over_name():
    other_ff = sink_input(900, "Firefox", pid=9999)
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", 2611, [other_ff, FF])
    assert m.indices == (834,)


def test_name_match_identity_contains_stream_name():
    # owner pid unknown or not matching -> "Mozilla firefox" contains "Firefox"
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", None, [SP, FF])
    assert m.indices == (834,) and m.by == "name"
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", 1234, [SP, FF])
    assert m.indices == (834,) and m.by == "name"


def test_name_match_bus_suffix_vs_binary():
    s = sink_input(5, "Some Audio Thing", binary="firefox")
    m = resolve_player_streams(FIREFOX, "", None, [s])
    assert m.indices == (5,)


def test_spotify_no_pid_name_match():
    m = resolve_player_streams(SPOTIFY, "Spotify", 4242, [FF, SP])
    assert m.indices == (846,) and m.by == "name" and m.level == 76


def test_multiple_streams_corked_preference():
    a = sink_input(10, "Firefox", pid=2611, level=20, corked=True)
    b = sink_input(11, "Firefox", pid=2611, level=55, muted=True)
    c = sink_input(12, "Firefox", pid=2611, level=90)
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", 2611, [a, b, c])
    assert m.indices == (10, 11, 12)
    assert (m.level, m.muted) == (55, True)  # first uncorked
    all_corked = [a, sink_input(13, "Firefox", pid=2611, level=40, corked=True)]
    m = resolve_player_streams(FIREFOX, "Mozilla firefox", 2611, all_corked)
    assert m.level == 20  # else the first


def test_no_match_means_system():
    assert resolve_player_streams(SPOTIFY, "Spotify", None, [FF]) is None
    assert resolve_player_streams(SPOTIFY, "Spotify", None, []) is None
    assert resolve_player_streams(SPOTIFY, "Spotify", None, ["junk", {"index": "x"}]) is None


def test_name_matching_is_not_too_loose():
    vlc = "org.mpris.MediaPlayer2.vlc"
    assert resolve_player_streams(vlc, "VLC media player", None, [sink_input(1, "VLC media player (LibVLC 3.0)")]).indices == (1,)
    # substring inside another word does not count
    assert resolve_player_streams(vlc, "VLC", None, [sink_input(2, "libvlcore")]) is None
    # very short names only match exactly
    assert resolve_player_streams("org.mpris.MediaPlayer2.mp", "mp", None, [sink_input(3, "mpv")]) is None
    assert resolve_player_streams("org.mpris.MediaPlayer2.mpv", "mpv", None, [sink_input(3, "mpv")]).indices == (3,)


def test_case_insensitive():
    m = resolve_player_streams(SPOTIFY, "SPOTIFY", None, [sink_input(7, "spotify")])
    assert m.indices == (7,)
