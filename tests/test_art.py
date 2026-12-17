"""Regression: http art must be read to EOF, not just the first buffered chunk."""

import asyncio

from aiohttp import web
from aiohttp.test_utils import TestServer

from tuxthing.art import ArtCache


async def test_http_art_streamed_in_chunks_is_complete():
    body = bytes(range(256)) * 1024  # 256 KiB, sent in slow chunks

    async def handler(request):
        resp = web.StreamResponse(headers={"Content-Type": "image/jpeg"})
        await resp.prepare(request)
        for i in range(0, len(body), 8192):
            await resp.write(body[i : i + 8192])
            await asyncio.sleep(0.001)
        await resp.write_eof()
        return resp

    app = web.Application()
    app.router.add_get("/a.jpg", handler)
    server = TestServer(app)
    await server.start_server()
    url = str(server.make_url("/a.jpg"))

    cache = ArtCache()
    try:
        cache.allow(url)
        result = await cache.get(url)
    finally:
        await cache.close()
        await server.close()

    assert result is not None
    data, ctype = result
    assert ctype == "image/jpeg"
    assert data == body
