import asyncio

from tuxthing.lyrics import Lyrics, parse_lrc, pick_best

# Typical lrclib.net syncedLyrics (two-digit hundredths, blank instrumental marker lines).
LRCLIB_SAMPLE = """[00:17.12] I feel your breath upon my neck
[00:20.45] A soft caress as cold as death
[00:24.88] 
[00:41.02] (Ooh) Every night
[01:05.70] I'm in the fire
"""

# Classic "karaoke" LRC: metadata header, repeated chorus with several tags per line, CRLF.
CLASSIC_SAMPLE = (
    "[ti:Example Song]\r\n[ar:Some Artist]\r\n[al:Some Album]\r\n[by:someone]\r\n[length: 03:20]\r\n"
    "[re:www.megalobiz.com/lrc/maker]\r\n[ve:v1.2.3]\r\n\r\n"
    "[00:10.00][01:10.00][02:10.00]La la la chorus\r\n"
    "[00:20.50]Verse one\r\n"
    "[01:20.50] [02:20.50] Spaced tags\r\n"
)


def test_lrclib_sample():
    lines = parse_lrc(LRCLIB_SAMPLE)
    assert lines == [
        {"t": 17120, "text": "I feel your breath upon my neck"},
        {"t": 20450, "text": "A soft caress as cold as death"},
        {"t": 41020, "text": "(Ooh) Every night"},
        {"t": 65700, "text": "I'm in the fire"},
    ]


def test_multiple_tags_metadata_and_crlf():
    lines = parse_lrc(CLASSIC_SAMPLE)
    assert [l["t"] for l in lines] == [10000, 20500, 70000, 80500, 130000, 140500]
    assert [l["text"] for l in lines] == [
        "La la la chorus", "Verse one", "La la la chorus", "Spaced tags", "La la la chorus", "Spaced tags",
    ]


def test_timestamp_precisions():
    lines = parse_lrc("[00:05]no fraction\n[00:06.5]tenths\n[00:07.25]hundredths\n[00:08.125]millis\n[01:02:50]colon frac\n")
    assert [l["t"] for l in lines] == [5000, 6500, 7250, 8125, 62500]


def test_offset_tag_positive_shifts_earlier():
    lines = parse_lrc("[offset:+500]\n[00:10.00]a\n[00:00.20]b\n")
    assert lines == [{"t": 0, "text": "b"}, {"t": 9500, "text": "a"}]
    lines = parse_lrc("[offset:-250]\n[00:10.00]a\n")
    assert lines == [{"t": 10250, "text": "a"}]


def test_enhanced_word_tags_stripped_and_sorted():
    lines = parse_lrc("[00:30.00]<00:30.00>Hello <00:30.50>world\n[00:01.00]first\n")
    assert lines == [{"t": 1000, "text": "first"}, {"t": 30000, "text": "Hello world"}]


def test_empty_and_garbage():
    assert parse_lrc("") == []
    assert parse_lrc(None) == []
    assert parse_lrc("just some plain lyrics\nno tags at all") == []


def test_pick_best_prefers_synced_matching_title_and_duration():
    results = [
        {"trackName": "Love Affair", "artistName": "UMI", "duration": 191, "syncedLyrics": None},
        {"trackName": "Love Affair", "artistName": "UMI", "duration": 250, "syncedLyrics": "[00:01.00]x"},
        {"trackName": "Love Affair", "artistName": "UMI", "duration": 190, "syncedLyrics": "[00:01.00]y"},
        {"trackName": "Other", "artistName": "UMI", "duration": 191, "syncedLyrics": "[00:01.00]z"},
    ]
    assert pick_best(results, "Love Affair", "UMI", 190.96)["syncedLyrics"].endswith("y")
    assert pick_best(results[:1], "Love Affair", "UMI", 191) is None
    assert pick_best([results[3]], "Love Affair", "UMI", 191) is None  # unrelated song


