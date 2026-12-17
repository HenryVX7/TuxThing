"""Synced lyrics from lrclib.net (+ LRC parser and an in-memory LRU cache)."""

from __future__ import annotations

import asyncio
import logging
import re
import unicodedata
from collections import OrderedDict
from typing import Any, Awaitable, Callable

from . import config

log = logging.getLogger(__name__)

# fetch_json(url, params) -> (http_status, parsed_json_or_None). Raises on network errors.
FetchJson = Callable[[str, dict], Awaitable[tuple[int, Any]]]

OK, NONE, ERROR, LOADING = "ok", "none", "error", "loading"

# ---------------------------------------------------------------- LRC parsing
_TIME_TAG = re.compile(r"\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]")
_OFFSET_TAG = re.compile(r"^\s*\[offset:\s*([+-]?\d+)\s*\]\s*$", re.I)
_WORD_TAG = re.compile(r"<\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?>")  # enhanced LRC word timing


def _tag_ms(m: re.Match) -> int:
    minutes, seconds, frac = int(m.group(1)), int(m.group(2)), m.group(3)
    ms = 0
    if frac:
        ms = int(frac) * (10 ** (3 - len(frac)))  # "5"->500, "52"->520, "523"->523
    return (minutes * 60 + seconds) * 1000 + ms


def parse_lrc(text: str) -> list[dict]:
    """Parse LRC into ``[{"t": ms, "text": str}]`` sorted by time.

    Supports several leading time tags per line, ``[mm:ss]``, ``[mm:ss.x]``,
    ``[mm:ss.xx]``, ``[mm:ss.xxx]`` (and ``:`` as fraction separator), an
    optional ``[offset:±ms]`` tag (positive = lyrics earlier), strips enhanced
    ``<mm:ss.xx>`` word tags, and skips empty and metadata (``[ar:…]``) lines.
    """
    if not text:
        return []
    offset = 0
    entries: list[tuple[int, int, str]] = []
    seq = 0
    for raw in text.replace("\r\n", "\n").replace("\r", "\n").split("\n"):
        line = raw.strip().lstrip("﻿")
        if not line:
            continue
        mo = _OFFSET_TAG.match(line)
        if mo:
            offset = int(mo.group(1))
            continue
        times = []
        pos = 0
        while True:
            m = _TIME_TAG.match(line, pos)
            if m is None:
                # allow whitespace between tags: "[00:01.00] [00:05.00] text"
                j = pos
                while j < len(line) and line[j] in " \t":
                    j += 1
                if times and j != pos and _TIME_TAG.match(line, j):
                    pos = j
                    continue
                break
            times.append(_tag_ms(m))
            pos = m.end()
        if not times:
            continue  # metadata ([ar:], [ti:], [length:], ...) or untimed text
        lyric = _WORD_TAG.sub("", line[pos:]).strip()
        lyric = re.sub(r"\s{2,}", " ", lyric)
        if not lyric:
            continue
        for t in times:
            entries.append((t, seq, lyric))
            seq += 1
    entries.sort()
    return [{"t": max(0, t - offset), "text": s} for t, _, s in entries]


# ------------------------------------------------------------------- matching
def _norm(s: str) -> str:
    s = unicodedata.normalize("NFKD", s or "").casefold()
    s = re.sub(r"\s*[\(\[].*?[\)\]]", "", s)  # "(feat. x)", "[Remastered]"
    s = re.sub(r"\s+-\s+.*$", "", s)  # "Song - 2011 Remaster"
    return re.sub(r"[^\w]+", "", s)


def pick_best(results: list, title: str, artist: str, duration_s: float | None) -> dict | None:
    """Best search result that has syncedLyrics."""
    best, best_score = None, None
    nt, na = _norm(title), _norm(artist.split(",")[0] if artist else "")
    for r in results:
        if not isinstance(r, dict) or not r.get("syncedLyrics"):
            continue
        score = 0.0
        rt, ra = _norm(r.get("trackName") or ""), _norm(r.get("artistName") or "")
        if rt != nt:
            score += 50 if (nt and (nt in rt or rt in nt)) else 200
        if na and na not in ra:
            score += 100
        d = r.get("duration")
        if duration_s and isinstance(d, (int, float)):
            score += min(abs(d - duration_s), 60)
        else:
            score += 30
        if best_score is None or score < best_score:
            best, best_score = r, score
    if best is not None and best_score is not None and best_score >= 200:
        return None  # nothing plausibly the same song
    return best


