"""Album-art proxy: allow-list of player-reported URLs + in-memory fetch cache."""

from __future__ import annotations

import asyncio
import logging
import mimetypes
from collections import OrderedDict
from pathlib import Path
from typing import Awaitable, Callable
from urllib.parse import unquote, urlsplit

from . import config

log = logging.getLogger(__name__)

MAX_BYTES = 15 * 1024 * 1024
FETCH_TIMEOUT = 10.0

# fetcher(url) -> (body, content_type) or None
Fetcher = Callable[[str], Awaitable[tuple[bytes, str] | None]]


def sniff_content_type(data: bytes, fallback: str = "application/octet-stream") -> str:
    if data[:3] == b"\xff\xd8\xff":
        return "image/jpeg"
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return "image/png"
    if data[:6] in (b"GIF87a", b"GIF89a"):
        return "image/gif"
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return "image/webp"
    head = data[:256].lstrip().lower()
    if head.startswith(b"<svg") or (head.startswith(b"<?xml") and b"<svg" in data[:1024].lower()):
        return "image/svg+xml"
    return fallback


def _read_file(path: Path) -> bytes | None:
    try:
        if not path.is_file() or path.stat().st_size > MAX_BYTES:
            return None
        return path.read_bytes()
    except OSError:
        return None



def _host(url: str) -> str:
    """For logs: the host only (Discord avatar paths contain user ids)."""
    try:
        return urlsplit(url).hostname or "?"
    except ValueError:
        return "?"

class ArtCache:
    def __init__(
        self,
        allow_max: int = config.ART_ALLOW_MAX,
        cache_max: int = config.ART_CACHE_MAX,
        http_fetcher: Fetcher | None = None,
    ) -> None:
        self._allowed: OrderedDict[str, None] = OrderedDict()
        self._cache: OrderedDict[str, tuple[bytes, str]] = OrderedDict()
        self._inflight: dict[str, asyncio.Future] = {}
        self.allow_max = allow_max
        self.cache_max = cache_max
        self._http_fetcher = http_fetcher
        self._session = None

    # ------------------------------------------------------------ allow-list
    def allow(self, url: str) -> None:
        if not url:
            return
        self._allowed[url] = None
        self._allowed.move_to_end(url)
        while len(self._allowed) > self.allow_max:
            old, _ = self._allowed.popitem(last=False)
            self._cache.pop(old, None)

    def is_allowed(self, url: str) -> bool:
        return url in self._allowed

    # ---------------------------------------------------------------- fetch
    async def get(self, url: str) -> tuple[bytes, str] | None:
        """Return (body, content_type) for an allowed URL, or None."""
        if not self.is_allowed(url):
            return None
        hit = self._cache.get(url)
        if hit is not None:
            self._cache.move_to_end(url)
            return hit
        fut = self._inflight.get(url)
        if fut is None:
            fut = asyncio.ensure_future(self._load(url))
            self._inflight[url] = fut
            fut.add_done_callback(lambda _f: self._inflight.pop(url, None))
        try:
            result = await asyncio.shield(fut)
        except Exception as e:
            log.debug("art fetch failed for %s: %s", _host(url), type(e).__name__)
            return None
        if result is not None and self.is_allowed(url):
            self._cache[url] = result
            self._cache.move_to_end(url)
            while len(self._cache) > self.cache_max:
                self._cache.popitem(last=False)
        return result

    async def _load(self, url: str) -> tuple[bytes, str] | None:
        scheme = urlsplit(url).scheme.lower()
        if scheme == "file":
            path = Path(unquote(urlsplit(url).path))
            data = await asyncio.to_thread(_read_file, path)
            if data is None:
                return None
            guessed = mimetypes.guess_type(path.name)[0] or "application/octet-stream"
            return data, sniff_content_type(data, guessed)
        if scheme in ("http", "https"):
            fetch = self._http_fetcher or self._fetch_http
            return await fetch(url)
        return None

    async def _fetch_http(self, url: str) -> tuple[bytes, str] | None:
        import aiohttp

        if self._session is None or self._session.closed:
            self._session = aiohttp.ClientSession(
                timeout=aiohttp.ClientTimeout(total=FETCH_TIMEOUT),
                headers={"User-Agent": "tuxthing"},
            )
        async with self._session.get(url) as resp:
            if resp.status != 200:
                log.debug("art %s -> HTTP %s", _host(url), resp.status)
                return None
            # StreamReader.read(n) returns only what's buffered so far, so read until EOF (capped).
            chunks: list[bytes] = []
            total = 0
            async for chunk in resp.content.iter_chunked(64 * 1024):
                total += len(chunk)
                if total > MAX_BYTES:
                    return None
                chunks.append(chunk)
            data = b"".join(chunks)
            ctype = resp.headers.get("Content-Type", "").split(";")[0].strip()
            if not ctype.startswith("image/"):
                ctype = sniff_content_type(data)
            return data, ctype

    async def close(self) -> None:
        if self._session is not None and not self._session.closed:
            await self._session.close()