class FakeApi:
    def __init__(self, get=None, search=None, delay=0.0, fail=False):
        self.get_resp = get if get is not None else (404, None)
        self.search_resp = search if search is not None else (200, [])
        self.calls = []
        self.delay = delay
        self.fail = fail

    async def __call__(self, url, params):
        self.calls.append((url.rsplit("/", 1)[-1], dict(params)))
        if self.delay:
            await asyncio.sleep(self.delay)
        if self.fail:
            raise OSError("network down")
        return self.get_resp if url.endswith("/get") else self.search_resp


async def test_get_hit():
    api = FakeApi(get=(200, {"syncedLyrics": "[00:01.00]hi", "plainLyrics": "hi"}))
    ly = Lyrics(fetch_json=api)
    status, lines = await ly.get("Song", "Artist", "Album", 200.4)
    assert (status, lines) == ("ok", [{"t": 1000, "text": "hi"}])
    name, params = api.calls[0]
    assert name == "get"
    assert params == {"track_name": "Song", "artist_name": "Artist", "album_name": "Album", "duration": "200"}
    # cached: no second request
    assert await ly.get("Song", "Artist", "Album", 200.4) == ("ok", [{"t": 1000, "text": "hi"}])
    assert len(api.calls) == 1


async def test_plain_only_falls_back_to_search_then_none_cached():
    api = FakeApi(get=(200, {"syncedLyrics": None, "plainLyrics": "x"}), search=(200, []))
    ly = Lyrics(fetch_json=api)
    assert await ly.get("Song", "Artist", "Album", 100) == ("none", None)
    assert [c[0] for c in api.calls] == ["get", "search"]
    assert await ly.get("Song", "Artist", "Album", 100) == ("none", None)
    assert len(api.calls) == 2  # "none" is cached
    assert ly.peek("Song", "Artist", "Album", 100) == ("none", None)


async def test_search_fallback_when_get_404_or_missing_fields():
    api = FakeApi(search=(200, [{"trackName": "Song", "artistName": "Artist", "duration": 100, "syncedLyrics": "[00:02.00]s"}]))
    ly = Lyrics(fetch_json=api)
    assert (await ly.get("Song", "Artist", "", None))[0] == "ok"
    assert [c[0] for c in api.calls] == ["search"]  # no album/duration -> skip /get
    assert api.calls[0][1] == {"track_name": "Song", "artist_name": "Artist"}


async def test_network_error_is_error_and_not_cached():
    api = FakeApi(fail=True)
    ly = Lyrics(fetch_json=api)
    assert await ly.get("Song", "Artist", "Album", 100) == ("error", None)
    assert ly.peek("Song", "Artist", "Album", 100) is None
    api.fail = False
    api.get_resp = (200, {"syncedLyrics": "[00:01.00]ok"})
    assert (await ly.get("Song", "Artist", "Album", 100))[0] == "ok"


async def test_server_error_is_error():
    api = FakeApi(get=(500, None), search=(503, None))
    ly = Lyrics(fetch_json=api)
    assert (await ly.get("S", "A", "B", 10))[0] == "error"


async def test_concurrent_requests_deduplicated():
    api = FakeApi(get=(200, {"syncedLyrics": "[00:01.00]hi"}), delay=0.05)
    ly = Lyrics(fetch_json=api)
    r = await asyncio.gather(*(ly.get("S", "A", "B", 10) for _ in range(5)))
    assert all(x[0] == "ok" for x in r)
    assert len(api.calls) == 1


async def test_lru_eviction():
    api = FakeApi(get=(200, {"syncedLyrics": "[00:01.00]hi"}))
    ly = Lyrics(fetch_json=api, cache_max=2)
    for t in ("a", "b", "c"):
        await ly.get(t, "A", "B", 10)
    assert ly.peek("a", "A", "B", 10) is None
    assert ly.peek("c", "A", "B", 10) is not None


async def test_no_title_is_none_without_request():
    api = FakeApi()
    ly = Lyrics(fetch_json=api)
    assert await ly.get("", "A") == ("none", None)
    assert api.calls == []