# --------------------------------------------------------------------- client
class Lyrics:
    def __init__(
        self,
        fetch_json: FetchJson | None = None,
        api: str = config.LYRICS_API,
        cache_max: int = config.LYRICS_CACHE_MAX,
        timeout: float = config.LYRICS_TIMEOUT_S,
    ) -> None:
        self._fetch_json = fetch_json
        self.api = api.rstrip("/")
        self.cache_max = cache_max
        self.timeout = timeout
        self._cache: OrderedDict[tuple, tuple[str, list | None]] = OrderedDict()
        self._inflight: dict[tuple, asyncio.Future] = {}
        self._session = None

    @staticmethod
    def cache_key(title: str, artist: str, album: str, duration_s: float | None) -> tuple:
        return (title.casefold(), artist.casefold(), album.casefold(), round(duration_s) if duration_s else None)

    def peek(self, title: str, artist: str, album: str, duration_s: float | None):
        """Cached (status, lines) or None. Never fetches."""
        key = self.cache_key(title, artist, album, duration_s)
        hit = self._cache.get(key)
        if hit is not None:
            self._cache.move_to_end(key)
        return hit

    async def get(self, title: str, artist: str, album: str = "", duration_s: float | None = None):
        """-> (status, lines|None) with status "ok" | "none" | "error". ok/none are cached."""
        if not title:
            return NONE, None
        key = self.cache_key(title, artist, album, duration_s)
        hit = self.peek(title, artist, album, duration_s)
        if hit is not None:
            return hit
        fut = self._inflight.get(key)
        if fut is None:
            fut = asyncio.ensure_future(self._lookup(title, artist, album, duration_s))
            self._inflight[key] = fut
            fut.add_done_callback(lambda _f: self._inflight.pop(key, None))
        try:
            result = await asyncio.shield(fut)
        except Exception as e:
            log.warning("lyrics lookup failed for %s - %s: %s", artist, title, e)
            return ERROR, None
        if result[0] in (OK, NONE):
            self._cache[key] = result
            self._cache.move_to_end(key)
            while len(self._cache) > self.cache_max:
                self._cache.popitem(last=False)
        return result

    async def _fetch(self, path: str, params: dict) -> tuple[int, Any]:
        url = f"{self.api}/{path}"
        fetch = self._fetch_json or self._http_fetch_json
        return await asyncio.wait_for(fetch(url, params), self.timeout + 1)

    async def _lookup(self, title: str, artist: str, album: str, duration_s: float | None):
        errored = False
        # 1) exact /get (needs all four fields)
        if title and artist and album and duration_s:
            try:
                status, data = await self._fetch(
                    "get",
                    {
                        "track_name": title,
                        "artist_name": artist,
                        "album_name": album,
                        "duration": str(int(round(duration_s))),
                    },
                )
                if status == 200 and isinstance(data, dict):
                    lines = parse_lrc(data.get("syncedLyrics") or "")
                    if lines:
                        return OK, lines
                elif status != 404:
                    errored = True
            except Exception as e:
                log.debug("lrclib get failed: %s", e)
                errored = True
        # 2) /search fallback
        params = {"track_name": title}
        if artist:
            params["artist_name"] = artist
        try:
            status, data = await self._fetch("search", params)
        except Exception as e:
            log.debug("lrclib search failed: %s", e)
            return ERROR, None
        if status != 200 or not isinstance(data, list):
            return (ERROR, None) if (status >= 500 or status == 0 or errored) else (NONE, None)
        best = pick_best(data, title, artist, duration_s)
        if best is not None:
            lines = parse_lrc(best.get("syncedLyrics") or "")
            if lines:
                return OK, lines
        return NONE, None

    async def _http_fetch_json(self, url: str, params: dict) -> tuple[int, Any]:
        import aiohttp

        if self._session is None or self._session.closed:
            self._session = aiohttp.ClientSession(
                timeout=aiohttp.ClientTimeout(total=self.timeout),
                headers={"User-Agent": config.USER_AGENT},
            )
        async with self._session.get(url, params=params) as resp:
            if resp.status != 200:
                return resp.status, None
            return resp.status, await resp.json(content_type=None)

    async def close(self) -> None:
        for f in list(self._inflight.values()):
            f.cancel()
        if self._session is not None and not self._session.closed:
            await self._session.close()
