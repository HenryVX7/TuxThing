"""Discord voice roster over the official client's local RPC IPC (SPEC v7).

Privacy rules (binding): never log or persist names, ids, channel names or tokens. Logs carry
only state transitions and error class names. Tokens live in the desktop keyring
(``secret-tool``, secret on stdin) or, failing that, in memory only.
"""

from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import json
import logging
import os
import random
import secrets
import shutil
import struct
import time
import uuid
from typing import Any, Awaitable, Callable

from . import __version__

log = logging.getLogger(__name__)

TOKEN_URL = "https://discord.com/api/v10/oauth2/token"
CDN_AVATAR = "https://cdn.discordapp.com/avatars/{uid}/{avatar}.png?size=128"
SCOPES = ["rpc", "identify"]

OP_HANDSHAKE, OP_FRAME, OP_CLOSE, OP_PING, OP_PONG = 0, 1, 2, 3, 4

READY_TIMEOUT = 25.0  # READY can take ~20 s while the client is busy
REQUEST_TIMEOUT = 10.0
SET_USER_TIMEOUT = 5.0
ACTION_TIMEOUT = 10.0  # self mute/deafen, leave, move, channel list
MAX_CHANNELS = 50
RECONNECT_GRACE = 10.0
BACKOFF_MIN, BACKOFF_MAX = 1.0, 30.0
REFRESH_MARGIN = 300.0  # refresh when the access token expires within 5 minutes
HTTP_TIMEOUT = 15.0
MAX_FRAME = 4 * 1024 * 1024

CHANNEL_KINDS = {2: "server", 1: "dm", 3: "group"}  # 13 (stage) and anything else: ignored
CHANNEL_EVENTS = ("VOICE_STATE_CREATE", "VOICE_STATE_UPDATE", "VOICE_STATE_DELETE",
                  "SPEAKING_START", "SPEAKING_STOP")

STATES = ("no_client", "needs_auth", "authorizing", "connected", "reconnecting", "error")

# v7.2 call controls the Car Thing may show. Discord's docs say RPC voice settings may be undone
# when the controlling app disconnects; on the official Linux client (2026-12-17) self mute and
# deafen applied, survived a disconnect + reconnect, and were not reverted, so they are on.
DEFAULT_CAPS = {"selfMute": True, "deafen": True, "leave": True, "move": True}


def _caps(base: dict, override: dict | None) -> dict:
    out = dict(base)
    for k, v in (override or {}).items():
        if k in out:
            out[k] = v is True
    return out

# http(url, form, headers) -> (status, parsed_json_or_None); raises on network errors.
HttpPost = Callable[[str, dict, dict], Awaitable[tuple[int, Any]]]


class DiscordError(Exception):
    """User-safe failure message (shown in Settings)."""


class _RpcError(Exception):
    def __init__(self, code: Any):
        super().__init__(f"rpc error {code}")
        self.code = code


class _NoClient(Exception):
    pass


class _Transient(Exception):
    pass


# --------------------------------------------------------------------------- helpers


def default_ipc_paths() -> list[str]:
    bases: list[str] = []
    for var in ("XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"):
        v = os.environ.get(var)
        if v and v not in bases:
            bases.append(v)
    if "/tmp" not in bases:
        bases.append("/tmp")
    paths = [os.path.join(b, f"discord-ipc-{i}") for b in bases for i in range(10)]
    # Flatpak / Snap builds put the socket in a subdirectory of the runtime dir.
    rt = os.environ.get("XDG_RUNTIME_DIR")
    if rt:
        for sub in ("app/com.discordapp.Discord", "snap.discord"):
            paths += [os.path.join(rt, sub, f"discord-ipc-{i}") for i in range(10)]
    return paths


def pkce_pair() -> tuple[str, str]:
    """(code_verifier, S256 code_challenge)."""
    verifier = secrets.token_urlsafe(64)  # 86 unreserved chars (RFC 7636: 43..128)
    digest = hashlib.sha256(verifier.encode("ascii")).digest()
    challenge = base64.urlsafe_b64encode(digest).decode("ascii").rstrip("=")
    return verifier, challenge


async def http_post_form(url: str, form: dict, headers: dict) -> tuple[int, Any]:
    """Default token-endpoint client (aiohttp)."""
    import aiohttp

    timeout = aiohttp.ClientTimeout(total=HTTP_TIMEOUT)
    async with aiohttp.ClientSession(timeout=timeout) as session:
        async with session.post(url, data=form, headers=headers) as resp:
            try:
                body = await resp.json(content_type=None)
            except (ValueError, aiohttp.ContentTypeError):
                body = None
            return resp.status, body


def _volume(value: Any, default: int = 100) -> int:
    """Per-person volume as an int 0..200 (Discord may send a float); ``default`` if missing/bad."""
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value != value:
        return default
    if value in (float("inf"), float("-inf")):
        return default
    return max(0, min(200, int(round(value))))


def _token_from(body: Any, old_refresh: str | None = None) -> dict | None:
    if not isinstance(body, dict) or not isinstance(body.get("access_token"), str):
        return None
    try:
        expires_in = float(body.get("expires_in") or 604800)
    except (TypeError, ValueError):
        expires_in = 604800.0
    return {
        "access_token": body["access_token"],
        "refresh_token": body.get("refresh_token") or old_refresh,
        "expires_at": time.time() + expires_in,
    }


# --------------------------------------------------------------------------- token store


class MemoryStore:
    keyring = False

    def __init__(self) -> None:
        self._tok: dict | None = None

    async def get(self) -> dict | None:
        return dict(self._tok) if self._tok else None

    async def set(self, token: dict) -> None:
        self._tok = dict(token)

    async def delete(self) -> None:
        self._tok = None


