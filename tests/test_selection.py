from tuxthing.selection import Selector

A, B, C = "org.mpris.MediaPlayer2.a", "org.mpris.MediaPlayer2.b", "org.mpris.MediaPlayer2.c"


def make(*players):
    s = Selector()
    for p in players:
        s.update(*p)
    return s


def test_empty():
    s = Selector()
    assert s.current() is None
    assert s.eligible() == []
    assert s.cycle() is None
    assert s.pinned is None


def test_single_paused_player_is_current():
    s = make((A, "A", "Paused", True))
    assert s.current() == A


def test_follows_most_recently_entered_playing():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True))
    assert s.current() == A
    s.update(B, "B", "Playing", True)
    assert s.current() == B
    # A pausing and resuming makes it the most recent again
    s.update(A, "A", "Paused", True)
    assert s.current() == B
    s.update(A, "A", "Playing", True)
    assert s.current() == A


def test_staying_playing_does_not_bump():
    s = make((A, "A", "Playing", True), (B, "B", "Playing", True))
    assert s.current() == B  # B entered Playing later (discovered later)
    s.update(A, "A", "Playing", True)  # metadata update while still playing
    assert s.current() == B


def test_paused_current_stays_until_other_plays():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True))
    s.update(A, "A", "Paused", True)
    assert s.current() == A
    s.update(B, "B", "Stopped", True)
    assert s.current() == A


def test_never_played_prefers_playing_then_discovery_order():
    s = make((A, "A", "Paused", True), (B, "B", "Stopped", True))
    assert s.current() == A


def test_ignores_players_without_title_and_artist():
    s = make((A, "A", "Playing", False), (B, "B", "Paused", True))
    assert s.current() == B
    assert s.eligible() == [B]
    s.update(B, "B", "Paused", False)
    assert s.current() is None
    # becoming eligible later while it is the most recent player
    s.update(A, "A", "Playing", True)
    assert s.current() == A


def test_playing_but_unlisted_then_metadata_arrives():
    s = make((B, "B", "Paused", True), (A, "A", "Playing", False))
    assert s.current() == B
    s.update(A, "A", "Playing", True)  # metadata arrives, still Playing
    assert s.current() == A  # it entered Playing after B


def test_cycle_pins_next_in_stable_order():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True), (C, "C", "Paused", True))
    assert s.current() == A
    assert s.cycle() == B
    assert s.pinned == B and s.current() == B
    assert s.cycle() == C
    assert s.cycle() == A  # wraps
    assert s.eligible() == [A, B, C]


def test_pin_holds_while_nothing_else_starts_playing():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True))
    s.cycle()
    assert s.current() == B
    s.update(A, "A", "Playing", True)  # A keeps playing (metadata update) - not a new play
    assert s.current() == B
    s.update(B, "B", "Playing", True)  # the pinned player itself playing keeps the pin
    assert s.pinned == B


def test_another_player_starting_clears_pin():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True), (C, "C", "Paused", True))
    s.cycle()
    assert s.pinned == B
    s.update(C, "C", "Playing", True)
    assert s.pinned is None
    assert s.current() == C


def test_pause_spotify_then_play_firefox_switches_even_after_pressing_4():
    sp, ff = "org.mpris.MediaPlayer2.spotify", "org.mpris.MediaPlayer2.firefox.instance_1_262"
    s = make((sp, "Spotify", "Playing", True))
    s.cycle()  # user presses 4 with only Spotify open
    s.update(sp, "Spotify", "Paused", True)
    s.update(ff, "Mozilla firefox", "Paused", True)  # Firefox tab appears paused
    assert s.current() == sp
    s.update(ff, "Mozilla firefox", "Playing", True)  # video starts
    assert s.current() == ff


def test_cycle_skips_ineligible():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", False), (C, "C", "Paused", True))
    assert s.cycle() == C
    assert s.cycle() == A


def test_cycle_single_player_does_not_pin():
    s = make((A, "A", "Paused", True))
    assert s.cycle() is None
    assert s.pinned is None
    assert s.current() == A


def test_pin_cleared_when_player_disappears():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True))
    s.cycle()
    assert s.pinned == B
    s.remove(B)
    assert s.pinned is None
    assert s.current() == A


def test_pin_survives_losing_metadata_and_is_listed():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True))
    s.cycle()
    s.update(B, "B", "Stopped", False)
    assert s.current() == B
    assert s.eligible() == [A, B]


def test_removing_unpinned_player_keeps_pin():
    s = make((A, "A", "Playing", True), (B, "B", "Paused", True), (C, "C", "Paused", True))
    s.cycle()
    s.remove(C)
    assert s.pinned == B


def test_sync_adds_updates_and_removes():
    s = Selector()
    s.sync([(A, "A", "Paused", True), (B, "B", "Playing", True)])
    assert s.current() == B
    s.cycle()  # pins A (after B, wraps)
    assert s.pinned == A
    s.sync([(B, "B", "Playing", True)])
    assert s.pinned is None
    assert s.current() == B
    assert s.name_of(B) == "B" and s.name_of(A) is None


def test_stable_order_is_discovery_order_after_readd():
    s = make((A, "A", "Paused", True), (B, "B", "Paused", True))
    s.remove(A)
    s.update(A, "A", "Paused", True)
    assert s.eligible() == [B, A]


def test_readded_player_playing_counts_as_entering_playing():
    s = make((A, "A", "Playing", True), (B, "B", "Playing", True))
    assert s.current() == B
    s.remove(A)
    s.update(A, "A", "Playing", True)
    assert s.current() == A