class TokenStore:
    """Desktop keyring via ``secret-tool`` (secret passed on stdin); memory fallback."""

    LABEL = "TuxThing Discord login"

    def __init__(self, client_id: str, *, secret_tool: str = "secret-tool", timeout: float = 30.0):
        self._attrs = ["service", "tuxthing", "kind", "discord-token", "client", str(client_id)]
        self._tool = secret_tool
        self._timeout = timeout
        self._mem: dict | None = None
        self._failed = False

    @property
    def keyring(self) -> bool:
        return not self._failed and shutil.which(self._tool) is not None

    async def _run(self, *args: str, stdin: bytes | None = None) -> tuple[int, bytes]:
        proc = await asyncio.create_subprocess_exec(
            self._tool, *args,
            stdin=asyncio.subprocess.PIPE if stdin is not None else asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            out, _ = await asyncio.wait_for(proc.communicate(stdin), self._timeout)
        except asyncio.TimeoutError:
            with contextlib.suppress(ProcessLookupError):
                proc.kill()
            await proc.wait()
            raise
        return proc.returncode or 0, out

    async def get(self) -> dict | None:
        if self._mem is not None:
            return dict(self._mem)
        if not self.keyring:
            return None
        try:
            rc, out = await self._run("lookup", *self._attrs)
        except (OSError, asyncio.TimeoutError) as e:
            log.warning("discord: keyring lookup failed (%s)", type(e).__name__)
            self._failed = True
            return None
        if rc != 0 or not out.strip():
            return None  # nothing stored
        try:
            tok = json.loads(out.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            log.warning("discord: stored login unreadable")
            return None
        if not isinstance(tok, dict):
            return None
        self._mem = tok
        return dict(tok)

    async def set(self, token: dict) -> None:
        self._mem = dict(token)
        if not self.keyring:
            return
        data = json.dumps(token).encode("utf-8")
        try:
            rc, _ = await self._run("store", f"--label={self.LABEL}", *self._attrs, stdin=data)
        except (OSError, asyncio.TimeoutError) as e:
            rc = -1
            log.warning("discord: keyring store failed (%s)", type(e).__name__)
        if rc != 0:
            log.warning("discord: keyring unavailable; keeping the login in memory only")
            self._failed = True

    async def delete(self) -> None:
        self._mem = None
        if shutil.which(self._tool) is None:
            return
        try:
            await self._run("clear", *self._attrs)
        except (OSError, asyncio.TimeoutError) as e:
            log.warning("discord: keyring clear failed (%s)", type(e).__name__)


# --------------------------------------------------------------------------- IPC


class _Conn:
    """One IPC connection: framing, handshake, PING/PONG, nonce-matched requests, events."""

    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter):
        self.reader = reader
        self.writer = writer
        self.on_event: Callable[[str, Any], None] | None = None
        self.closed = asyncio.Event()
        self.close_code: Any = None
        self._pending: dict[str, asyncio.Future] = {}
        self._task: asyncio.Task | None = None

    def _send(self, op: int, payload: bytes) -> None:
        self.writer.write(struct.pack("<II", op, len(payload)) + payload)

    def send(self, op: int, obj: Any) -> None:
        self._send(op, json.dumps(obj).encode("utf-8"))

    async def _read(self) -> tuple[int, bytes]:
        head = await self.reader.readexactly(8)
        op, length = struct.unpack("<II", head)
        if length > MAX_FRAME:
            raise ValueError("frame too large")
        return op, await self.reader.readexactly(length)

    @staticmethod
    def _decode(raw: bytes) -> Any:
        try:
            return json.loads(raw.decode("utf-8")) if raw else None
        except (ValueError, UnicodeDecodeError):
            return None

    async def handshake(self, client_id: str, timeout: float = READY_TIMEOUT) -> None:
        self.send(OP_HANDSHAKE, {"v": 1, "client_id": str(client_id)})
        await self.writer.drain()

        async def wait_ready() -> None:
            while True:
                op, raw = await self._read()
                if op == OP_PING:
                    self._send(OP_PONG, raw)
                    continue
                msg = self._decode(raw)
                if op == OP_CLOSE:
                    code = msg.get("code") if isinstance(msg, dict) else None
                    raise DiscordError(f"Discord refused the connection (code {code}); check the client ID.")
                if op == OP_FRAME and isinstance(msg, dict) and msg.get("evt") == "READY":
                    return

        await asyncio.wait_for(wait_ready(), timeout)
        self._task = asyncio.create_task(self._loop())

    async def _loop(self) -> None:
        try:
            while True:
                op, raw = await self._read()
                if op == OP_PING:
                    self._send(OP_PONG, raw)
                    continue
                msg = self._decode(raw)
                if op == OP_CLOSE:
                    self.close_code = msg.get("code") if isinstance(msg, dict) else None
                    return
                if op != OP_FRAME or not isinstance(msg, dict):
                    continue
                nonce = msg.get("nonce")
                fut = self._pending.pop(nonce, None) if nonce else None
                if fut is not None:
                    if not fut.done():
                        if msg.get("evt") == "ERROR":
                            data = msg.get("data") or {}
                            fut.set_exception(_RpcError(data.get("code") if isinstance(data, dict) else None))
                        else:
                            fut.set_result(msg.get("data"))
                    continue
                if msg.get("cmd") == "DISPATCH" and self.on_event is not None:
                    try:
                        self.on_event(str(msg.get("evt")), msg.get("data"))
                    except Exception as e:  # a handler bug must not kill the connection
                        log.warning("discord: event handler failed (%s)", type(e).__name__)
        except (asyncio.IncompleteReadError, ConnectionError, OSError, ValueError) as e:
            log.debug("discord: ipc read ended (%s)", type(e).__name__)
        finally:
            self._finish()

    def _finish(self) -> None:
        for fut in self._pending.values():
            if not fut.done():
                fut.set_exception(ConnectionError("ipc closed"))
        self._pending.clear()
        self.closed.set()
        with contextlib.suppress(Exception):
            self.writer.close()

    async def request(self, cmd: str, args: dict | None = None, *, evt: str | None = None,
                      timeout: float = REQUEST_TIMEOUT) -> Any:
        if self.closed.is_set():
            raise ConnectionError("ipc closed")
        nonce = str(uuid.uuid4())
        fut = asyncio.get_running_loop().create_future()
        self._pending[nonce] = fut
        frame: dict[str, Any] = {"cmd": cmd, "args": args or {}, "nonce": nonce}
        if evt:
            frame["evt"] = evt
        try:
            self.send(OP_FRAME, frame)
            await self.writer.drain()
            return await asyncio.wait_for(fut, timeout)
        finally:
            self._pending.pop(nonce, None)

    async def close(self) -> None:
        if self._task is not None and not self._task.done():
            self._task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await self._task
        self._finish()
        with contextlib.suppress(Exception):
            await self.writer.wait_closed()


# --------------------------------------------------------------------------- DiscordVoice


class DiscordVoice:
    def __init__(self, client_id: str, *, on_change: Callable[[], None] | None = None,
                 store: Any = None, http: HttpPost | None = None, ipc_paths: list[str] | None = None,
                 avatar_url: Callable[[str], str] | None = None, version: str = __version__,
                 grace: float = RECONNECT_GRACE, ready_timeout: float = READY_TIMEOUT,
                 backoff: tuple[float, float] = (BACKOFF_MIN, BACKOFF_MAX), caps: dict | None = None):
        self.client_id = str(client_id)
        self.on_change = on_change
        self.caps = _caps(DEFAULT_CAPS, caps)
        self._store = store if store is not None else TokenStore(self.client_id)
        self._http: HttpPost = http or http_post_form
        self._ipc_paths = ipc_paths
        self._avatar_url = avatar_url or (lambda u: u)
        self._ua = f"DiscordBot (https://github.com/HenryVX7/TuxThing, {version})"
        self._grace = grace
        self._ready_timeout = ready_timeout
        self._backoff = backoff

        self._state = "no_client"
        self._error: str | None = None
        self._authorizing = False
        self._bg_state: tuple[str, str | None] = ("no_client", None)

        self._token: dict | None = None
        self._token_loaded = False
        self._user_id: str | None = None

        self._conn: _Conn | None = None
        self._awaiting: tuple[_Conn, asyncio.Event] | None = None
        self._wake = asyncio.Event()
        self._grace_task: asyncio.Task | None = None
        self._tasks: set[asyncio.Task] = set()
        self._sync_lock = asyncio.Lock()
        self._sub_channel: str | None = None

        self._call: dict | None = None  # {"id", "kind", "channel", "guild"}
        self._people: dict[str, dict] = {}  # user id -> participant (insertion = join order)
        self._me = {"mute": False, "deaf": False}  # your self_mute / self_deaf
        self._me_server = (False, False)            # your server mute / deafen (kept out of _me)
        self._channels: tuple[str, set[str]] | None = None  # (call id, channel ids) from voice_channels()
        self._cdn: dict[str, str | None] = {}  # user id -> CDN avatar URL (to map it once)
        self._last_msg: dict | None = None

    # ------------------------------------------------------------------ public

    @property
    def keyring(self) -> bool:
        return bool(getattr(self._store, "keyring", False))

    def status(self) -> dict:
        return {"state": self._state, "inCall": self._call is not None and self._state == "connected",
                "error": self._error}

    def message(self) -> dict:
        status = {"connected": "connected", "reconnecting": "reconnecting"}.get(self._state, "off")
        call = None
        if status == "connected" and self._call is not None:
            call = {
                "kind": self._call["kind"],
                "channel": self._call["channel"] if self._call["kind"] == "server" else None,
                "participants": [dict(p) for p in self._people.values()],
                "me": dict(self._me),
            }
        return {"type": "discord", "status": status, "call": call}

    async def run(self) -> None:
        await self._load_token()
        lo, hi = self._backoff
        delay = lo
        try:
            while True:
                try:
                    conn = await self._open()
                except _NoClient:
                    self._on_unreachable()
                    await self._sleep_or_wake(delay)
                    delay = min(delay * 2, hi)
                    continue
                except DiscordError as e:
                    self._set_state("error", str(e))
                    await self._sleep_or_wake(delay)
                    delay = min(delay * 2, hi)
                    continue
                self._conn = conn
                authed = False
                try:
                    authed = await self._session(conn)
                except (ConnectionError, OSError, asyncio.TimeoutError, _RpcError) as e:
                    log.info("discord: connection lost (%s)", type(e).__name__)
                finally:
                    await self._drop_conn(conn)
                if authed:
                    delay = lo
                await self._sleep_or_wake(delay)
                delay = min(delay * 2, hi)
        finally:
            if self._conn is not None:
                await self._drop_conn(self._conn)
            self._cancel_grace()

    async def authorize(self, timeout: float = 120.0) -> None:
        if self._authorizing:
            raise DiscordError("Authorization is already in progress.")
        self._bg_state = (self._state, self._error)
        self._authorizing = True
        self._set_state("authorizing", force=True)
        own: _Conn | None = None
        try:
            conn = self._conn if self._conn is not None and not self._conn.closed.is_set() else None
            if conn is None:
                try:
                    own = conn = await self._open()
                except _NoClient:
                    raise DiscordError("Discord is not running.") from None
            verifier, challenge = pkce_pair()
            try:
                data = await conn.request("AUTHORIZE", {
                    "client_id": self.client_id, "scopes": SCOPES,
                    "code_challenge": challenge, "code_challenge_method": "S256",
                }, timeout=timeout)
            except asyncio.TimeoutError:
                raise DiscordError("Timed out waiting for approval in Discord.") from None
            except _RpcError:
                raise DiscordError("Authorization was cancelled or rejected in Discord.") from None
            except ConnectionError:
                raise DiscordError("Lost the connection to Discord.") from None
            code = data.get("code") if isinstance(data, dict) else None
            if not isinstance(code, str) or not code:
                raise DiscordError("Discord did not return an authorization code.")
            token = await self._exchange({"grant_type": "authorization_code", "client_id": self.client_id,
                                          "code": code, "code_verifier": verifier})
            awaiting = self._awaiting is not None and self._awaiting[0] is conn
            if own is not None or awaiting:
                try:
                    user_id = await self._authenticate(conn, token["access_token"])
                except _RpcError:
                    raise DiscordError("Discord rejected the new login.") from None
                except (ConnectionError, asyncio.TimeoutError):
                    raise DiscordError("Lost the connection to Discord.") from None
            await self._save_token(token)
            log.info("discord: authorized")
            self._authorizing = False
            if awaiting:
                self._user_id = user_id
                assert self._awaiting is not None
                self._awaiting[1].set()  # the run loop continues on this connection
                self._set_state("connected", force=True)
            else:
                state, err = self._bg_state
                if state in ("needs_auth", "authorizing", "error"):
                    state, err = "no_client", None
                self._set_state(state, err, force=True)
                self._wake.set()
        except DiscordError as e:
            log.info("discord: authorize failed (%s)", type(e).__name__)
            raise
        except Exception as e:
            log.warning("discord: authorize failed (%s)", type(e).__name__)
            raise DiscordError("Connecting to Discord failed.") from None
        finally:
            if own is not None:
                await own.close()
            if self._authorizing:
                self._authorizing = False
                state, err = self._bg_state
                if state == "authorizing":
                    state = "needs_auth"
                self._set_state(state, err, force=True)

    async def forget(self) -> None:
        self._token = None
        self._token_loaded = True
        self._user_id = None
        try:
            await self._store.delete()
        finally:
            self._cancel_grace()
            self._clear_call()
            self._set_state("needs_auth", force=True)
            conn = self._conn
            if conn is not None:
                await conn.close()
            self._wake.set()
            log.info("discord: login forgotten")

    async def set_user(self, user_id: str, *, volume: int | None = None, mute: bool | None = None,
                       timeout: float = SET_USER_TIMEOUT) -> None:
        """Your local volume (0..200) / local mute for one person in the current call."""
        uid = str(user_id)
        conn = self._conn
        if conn is None or conn.closed.is_set() or self._state != "connected" or self._call is None:
            raise DiscordError("Not connected to a Discord call.")
        p = self._people.get(uid)
        if p is None:
            raise DiscordError("That person is not in the call.")
        if p["self"] or uid == self._user_id:
            raise DiscordError("You can't change your own volume.")
        args: dict[str, Any] = {"user_id": uid}
        before: dict[str, Any] = {}
        if volume is not None:
            args["volume"] = _volume(volume, p["volume"])
            before["volume"] = p["volume"]
        if mute is not None:
            args["mute"] = bool(mute)
            before["localMute"] = p["localMute"]
        if len(args) == 1:
            return
        applied = {k: args["volume" if k == "volume" else "mute"] for k in before}
        p.update(applied)  # optimistic; Discord confirms with VOICE_STATE_UPDATE
        self._emit()
        try:
            data = await conn.request("SET_USER_VOICE_SETTINGS", args, timeout=timeout)
        except BaseException as e:
            cur = self._people.get(uid)
            if cur is not None and all(cur.get(k) == v for k, v in applied.items()):
                cur.update(before)  # nothing newer arrived: undo the optimistic change
                self._emit()
            if isinstance(e, _RpcError):
                log.info("discord: volume change refused (%s)", type(e).__name__)
                raise DiscordError("Discord refused the change.") from None
            if isinstance(e, asyncio.TimeoutError):
                log.info("discord: volume change timed out")
                raise DiscordError("Discord did not answer.") from None
            if isinstance(e, (ConnectionError, OSError)):
                raise DiscordError("Lost the connection to Discord.") from None
            raise
        cur = self._people.get(uid)
        if isinstance(data, dict) and cur is not None and not cur["self"]:
            if "volume" in data:
                cur["volume"] = _volume(data.get("volume"), cur["volume"])
            if isinstance(data.get("mute"), bool):
                cur["localMute"] = data["mute"]
            self._emit()

    # ------------------------------------------------------------------ call controls (v7.2)

    def _call_conn(self) -> _Conn:
        conn = self._conn
        if conn is None or conn.closed.is_set() or self._state != "connected" or self._call is None:
            raise DiscordError("Not connected to a Discord call.")
        return conn

    @staticmethod
    def _action_error(e: BaseException, what: str) -> BaseException:
        """Map a failed RPC request to a user-safe DiscordError (logs the class only)."""
        if isinstance(e, _RpcError):
            log.info("discord: %s refused (%s)", what, type(e).__name__)
            return DiscordError("Discord refused the change.")
        if isinstance(e, asyncio.TimeoutError):
            log.info("discord: %s timed out", what)
            return DiscordError("Discord did not answer.")
        if isinstance(e, (ConnectionError, OSError)):
            log.info("discord: %s failed (%s)", what, type(e).__name__)
            return DiscordError("Lost the connection to Discord.")
        return e

    def _apply_me(self, mute: bool | None = None, deaf: bool | None = None) -> None:
        if mute is not None:
            self._me["mute"] = bool(mute)
        if deaf is not None:
            self._me["deaf"] = bool(deaf)
        for p in self._people.values():
            if p["self"]:
                p["muted"] = self._me_server[0] or self._me["mute"]
                p["deafened"] = self._me_server[1] or self._me["deaf"]

    async def self_voice(self, *, mute: bool | None = None, deaf: bool | None = None,
                         timeout: float = ACTION_TIMEOUT) -> None:
        """Your own Discord mute / deafen (RPC SET_VOICE_SETTINGS)."""
        conn = self._call_conn()
        args: dict[str, Any] = {}
        if mute is not None:
            args["mute"] = bool(mute)
        if deaf is not None:
            args["deaf"] = bool(deaf)
        if not args:
            return
        before = dict(self._me)
        self._apply_me(args.get("mute"), args.get("deaf"))  # optimistic
        self._emit()
        try:
            data = await conn.request("SET_VOICE_SETTINGS", args, timeout=timeout)
        except BaseException as e:
            if all(self._me.get(k) == v for k, v in args.items()):
                self._apply_me(before["mute"], before["deaf"])
                self._emit()
            raise self._action_error(e, "voice settings change") from None
        if isinstance(data, dict):
            self._apply_me(data["mute"] if isinstance(data.get("mute"), bool) else None,
                           data["deaf"] if isinstance(data.get("deaf"), bool) else None)
            self._emit()

    async def leave(self, timeout: float = ACTION_TIMEOUT) -> None:
        """Leave the current voice call (RPC SELECT_VOICE_CHANNEL with no channel)."""
        conn = self._call_conn()
        try:
            await conn.request("SELECT_VOICE_CHANNEL", {"channel_id": None}, timeout=timeout)
        except BaseException as e:
            raise self._action_error(e, "leave") from None
        log.info("discord: left the call")
        self._spawn(self._sync_channel(conn))

    async def voice_channels(self, timeout: float = ACTION_TIMEOUT) -> list[dict]:
        """Other voice channels (type 2) of the current server, for move()."""
        conn = self._call_conn()
        call = self._call
        assert call is not None
        if call["kind"] != "server" or not call.get("guild"):
            raise DiscordError("Only server voice calls can move.")
        try:
            data = await conn.request("GET_CHANNELS", {"guild_id": call["guild"]}, timeout=timeout)
        except BaseException as e:
            raise self._action_error(e, "channel list") from None
        raw = data.get("channels") if isinstance(data, dict) else None
        out: list[dict] = []
        for ch in raw if isinstance(raw, list) else []:
            if not isinstance(ch, dict) or ch.get("type") != 2 or ch.get("id") is None:
                continue
            cid = str(ch["id"])
            if cid == call["id"] or any(c["id"] == cid for c in out):
                continue
            name = ch.get("name")
            out.append({"id": cid, "name": str(name)[:100] if name else "Voice channel"})
            if len(out) >= MAX_CHANNELS:
                break
        if self._call is call:
            self._channels = (call["id"], {c["id"] for c in out})
        return out

    async def move(self, channel_id: str, timeout: float = ACTION_TIMEOUT) -> None:
        """Move to another voice channel of the current server (only ids from voice_channels())."""
        conn = self._call_conn()
        call = self._call
        assert call is not None
        cid = str(channel_id)
        known = self._channels
        if call["kind"] != "server" or known is None or known[0] != call["id"] or cid not in known[1]:
            raise DiscordError("That channel is not available.")
        try:
            await conn.request("SELECT_VOICE_CHANNEL", {"channel_id": cid, "force": True}, timeout=timeout)
        except BaseException as e:
            raise self._action_error(e, "move") from None
        log.info("discord: moved to another channel")
        self._spawn(self._sync_channel(conn))

    # ------------------------------------------------------------------ state

    def _set_state(self, state: str, error: str | None = None, *, force: bool = False) -> None:
        if self._authorizing and not force:
            self._bg_state = (state, error)
            return
        old = self._state
        self._state = state
        self._error = error if state == "error" else None
        if old != state:
            log.info("discord: state %s -> %s", old, state)
        self._emit()

    def _emit(self) -> None:
        msg = self.message()
        if msg == self._last_msg:
            return
        self._last_msg = msg
        if self.on_change is not None:
            try:
                self.on_change()
            except Exception as e:
                log.warning("discord: on_change failed (%s)", type(e).__name__)

    def _current_state(self) -> str:
        return self._bg_state[0] if self._authorizing else self._state

    def _on_unreachable(self) -> None:
        cur = self._current_state()
        if cur == "reconnecting" and self._grace_task is not None:
            return  # still within the grace period
        self._set_state("no_client" if self._token else "needs_auth")

    def _on_lost(self) -> None:
        cur = self._current_state()
        had_call = self._call is not None
        self._clear_call()
        if cur == "connected" and had_call and self._grace > 0:
            self._set_state("reconnecting")
            self._cancel_grace()
            self._grace_task = asyncio.create_task(self._grace_timer())
        elif cur in ("connected", "needs_auth", "authorizing"):
            self._set_state("no_client" if self._token else "needs_auth")

    async def _grace_timer(self) -> None:
        try:
            await asyncio.sleep(self._grace)
        except asyncio.CancelledError:
            return
        self._grace_task = None
        if self._current_state() == "reconnecting":
            self._set_state("no_client" if self._token else "needs_auth")

    def _cancel_grace(self) -> None:
        t, self._grace_task = self._grace_task, None
        if t is not None and t is not asyncio.current_task():
            t.cancel()

    async def _sleep_or_wake(self, delay: float) -> None:
        with contextlib.suppress(asyncio.TimeoutError):
            await asyncio.wait_for(self._wake.wait(), delay)
        self._wake.clear()

    # ------------------------------------------------------------------ tokens

    async def _load_token(self) -> None:
        if self._token_loaded:
            return
        try:
            tok = await self._store.get()
        except Exception as e:
            log.warning("discord: reading the stored login failed (%s)", type(e).__name__)
            tok = None
        self._token = tok if isinstance(tok, dict) and tok.get("access_token") else None
        self._token_loaded = True

    async def _save_token(self, token: dict) -> None:
        self._token = token
        self._token_loaded = True
        try:
            await self._store.set(token)
        except Exception as e:
            log.warning("discord: storing the login failed (%s)", type(e).__name__)

    async def _drop_token(self) -> None:
        self._token = None
        try:
            await self._store.delete()
        except Exception as e:
            log.warning("discord: deleting the login failed (%s)", type(e).__name__)

    async def _post(self, form: dict) -> tuple[int, Any]:
        headers = {"User-Agent": self._ua, "Content-Type": "application/x-www-form-urlencoded"}
        return await self._http(TOKEN_URL, form, headers)

    async def _exchange(self, form: dict) -> dict:
        try:
            status, body = await self._post(form)
        except Exception as e:
            log.warning("discord: token exchange failed (%s)", type(e).__name__)
            raise DiscordError("Could not reach discord.com.") from None
        token = _token_from(body) if status == 200 else None
        if token is None:
            log.warning("discord: token exchange failed (HTTP %s)", status)
            raise DiscordError(f"Discord refused the login (HTTP {status}).")
        return token

    async def _usable_token(self, force_refresh: bool = False) -> dict | None:
        tok = self._token
        if not tok or not tok.get("access_token"):
            return None
        try:
            expires_at = float(tok.get("expires_at") or 0)
        except (TypeError, ValueError):
            expires_at = 0.0
        if not force_refresh and expires_at - time.time() > REFRESH_MARGIN:
            return tok
        refresh = tok.get("refresh_token")
        if not refresh:
            await self._drop_token()
            return None
        try:
            status, body = await self._post({"grant_type": "refresh_token", "client_id": self.client_id,
                                             "refresh_token": refresh})
        except Exception as e:
            log.warning("discord: token refresh failed (%s)", type(e).__name__)
            raise _Transient() from None
        new = _token_from(body, refresh) if status == 200 else None
        if new is None:
            log.warning("discord: token refresh failed (HTTP %s)", status)
            await self._drop_token()
            return None
        await self._save_token(new)
        log.info("discord: token refreshed")
        return new

    # ------------------------------------------------------------------ connection

    async def _open(self) -> _Conn:
        paths = self._ipc_paths if self._ipc_paths is not None else default_ipc_paths()
        for path in paths:
            if not os.path.exists(path):
                continue
            try:
                reader, writer = await asyncio.open_unix_connection(path)
            except OSError:
                continue
            conn = _Conn(reader, writer)
            try:
                await conn.handshake(self.client_id, self._ready_timeout)
            except DiscordError:
                await conn.close()
                raise
            except (OSError, asyncio.TimeoutError, asyncio.IncompleteReadError, ValueError) as e:
                log.info("discord: handshake failed (%s)", type(e).__name__)
                await conn.close()
                continue
            except BaseException:
                await conn.close()
                raise
            return conn
        raise _NoClient()

    async def _drop_conn(self, conn: _Conn) -> None:
        for t in list(self._tasks):
            t.cancel()
        self._tasks.clear()
        await conn.close()
        if self._conn is conn:
            self._conn = None
            self._sub_channel = None
            self._awaiting = None
            self._on_lost()

    async def _authenticate(self, conn: _Conn, access_token: str) -> str | None:
        data = await conn.request("AUTHENTICATE", {"access_token": access_token})
        user = data.get("user") if isinstance(data, dict) else None
        uid = user.get("id") if isinstance(user, dict) else None
        return str(uid) if uid is not None else None

    async def _session(self, conn: _Conn) -> bool:
        """Runs one IPC connection until it closes. Returns True if it got authenticated."""
        conn.on_event = lambda evt, data: self._on_event(conn, evt, data)
        authed = False
        try:
            tok = await self._usable_token()
            if tok is not None:
                try:
                    self._user_id = await self._authenticate(conn, tok["access_token"])
                    authed = True
                except _RpcError:
                    log.info("discord: stored login rejected")
                    tok = await self._usable_token(force_refresh=True)
                    if tok is not None:
                        try:
                            self._user_id = await self._authenticate(conn, tok["access_token"])
                            authed = True
                        except _RpcError:
                            await self._drop_token()
        except _Transient:
            self._set_state("error", "Could not reach discord.com to renew the login.")
            return False
        if not authed:
            self._cancel_grace()
            self._clear_call()
            self._set_state("needs_auth")
            evt = asyncio.Event()
            self._awaiting = (conn, evt)
            waiters = [asyncio.create_task(conn.closed.wait()), asyncio.create_task(evt.wait())]
            try:
                await asyncio.wait(waiters, return_when=asyncio.FIRST_COMPLETED)
            finally:
                for w in waiters:
                    w.cancel()
                self._awaiting = None
            if conn.closed.is_set() or not evt.is_set():
                return False
        self._cancel_grace()
        self._set_state("connected")
        await conn.request("SUBSCRIBE", {}, evt="VOICE_CHANNEL_SELECT")
        self._spawn(self._sync_channel(conn))
        await conn.closed.wait()
        return True

    def _spawn(self, coro) -> None:
        t = asyncio.create_task(coro)
        self._tasks.add(t)
        t.add_done_callback(self._tasks.discard)

    # ------------------------------------------------------------------ roster

    def _on_event(self, conn: _Conn, evt: str, data: Any) -> None:
        if conn is not self._conn:
            return
        if evt == "VOICE_CHANNEL_SELECT":
            self._spawn(self._sync_channel(conn))
            return
        if self._call is None or not isinstance(data, dict):
            return
        cid = data.get("channel_id")
        if cid is not None and str(cid) != self._call["id"]:
            return  # late event from a channel we left
        if evt in ("VOICE_STATE_CREATE", "VOICE_STATE_UPDATE"):
            if self._upsert(data):
                self._emit()
        elif evt == "VOICE_STATE_DELETE":
            user = data.get("user") if isinstance(data.get("user"), dict) else {}
            if self._people.pop(str(user.get("id")), None) is not None:
                self._emit()
        elif evt in ("SPEAKING_START", "SPEAKING_STOP"):
            p = self._people.get(str(data.get("user_id")))
            if p is not None:
                p["speaking"] = evt == "SPEAKING_START"
                self._emit()

    def _upsert(self, vs: dict) -> bool:
        user = vs.get("user")
        if not isinstance(user, dict) or user.get("id") is None:
            return False
        uid = str(user["id"])
        state = vs.get("voice_state") if isinstance(vs.get("voice_state"), dict) else {}
        name = vs.get("nick") or user.get("global_name") or user.get("username") or "?"
        old = self._people.get(uid)
        avatar_hash = user.get("avatar")
        avatar = None
        cdn = CDN_AVATAR.format(uid=uid, avatar=avatar_hash) if avatar_hash else None
        if cdn is not None:
            if old is not None and self._cdn.get(uid) == cdn:
                avatar = old["avatarUrl"]
            else:
                try:
                    avatar = self._avatar_url(cdn)
                except Exception as e:
                    log.warning("discord: avatar mapping failed (%s)", type(e).__name__)
        is_self = self._user_id is not None and uid == self._user_id
        # Top-level ``volume`` / ``mute`` are *your* settings for this person (local volume, local
        # mute); ``voice_state.mute`` is a server mute and goes into ``muted`` with self_mute.
        if is_self:
            volume, local_mute = 100, False
            self._me = {"mute": bool(state.get("self_mute")), "deaf": bool(state.get("self_deaf"))}
            self._me_server = (bool(state.get("mute")), bool(state.get("deaf")))
        else:
            volume = _volume(vs.get("volume"), old["volume"] if old is not None else 100)
            lm = vs.get("mute")
            local_mute = (bool(old["localMute"]) if old is not None else False) if lm is None else bool(lm)
        p = {
            "id": uid,
            "name": str(name),
            "avatarUrl": avatar,
            "self": is_self,
            "muted": bool(state.get("mute") or state.get("self_mute")),
            "deafened": bool(state.get("deaf") or state.get("self_deaf")),
            "speaking": bool(old["speaking"]) if old is not None else False,
            "volume": volume,
            "localMute": local_mute,
        }
        if old is not None:
            old.update(p)
        else:
            self._people[uid] = p
        self._cdn[uid] = cdn
        return True

    def _clear_call(self) -> None:
        if self._call is None and not self._people:
            return
        self._call = None
        self._people = {}
        self._cdn = {}
        self._channels = None
        self._me = {"mute": False, "deaf": False}
        self._emit()

    async def _sync_channel(self, conn: _Conn) -> None:
        try:
            async with self._sync_lock:
                if conn is not self._conn:
                    return
                data = await conn.request("GET_SELECTED_VOICE_CHANNEL", {})
                kind = None
                cid = None
                if isinstance(data, dict) and data.get("id") is not None:
                    kind = CHANNEL_KINDS.get(data.get("type"))
                    cid = str(data["id"])
                if kind is None:
                    cid = None
                if self._sub_channel is not None and self._sub_channel != cid:
                    old, self._sub_channel = self._sub_channel, None
                    for evt in CHANNEL_EVENTS:
                        with contextlib.suppress(_RpcError, asyncio.TimeoutError):
                            await conn.request("UNSUBSCRIBE", {"channel_id": old}, evt=evt)
                if cid is None:
                    self._clear_call()
                    return
                if self._call is None or self._call["id"] != cid:
                    self._call = None
                    self._people = {}
                    self._cdn = {}
                    self._channels = None
                states = data.get("voice_states") if isinstance(data.get("voice_states"), list) else []
                seen = set()
                for vs in states:
                    if isinstance(vs, dict) and self._upsert(vs):
                        seen.add(str(vs["user"]["id"]))
                for uid in [u for u in self._people if u not in seen]:
                    del self._people[uid]
                name = data.get("name") if kind == "server" else None
                guild = data.get("guild_id") if kind == "server" else None
                self._call = {"id": cid, "kind": kind, "channel": str(name) if name else None,
                              "guild": str(guild) if guild is not None else None}
                self._emit()
                if self._sub_channel != cid:
                    for evt in CHANNEL_EVENTS:
                        await conn.request("SUBSCRIBE", {"channel_id": cid}, evt=evt)
                    self._sub_channel = cid
        except (ConnectionError, asyncio.TimeoutError, _RpcError) as e:
            log.info("discord: channel sync failed (%s)", type(e).__name__)


# --------------------------------------------------------------------------- MockVoice


class MockVoice:
    """Fictional call with cycling (overlapping) speakers for desktop previews/screenshots."""

    PEOPLE = [
        # name, muted, deafened, your volume for them
        ("Robin", False, False, 100),
        ("Sam Okafor", False, False, 100),
        ("Kai", True, False, 70),
        ("Jules", False, False, 130),
        ("Morgan Vale", False, False, 100),
        ("Tess", True, True, 85),
        ("Noor", False, False, 100),
        ("Rowan Pike", False, False, 155),
    ]
    CHANNELS = ["Late Night Lounge", "Game Room", "Study Hall", "Quiet Corner"]

    def __init__(self, client_id: str = "0", *, on_change: Callable[[], None] | None = None,
                 store: Any = None, http: Any = None, ipc_paths: Any = None,
                 avatar_url: Any = None, version: str = __version__,
                 tick: float = 0.25, seed: int | None = None, people: int = 8,
                 kind: str = "server", channel: str = "Late Night Lounge", rejoin: float = 5.0,
                 caps: dict | None = None):
        self.client_id = str(client_id)
        self.on_change = on_change
        self.keyring = False
        self.caps = _caps({k: True for k in DEFAULT_CAPS}, caps)
        self._rejoin = rejoin
        self._in_call = True
        self._back_at: float | None = None  # monotonic time the demo call rejoins after leave()
        self._me = {"mute": False, "deaf": False}
        self._tick = tick
        self._rng = random.Random(seed)
        self._kind = kind
        self._channel = channel
        self._state = "connected"
        self._floor: dict | None = None   # who holds the conversation now
        self._last: dict | None = None
        self._wait = 0                     # ticks left for the current turn / gap
        self._chime: dict[str, int] = {}   # id -> ticks left of a short interjection
        self._people = [
            {"id": f"mock-{i + 1}", "name": n, "avatarUrl": None, "self": i == 0,
             "muted": m, "deafened": d, "speaking": False,
             "volume": 100 if i == 0 else v, "localMute": False}
            for i, (n, m, d, v) in enumerate(self.PEOPLE[:max(1, min(people, len(self.PEOPLE)))])
        ]

    def status(self) -> dict:
        return {"state": self._state, "inCall": self._state == "connected" and self._in_call, "error": None}

    def message(self) -> dict:
        if self._state != "connected":
            return {"type": "discord", "status": "off", "call": None}
        if not self._in_call:
            return {"type": "discord", "status": "connected", "call": None}
        return {"type": "discord", "status": "connected", "call": {
            "kind": self._kind,
            "channel": self._channel if self._kind == "server" else None,
            "participants": [dict(p) for p in self._people],
            "me": dict(self._me),
        }}

    def step(self) -> None:
        """Advance the fake conversation by one tick (``tick`` seconds).

        Roughly how a small call sounds: one person holds the floor for a few
        seconds, a short gap, then someone else (or the same person) goes on.
        Now and then someone chimes in over them, and sometimes everyone is
        quiet for a while."""
        if not self._in_call:
            return
        rng = self._rng
        ticks = lambda lo, hi: max(1, round(rng.uniform(lo, hi) / self._tick))  # noqa: E731
        can = [p for p in self._people if not p["muted"] and not p["deafened"]]
        before = [p["speaking"] for p in self._people]
        # chime-ins run out on their own
        for p in can:
            left = self._chime.get(p["id"], 0)
            if left:
                self._chime[p["id"]] = left - 1
                if left == 1 and p is not self._floor:
                    p["speaking"] = False
        if self._wait > 0:
            self._wait -= 1
        elif self._floor is not None:
            self._floor["speaking"] = False
            self._floor = None
            self._wait = ticks(4, 10) if rng.random() < 0.15 else ticks(0.3, 2.5)
        elif can:
            prev = self._last
            others = [p for p in can if p is not prev] or can
            nxt = prev if prev in can and rng.random() < 0.2 else rng.choice(others)
            nxt["speaking"] = True
            self._floor = self._last = nxt
            self._wait = ticks(1.2, 6)
        if self._floor is not None and rng.random() < 0.05 * self._tick / 0.25:
            quiet = [p for p in can if not p["speaking"]]
            if quiet:
                q = rng.choice(quiet)
                q["speaking"] = True
                self._chime[q["id"]] = ticks(0.4, 1.4)
        if [p["speaking"] for p in self._people] != before:
            self._changed()

    def _changed(self) -> None:
        if self.on_change is not None:
            try:
                self.on_change()
            except Exception as e:
                log.warning("discord mock: on_change failed (%s)", type(e).__name__)

    async def run(self) -> None:
        self._changed()
        while True:
            await asyncio.sleep(self._tick)
            if self._state == "connected":
                self.rejoin_due()
                self.step()

    def rejoin_due(self, now: float | None = None) -> bool:
        """After leave(), the demo call comes back once ``rejoin`` seconds have passed."""
        if self._in_call or self._back_at is None:
            return False
        if (time.monotonic() if now is None else now) < self._back_at:
            return False
        self._in_call = True
        self._back_at = None
        self._changed()
        return True

    def _quiet(self) -> None:
        self._floor = None
        self._wait = 0
        self._chime.clear()
        for p in self._people:
            p["speaking"] = False

    def _require_call(self) -> None:
        if self._state != "connected" or not self._in_call:
            raise DiscordError("Not connected to a Discord call.")

    async def self_voice(self, *, mute: bool | None = None, deaf: bool | None = None) -> None:
        self._require_call()
        before = dict(self._me)
        if mute is not None:
            self._me["mute"] = bool(mute)
        if deaf is not None:
            self._me["deaf"] = bool(deaf)
        me = self._people[0]
        me["muted"], me["deafened"] = self._me["mute"], self._me["deaf"]
        if me["muted"] or me["deafened"]:
            me["speaking"] = False
            if self._floor is me:
                self._floor = None
                self._wait = 0
        if self._me != before:
            self._changed()

    async def leave(self) -> None:
        self._require_call()
        self._in_call = False
        self._quiet()
        self._back_at = time.monotonic() + self._rejoin
        self._changed()

    def _channel_list(self) -> list[dict]:
        return [{"id": f"mock-ch-{i + 1}", "name": n} for i, n in enumerate(self.CHANNELS)]

    async def voice_channels(self) -> list[dict]:
        self._require_call()
        if self._kind != "server":
            raise DiscordError("Only server voice calls can move.")
        return [c for c in self._channel_list() if c["name"] != self._channel]

    async def move(self, channel_id: str) -> None:
        self._require_call()
        if self._kind != "server":
            raise DiscordError("Only server voice calls can move.")
        ch = next((c for c in self._channel_list() if c["id"] == str(channel_id)), None)
        if ch is None or ch["name"] == self._channel:
            raise DiscordError("That channel is not available.")
        self._channel = ch["name"]
        self._changed()

    async def authorize(self, timeout: float = 120.0) -> None:
        self._state = "connected"
        self._in_call = True
        self._back_at = None
        self._changed()

    async def set_user(self, user_id: str, *, volume: int | None = None, mute: bool | None = None) -> None:
        self._require_call()
        p = next((x for x in self._people if x["id"] == str(user_id)), None)
        if p is None:
            raise DiscordError("That person is not in the call.")
        if p["self"]:
            raise DiscordError("You can't change your own volume.")
        before = (p["volume"], p["localMute"])
        if volume is not None:
            p["volume"] = _volume(volume, p["volume"])
        if mute is not None:
            p["localMute"] = bool(mute)
        if (p["volume"], p["localMute"]) != before:
            self._changed()

    async def forget(self) -> None:
        self._state = "needs_auth"
        self._floor = None
        self._chime.clear()
        for p in self._people:
            p["speaking"] = False
        self._changed()
