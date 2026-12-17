import asyncio
import base64
import contextlib
import hashlib
import json
import logging
import os
import struct
import tempfile
import time

import pytest

from tuxthing.discord import (
    CHANNEL_EVENTS,
    DiscordError,
    DiscordVoice,
    MemoryStore,
    MockVoice,
    TokenStore,
)

CLIENT_ID = "123456789"
SELF_ID = "1001"
OTHER_ID = "1002"
THIRD_ID = "1003"
CHANNEL_A = "5001"
CHANNEL_B = "5002"
# sensitive strings that must never show up in logs
SECRETS = ["Selfie Name", "Backroom Two", "Text Lobby", "5003", "5004", "Other Person", "Third Wheel", "Nicky", "General Chat", "Secret DM Title",
           "Backroom", "acc-1", "acc-2", "ref-1", "ref-2", "code-xyz", SELF_ID, OTHER_ID, THIRD_ID,
           CHANNEL_A, CHANNEL_B, "avhash"]


def vstate(uid, name, *, nick=None, avatar=None, mute=False, self_mute=False, deaf=False, self_deaf=False,
           volume=100, local_mute=False):
    return {
        "nick": nick,
        "mute": local_mute,
        "volume": volume,
        "pan": {"left": 1.0, "right": 1.0},
        "voice_state": {"mute": mute, "self_mute": self_mute, "deaf": deaf, "self_deaf": self_deaf,
                        "suppress": False},
        "user": {"id": uid, "username": name.lower().replace(" ", ""), "global_name": name, "avatar": avatar},
    }


def channel(cid=CHANNEL_A, type_=2, name="General Chat", states=None):
    return {"id": cid, "name": name, "type": type_, "guild_id": "9" if type_ == 2 else None,
            "voice_states": states if states is not None else [
                vstate(SELF_ID, "Selfie Name", avatar="avhash"),
                vstate(OTHER_ID, "Other Person", nick="Nicky", self_mute=True, deaf=True),
            ]}


class FakeDiscord:
    def __init__(self, path):
        self.path = path
        self.server = None
        self.writers = []
        self.received = []  # (cmd, evt, args)
        self.channel = None
        self.valid_tokens = {"acc-1", "acc-2"}
        self.authorize_error = False
        self.pongs = []
        self.handshakes = []
        self.set_user_error = None  # error code to answer SET_USER_VOICE_SETTINGS with
        self.set_user_delay = 0.0
        self.set_user_silent = False  # never answer (timeout)
        self.action_error = None  # error code for SET_VOICE_SETTINGS / SELECT_VOICE_CHANNEL / GET_CHANNELS
        self.guild_channels = []  # GET_CHANNELS answer

    async def start(self):
        self.server = await asyncio.start_unix_server(self._handle, self.path)

    async def stop(self):
        if self.server is not None:
            self.server.close()
            self.server = None
        for w in self.writers:
            w.close()
        self.writers = []
        with contextlib.suppress(FileNotFoundError):
            os.unlink(self.path)

    def _send(self, writer, op, obj):
        raw = json.dumps(obj).encode()
        writer.write(struct.pack("<II", op, len(raw)) + raw)

    async def _read(self, reader):
        op, n = struct.unpack("<II", await reader.readexactly(8))
        return op, json.loads(await reader.readexactly(n))

    async def _handle(self, reader, writer):
        try:
            op, hs = await self._read(reader)
            assert op == 0
            self.handshakes.append(hs)
            self.writers.append(writer)
            self._send(writer, 1, {"cmd": "DISPATCH", "evt": "READY", "data": {"v": 1}})
            while True:
                op, msg = await self._read(reader)
                if op == 4:
                    self.pongs.append(msg)
                    continue
                cmd, evt, args, nonce = msg.get("cmd"), msg.get("evt"), msg.get("args"), msg.get("nonce")
                self.received.append((cmd, evt, args))
                reply = {"cmd": cmd, "nonce": nonce, "evt": None, "data": None}
                if cmd == "AUTHORIZE":
                    if self.authorize_error:
                        reply.update(evt="ERROR", data={"code": 5000, "message": "denied"})
                    else:
                        reply["data"] = {"code": "code-xyz"}
                elif cmd == "AUTHENTICATE":
                    if args.get("access_token") in self.valid_tokens:
                        reply["data"] = {"user": {"id": SELF_ID, "username": "selfiename"}}
                    else:
                        reply.update(evt="ERROR", data={"code": 4009, "message": "Invalid token"})
                elif cmd == "GET_SELECTED_VOICE_CHANNEL":
                    reply["data"] = self.channel
                elif cmd in ("SUBSCRIBE", "UNSUBSCRIBE"):
                    reply.update(evt=evt, data={"evt": evt})
                elif cmd == "SET_USER_VOICE_SETTINGS":
                    if self.set_user_silent:
                        continue
                    if self.set_user_delay:
                        await asyncio.sleep(self.set_user_delay)
                    if self.set_user_error is not None:
                        reply.update(evt="ERROR", data={"code": self.set_user_error, "message": "nope"})
                    else:
                        reply["data"] = {"user_id": args["user_id"], "pan": {"left": 1.0, "right": 1.0},
                                         "volume": args.get("volume", 100), "mute": args.get("mute", False)}
                elif cmd in ("SET_VOICE_SETTINGS", "SELECT_VOICE_CHANNEL", "GET_CHANNELS") and self.action_error:
                    reply.update(evt="ERROR", data={"code": self.action_error, "message": "nope"})
                elif cmd == "SET_VOICE_SETTINGS":
                    reply["data"] = {"mute": args.get("mute", False), "deaf": args.get("deaf", False),
                                     "input": {}, "output": {}}
                elif cmd == "GET_CHANNELS":
                    reply["data"] = {"channels": self.guild_channels}
                elif cmd == "SELECT_VOICE_CHANNEL":
                    cid = args.get("channel_id")
                    if cid is None:
                        self.channel = None
                    else:
                        ch = next(c for c in self.guild_channels if c["id"] == cid)
                        self.channel = channel(cid=cid, name=ch["name"])
                    reply["data"] = self.channel
                    self._send(writer, 1, reply)
                    self._send(writer, 1, {"cmd": "DISPATCH", "evt": "VOICE_CHANNEL_SELECT",
                                           "data": {"channel_id": cid}})
                    await writer.drain()
                    continue
                self._send(writer, 1, reply)
                await writer.drain()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass

    async def push(self, evt, data):
        for w in self.writers:
            self._send(w, 1, {"cmd": "DISPATCH", "evt": evt, "data": data})
            await w.drain()

    async def ping(self, payload):
        for w in self.writers:
            self._send(w, 3, payload)
            await w.drain()

    def cmds(self, cmd):
        return [r for r in self.received if r[0] == cmd]


class FakeHttp:
    def __init__(self):
        self.calls = []
        self.responses = {
            "authorization_code": (200, {"access_token": "acc-1", "refresh_token": "ref-1", "expires_in": 604800}),
            "refresh_token": (200, {"access_token": "acc-2", "refresh_token": "ref-2", "expires_in": 604800}),
        }

    async def __call__(self, url, form, headers):
        self.calls.append((url, dict(form), dict(headers)))
        return self.responses[form["grant_type"]]


async def until(pred, timeout=3.0):
    deadline = time.monotonic() + timeout
    while not pred():
        if time.monotonic() > deadline:
            raise AssertionError("condition not met in time")
        await asyncio.sleep(0.01)


@pytest.fixture
def sock_path():
    # unix socket paths are limited to ~107 bytes; pytest's tmp_path can be long
    d = tempfile.mkdtemp(prefix="tt-dc-")
    yield os.path.join(d, "discord-ipc-0")
    with contextlib.suppress(OSError):
        os.unlink(os.path.join(d, "discord-ipc-0"))
    os.rmdir(d)


@pytest.fixture
async def fake(sock_path):
    f = FakeDiscord(sock_path)
    await f.start()
    yield f
    await f.stop()


def good_token(**kw):
    t = {"access_token": "acc-1", "refresh_token": "ref-1", "expires_at": time.time() + 86400}
    t.update(kw)
    return t


class Harness:
    def __init__(self, fake, token=None, grace=0.3, **kw):
        self.fake = fake
        self.store = MemoryStore()
        self.store._tok = token
        self.http = FakeHttp()
        self.changes = 0

        def on_change():
            self.changes += 1

        self.voice = DiscordVoice(CLIENT_ID, on_change=on_change, store=self.store, http=self.http,
                                  ipc_paths=[fake.path], avatar_url=lambda u: "/art?u=" + u,
                                  version="9.9", grace=grace, backoff=(0.05, 0.2), **kw)
        self.task = None

    async def __aenter__(self):
        self.task = asyncio.create_task(self.voice.run())
        return self

    async def __aexit__(self, *exc):
        self.task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await self.task

    def state(self):
        return self.voice.status()["state"]

    def call(self):
        return self.voice.message()["call"]


async def test_authorize_flow_pkce_and_no_redirect(fake):
    fake.channel = channel()
    async with Harness(fake) as h:
        await until(lambda: h.state() == "needs_auth")
        assert not fake.cmds("AUTHORIZE")
        await h.voice.authorize(timeout=5)
        await until(lambda: h.state() == "connected")

        (_, _, args), = fake.cmds("AUTHORIZE")
        assert args["client_id"] == CLIENT_ID
        assert args["scopes"] == ["rpc", "identify"]
        assert args["code_challenge_method"] == "S256"
        assert "redirect_uri" not in args

        (url, form, headers), = h.http.calls
        assert url == "https://discord.com/api/v10/oauth2/token"
        assert "redirect_uri" not in form
        assert form["grant_type"] == "authorization_code"
        assert form["client_id"] == CLIENT_ID and form["code"] == "code-xyz"
        digest = hashlib.sha256(form["code_verifier"].encode()).digest()
        assert base64.urlsafe_b64encode(digest).decode().rstrip("=") == args["code_challenge"]
        assert 43 <= len(form["code_verifier"]) <= 128
        assert headers["User-Agent"] == "DiscordBot (https://github.com/HenryVX7/TuxThing, 9.9)"

        stored = h.store._tok
        assert stored["access_token"] == "acc-1" and stored["refresh_token"] == "ref-1"
        assert stored["expires_at"] > time.time() + 600000
        assert [a for _, _, a in fake.cmds("AUTHENTICATE")] == [{"access_token": "acc-1"}]
        await until(lambda: h.call() is not None)
        assert fake.handshakes == [{"v": 1, "client_id": CLIENT_ID}]  # authorize reused run()'s connection


async def test_authorize_rejected_raises_and_stays_needs_auth(fake):
    fake.authorize_error = True
    async with Harness(fake) as h:
        await until(lambda: h.state() == "needs_auth")
        with pytest.raises(DiscordError):
            await h.voice.authorize(timeout=5)
        assert h.state() == "needs_auth"
        assert h.store._tok is None and not h.http.calls


async def test_authorize_without_client(sock_path):
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[sock_path])
    with pytest.raises(DiscordError, match="not running"):
        await v.authorize(timeout=1)


async def test_authorize_with_own_connection(fake):
    # run() is not connected (not even started): authorize opens and validates its own connection
    store = MemoryStore()
    v = DiscordVoice(CLIENT_ID, store=store, http=FakeHttp(), ipc_paths=[fake.path])
    await v.authorize(timeout=5)
    assert store._tok["access_token"] == "acc-1"
    assert fake.cmds("AUTHENTICATE")
    assert v.status()["state"] != "authorizing"


async def test_stored_token_startup_never_authorizes(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.state() == "connected")
        await until(lambda: h.call() is not None)
        assert not fake.cmds("AUTHORIZE")
        assert not h.http.calls


async def test_refresh_near_expiry(fake):
    async with Harness(fake, token=good_token(expires_at=time.time() + 10)) as h:
        await until(lambda: h.state() == "connected")
        (_, form, _), = h.http.calls
        assert form == {"grant_type": "refresh_token", "client_id": CLIENT_ID, "refresh_token": "ref-1"}
        assert h.store._tok["access_token"] == "acc-2"
        assert fake.cmds("AUTHENTICATE")[-1][2] == {"access_token": "acc-2"}


async def test_refresh_failure_needs_auth(fake):
    async with Harness(fake, token=good_token(expires_at=time.time() - 5)) as h:
        h.http.responses["refresh_token"] = (401, {"error": "invalid_client"})
        await until(lambda: h.state() == "needs_auth")
        assert not fake.cmds("AUTHORIZE")
        assert not fake.cmds("AUTHENTICATE")
        assert h.store._tok is None


async def test_rejected_token_refreshes_once(fake):
    fake.valid_tokens = {"acc-2"}
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.state() == "connected")
        assert [a["access_token"] for _, _, a in fake.cmds("AUTHENTICATE")] == ["acc-1", "acc-2"]


async def test_roster_speaking_mute_and_on_change(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        await until(lambda: len(fake.cmds("SUBSCRIBE")) == 1 + len(CHANNEL_EVENTS))
        subs = {(e, a.get("channel_id")) for _, e, a in fake.cmds("SUBSCRIBE")}
        assert ("VOICE_CHANNEL_SELECT", None) in subs
        assert all((e, CHANNEL_A) in subs for e in CHANNEL_EVENTS)

        msg = h.voice.message()
        assert msg["type"] == "discord" and msg["status"] == "connected"
        call = msg["call"]
        assert call["kind"] == "server" and call["channel"] == "General Chat"
        me, other = call["participants"]
        assert me == {"id": SELF_ID, "name": "Selfie Name", "self": True, "muted": False, "deafened": False,
                      "speaking": False, "volume": 100, "localMute": False,
                      "avatarUrl": f"/art?u=https://cdn.discordapp.com/avatars/{SELF_ID}/avhash.png?size=128"}
        assert other["name"] == "Nicky" and other["self"] is False
        assert other["muted"] is True and other["deafened"] is True and other["avatarUrl"] is None
        assert h.voice.status() == {"state": "connected", "inCall": True, "error": None}

        before = h.changes
        await fake.push("SPEAKING_START", {"user_id": OTHER_ID, "channel_id": CHANNEL_A})
        await until(lambda: h.call()["participants"][1]["speaking"])
        assert h.changes == before + 1

        await fake.push("VOICE_STATE_CREATE", vstate(THIRD_ID, "Third Wheel"))
        await until(lambda: len(h.call()["participants"]) == 3)
        assert [p["id"] for p in h.call()["participants"]] == [SELF_ID, OTHER_ID, THIRD_ID]

        # update keeps order and speaking flag; mute = mute or self_mute; deaf = deaf or self_deaf
        await fake.push("VOICE_STATE_UPDATE", vstate(OTHER_ID, "Other Person", nick="Nicky"))
        await until(lambda: not h.call()["participants"][1]["muted"])
        p = h.call()["participants"][1]
        assert p["speaking"] is True and p["deafened"] is False
        await fake.push("VOICE_STATE_UPDATE", vstate(SELF_ID, "Selfie Name", avatar="avhash", mute=True,
                                                     self_deaf=True))
        await until(lambda: h.call()["participants"][0]["muted"])
        assert h.call()["participants"][0]["deafened"] is True

        await fake.push("SPEAKING_STOP", {"user_id": OTHER_ID, "channel_id": CHANNEL_A})
        await until(lambda: not h.call()["participants"][1]["speaking"])
        # late speaking event from another channel is ignored
        await fake.push("SPEAKING_START", {"user_id": OTHER_ID, "channel_id": CHANNEL_B})
        await fake.push("VOICE_STATE_DELETE", vstate(OTHER_ID, "Other Person"))
        await until(lambda: len(h.call()["participants"]) == 2)
        assert [p["id"] for p in h.call()["participants"]] == [SELF_ID, THIRD_ID]
        assert not any(p["speaking"] for p in h.call()["participants"])

        # PING is answered with PONG carrying the same payload
        await fake.ping({"hello": 7})
        await until(lambda: fake.pongs == [{"hello": 7}])

        # leaving the call
        fake.channel = None
        await fake.push("VOICE_CHANNEL_SELECT", {"channel_id": None})
        await until(lambda: h.call() is None)
        assert h.voice.message()["status"] == "connected"
        assert h.voice.status()["inCall"] is False
        unsubs = {(e, a.get("channel_id")) for _, e, a in fake.cmds("UNSUBSCRIBE")}
        assert all((e, CHANNEL_A) in unsubs for e in CHANNEL_EVENTS)


async def test_channel_switch_unsubscribes_old(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None and len(fake.cmds("SUBSCRIBE")) == 6)
        fake.channel = channel(CHANNEL_B, name="Backroom", states=[vstate(THIRD_ID, "Third Wheel"),
                                                                    vstate(SELF_ID, "Selfie Name")])
        await fake.push("VOICE_CHANNEL_SELECT", {"channel_id": CHANNEL_B, "guild_id": "9"})
        await until(lambda: h.call()["channel"] == "Backroom" and len(fake.cmds("SUBSCRIBE")) == 11)
        assert [p["id"] for p in h.call()["participants"]] == [THIRD_ID, SELF_ID]
        unsubs = {(e, a.get("channel_id")) for _, e, a in fake.cmds("UNSUBSCRIBE")}
        assert unsubs == {(e, CHANNEL_A) for e in CHANNEL_EVENTS}
        new_subs = {(e, a.get("channel_id")) for _, e, a in fake.cmds("SUBSCRIBE")[6:]}
        assert new_subs == {(e, CHANNEL_B) for e in CHANNEL_EVENTS}
        # unsubscribes happened before the new subscriptions
        idx = [i for i, r in enumerate(fake.received) if r[0] in ("SUBSCRIBE", "UNSUBSCRIBE")]
        kinds = [fake.received[i][0] for i in idx][6:]
        assert kinds == ["UNSUBSCRIBE"] * 5 + ["SUBSCRIBE"] * 5


@pytest.mark.parametrize("type_,kind", [(1, "dm"), (3, "group")])
async def test_private_calls_have_no_channel_name(fake, type_, kind):
    fake.channel = channel(type_=type_, name="Secret DM Title")
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        assert h.call()["kind"] == kind
        assert h.call()["channel"] is None
        assert "Secret DM Title" not in json.dumps(h.voice.message())


async def test_stage_channel_ignored(fake):
    fake.channel = channel(type_=13, name="Stage")
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.state() == "connected" and fake.cmds("GET_SELECTED_VOICE_CHANNEL"))
        await asyncio.sleep(0.1)
        assert h.call() is None
        assert [e for _, e, _ in fake.cmds("SUBSCRIBE")] == ["VOICE_CHANNEL_SELECT"]


async def test_disconnect_mid_call_grace_then_no_client(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token(), grace=0.4) as h:
        await until(lambda: h.call() is not None)
        await fake.stop()
        await until(lambda: h.state() == "reconnecting", timeout=1)
        assert h.voice.message() == {"type": "discord", "status": "reconnecting", "call": None}
        await asyncio.sleep(0.2)
        assert h.state() == "reconnecting"  # still within the grace
        await until(lambda: h.state() == "no_client", timeout=2)
        assert h.voice.message() == {"type": "discord", "status": "off", "call": None}


async def test_disconnect_mid_call_comes_back(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token(), grace=5) as h:
        await until(lambda: h.call() is not None)
        await fake.stop()
        await until(lambda: h.state() == "reconnecting", timeout=1)
        await fake.start()
        await until(lambda: h.state() == "connected" and h.call() is not None, timeout=3)


async def test_disconnect_without_call_is_no_client(fake):
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.state() == "connected")
        await fake.stop()
        await until(lambda: h.state() == "no_client", timeout=1)


async def test_forget(fake):
    fake.channel = channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        await h.voice.forget()
        assert h.state() == "needs_auth" and h.call() is None and h.store._tok is None
        await asyncio.sleep(0.3)
        assert h.state() == "needs_auth"
        assert not fake.cmds("AUTHORIZE")


async def test_no_client_without_socket(sock_path):
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[sock_path],
                     backoff=(0.05, 0.1))
    v._store._tok = good_token()
    t = asyncio.create_task(v.run())
    try:
        await until(lambda: v.status()["state"] == "no_client" and v._token_loaded)
        assert v.message()["status"] == "off"
    finally:
        t.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await t


async def test_no_names_ids_or_tokens_in_logs(fake, caplog):
    caplog.set_level(logging.DEBUG)
    fake.channel = channel()
    async with Harness(fake, grace=0.2) as h:
        await until(lambda: h.state() == "needs_auth")
        await h.voice.authorize(timeout=5)
        await until(lambda: h.call() is not None)
        await fake.push("SPEAKING_START", {"user_id": OTHER_ID, "channel_id": CHANNEL_A})
        await fake.push("VOICE_STATE_CREATE", vstate(THIRD_ID, "Third Wheel"))
        fake.channel = channel(CHANNEL_B, name="Backroom")
        await fake.push("VOICE_CHANNEL_SELECT", {"channel_id": CHANNEL_B})
        await until(lambda: h.call()["channel"] == "Backroom")
        await fake.stop()
        await until(lambda: h.state() == "no_client", timeout=2)
    text = caplog.text
    assert "state" in text  # transitions are logged
    for s in SECRETS:
        assert s not in text, s


# ---------------------------------------------------------------- TokenStore


async def test_token_store_falls_back_to_memory_without_secret_tool():
    st = TokenStore(CLIENT_ID, secret_tool="definitely-not-a-real-secret-tool")
    assert st.keyring is False
    assert await st.get() is None
    await st.set({"access_token": "acc-1"})
    assert await st.get() == {"access_token": "acc-1"}
    await st.delete()
    assert await st.get() is None


def _fake_secret_tool(tmp_path, fail_store=False):
    db = tmp_path / "db.json"
    argv_log = tmp_path / "argv.log"
    script = tmp_path / "secret-tool"
    script.write_text(f"""#!/bin/sh
echo "$@" >> {argv_log}
case "$1" in
  store) {"exit 1" if fail_store else f"cat > {db}"} ;;
  lookup) [ -f {db} ] && cat {db} || exit 1 ;;
  clear) rm -f {db} ;;
esac
""")
    script.chmod(0o755)
    return str(script), db, argv_log


async def test_token_store_uses_secret_tool_with_stdin(tmp_path):
    tool, db, argv_log = _fake_secret_tool(tmp_path)
    st = TokenStore(CLIENT_ID, secret_tool=tool)
    assert st.keyring is True
    assert await st.get() is None
    await st.set(good_token())
    assert json.loads(db.read_text())["access_token"] == "acc-1"
    assert "acc-1" not in argv_log.read_text()  # the secret never goes on the command line
    st2 = TokenStore(CLIENT_ID, secret_tool=tool)
    assert (await st2.get())["refresh_token"] == "ref-1"
    await st2.delete()
    assert not db.exists()
    assert st2.keyring is True


async def test_token_store_failing_secret_tool_keeps_memory(tmp_path):
    tool, db, _ = _fake_secret_tool(tmp_path, fail_store=True)
    st = TokenStore(CLIENT_ID, secret_tool=tool)
    await st.set({"access_token": "acc-1"})
    assert st.keyring is False
    assert await st.get() == {"access_token": "acc-1"}
    assert not db.exists()


# ---------------------------------------------------------------- MockVoice


async def test_mock_voice():
    changes = []
    m = MockVoice(on_change=lambda: changes.append(1), seed=3)
    msg = m.message()
    assert msg["status"] == "connected" and msg["call"]["kind"] == "server"
    people = msg["call"]["participants"]
    assert len(people) > 6
    assert all(p["avatarUrl"] is None for p in people)
    assert sum(p["self"] for p in people) == 1
    assert any(p["muted"] for p in people) and any(p["deafened"] for p in people)
    assert set(people[0]) == {"id", "name", "avatarUrl", "self", "muted", "deafened", "speaking",
                              "volume", "localMute"}
    overlap = late_page = False
    seen = set()
    for _ in range(300):
        m.step()
        speaking = [i for i, p in enumerate(m.message()["call"]["participants"]) if p["speaking"]]
        seen.update(speaking)
        overlap |= len(speaking) >= 2
        late_page |= any(i >= 6 for i in speaking)
    assert overlap and late_page and len(seen) >= 5
    assert changes
    assert m.status() == {"state": "connected", "inCall": True, "error": None}

    t = asyncio.create_task(MockVoice(tick=0.01).run())
    await asyncio.sleep(0.05)
    t.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await t
    await m.forget()
    assert m.message()["call"] is None
    await m.authorize()
    assert m.message()["call"] is not None


# ---------------------------------------------------------------- v7.1 per-person volume


def vol_channel():
    return channel(states=[
        vstate(SELF_ID, "Selfie Name", local_mute=True, volume=40),  # own entry: always 100 / false
        vstate(OTHER_ID, "Other Person", mute=True, volume=70.4),    # server mute, not local
        vstate(THIRD_ID, "Third Wheel", local_mute=True, volume=150),  # local mute, not server
    ])


async def test_volume_and_local_mute_parsing(fake):
    fake.channel = vol_channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        me, other, third = h.call()["participants"]
        assert (me["volume"], me["localMute"], me["muted"]) == (100, False, False)
        assert (other["volume"], other["localMute"], other["muted"]) == (70, False, True)
        assert (third["volume"], third["localMute"], third["muted"]) == (150, True, False)

        # VOICE_STATE_UPDATE reflects your volume / local mute for them
        await until(lambda: len(fake.cmds("SUBSCRIBE")) == 1 + len(CHANNEL_EVENTS))
        before = h.changes
        await fake.push("VOICE_STATE_UPDATE", vstate(OTHER_ID, "Other Person", mute=True, volume=185,
                                                     local_mute=True))
        await until(lambda: h.call()["participants"][1]["volume"] == 185)
        p = h.call()["participants"][1]
        assert p["localMute"] is True and p["muted"] is True
        assert h.changes == before + 1
        # out-of-range and missing values: clamped / kept
        upd = vstate(THIRD_ID, "Third Wheel", volume=250)
        del upd["mute"]
        await fake.push("VOICE_STATE_UPDATE", upd)
        await until(lambda: h.call()["participants"][2]["volume"] == 200)
        assert h.call()["participants"][2]["localMute"] is True
        upd = vstate(THIRD_ID, "Third Wheel", local_mute=False)
        del upd["volume"]
        await fake.push("VOICE_STATE_UPDATE", upd)
        await until(lambda: h.call()["participants"][2]["localMute"] is False)
        assert h.call()["participants"][2]["volume"] == 200


async def test_set_user_sends_rpc_and_updates(fake):
    fake.channel = vol_channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        seen = []
        h.voice.on_change = lambda: seen.append(h.call()["participants"][1]["volume"])
        await h.voice.set_user(OTHER_ID, volume=95)
        (_, _, args), = fake.cmds("SET_USER_VOICE_SETTINGS")
        assert args == {"user_id": OTHER_ID, "volume": 95}
        assert seen and seen[0] == 95  # optimistic update before Discord answered
        assert h.call()["participants"][1]["volume"] == 95

        await h.voice.set_user(OTHER_ID, mute=True)
        assert fake.cmds("SET_USER_VOICE_SETTINGS")[-1][2] == {"user_id": OTHER_ID, "mute": True}
        assert h.call()["participants"][1]["localMute"] is True
        assert h.call()["participants"][1]["muted"] is True  # server mute untouched

        await h.voice.set_user(THIRD_ID, volume=999, mute=False)
        assert fake.cmds("SET_USER_VOICE_SETTINGS")[-1][2] == {"user_id": THIRD_ID, "volume": 200, "mute": False}
        assert (h.call()["participants"][2]["volume"], h.call()["participants"][2]["localMute"]) == (200, False)

        # Discord's later VOICE_STATE_UPDATE wins
        await until(lambda: len(fake.cmds("SUBSCRIBE")) == 1 + len(CHANNEL_EVENTS))
        await fake.push("VOICE_STATE_UPDATE", vstate(OTHER_ID, "Other Person", volume=60, local_mute=True))
        await until(lambda: h.call()["participants"][1]["volume"] == 60)


async def test_set_user_errors(fake, caplog):
    caplog.set_level(logging.DEBUG)
    fake.channel = vol_channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        n = len(fake.cmds("SET_USER_VOICE_SETTINGS"))
        with pytest.raises(DiscordError, match="own"):
            await h.voice.set_user(SELF_ID, volume=50)
        with pytest.raises(DiscordError, match="not in the call"):
            await h.voice.set_user("424242", volume=50)
        assert len(fake.cmds("SET_USER_VOICE_SETTINGS")) == n  # nothing sent

        fake.set_user_error = 4000
        with pytest.raises(DiscordError, match="refused"):
            await h.voice.set_user(OTHER_ID, volume=120)
        assert h.call()["participants"][1]["volume"] == 70  # optimistic change rolled back

        fake.set_user_error = None
        fake.set_user_silent = True
        with pytest.raises(DiscordError, match="answer"):
            await h.voice.set_user(OTHER_ID, mute=True, timeout=0.2)
        assert h.call()["participants"][1]["localMute"] is False

        # leaving the call
        fake.set_user_silent = False
        fake.channel = None
        await fake.push("VOICE_CHANNEL_SELECT", {"channel_id": None})
        await until(lambda: h.call() is None)
        with pytest.raises(DiscordError, match="Not connected"):
            await h.voice.set_user(OTHER_ID, volume=50)
    for s in SECRETS:
        assert s not in caplog.text, s


async def test_set_user_not_connected(sock_path):
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[sock_path])
    with pytest.raises(DiscordError, match="Not connected"):
        await v.set_user(OTHER_ID, volume=50)


async def test_mock_voice_set_user():
    changes = []
    m = MockVoice(on_change=lambda: changes.append(1), seed=1)
    people = m.message()["call"]["participants"]
    assert people[0]["self"] and people[0]["volume"] == 100
    assert len({p["volume"] for p in people}) >= 3  # varied starting volumes
    assert not any(p["localMute"] for p in people)
    other = people[2]["id"]
    await m.set_user(other, volume=215)
    assert m.message()["call"]["participants"][2]["volume"] == 200 and changes == [1]
    await m.set_user(other, mute=True)
    assert m.message()["call"]["participants"][2]["localMute"] is True and len(changes) == 2
    await m.set_user(other, mute=True)
    assert len(changes) == 2  # no change, no on_change
    with pytest.raises(DiscordError):
        await m.set_user(people[0]["id"], volume=50)
    with pytest.raises(DiscordError):
        await m.set_user("nobody", volume=50)
    await m.forget()
    with pytest.raises(DiscordError):
        await m.set_user(other, volume=50)


# ---------------------------------------------------------------- v7.2 call controls


def test_caps_defaults_and_override():
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[])
    assert v.caps == {"selfMute": True, "deafen": True, "leave": True, "move": True}
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[],
                     caps={"selfMute": False, "leave": 1, "bogus": True})
    assert v.caps == {"selfMute": False, "deafen": True, "leave": False, "move": True}
    assert MockVoice().caps == {"selfMute": True, "deafen": True, "leave": True, "move": True}


async def test_me_and_self_voice(fake, caplog):
    caplog.set_level(logging.DEBUG)
    fake.channel = channel(states=[vstate(SELF_ID, "Selfie Name", self_mute=True),
                                   vstate(OTHER_ID, "Other Person")])
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        assert h.call()["me"] == {"mute": True, "deaf": False}
        assert h.call()["participants"][0]["muted"] is True

        seen = []
        h.voice.on_change = lambda: seen.append(dict(h.call()["me"]))
        await h.voice.self_voice(mute=False)
        (_, _, args), = fake.cmds("SET_VOICE_SETTINGS")
        assert args == {"mute": False}
        assert seen[0] == {"mute": False, "deaf": False}  # optimistic, before Discord answered
        me = h.call()["participants"][0]
        assert (me["muted"], me["deafened"]) == (False, False)

        await h.voice.self_voice(deaf=True)
        assert fake.cmds("SET_VOICE_SETTINGS")[-1][2] == {"deaf": True}
        assert h.call()["me"]["deaf"] is True and h.call()["participants"][0]["deafened"] is True
        await h.voice.self_voice()  # nothing to change: nothing sent
        assert len(fake.cmds("SET_VOICE_SETTINGS")) == 2

        fake.action_error = 4006
        with pytest.raises(DiscordError, match="refused"):
            await h.voice.self_voice(mute=True)
        assert h.call()["me"]["mute"] is False  # rolled back

        # Discord's VOICE_STATE_UPDATE for yourself wins
        fake.action_error = None
        await until(lambda: len(fake.cmds("SUBSCRIBE")) == 1 + len(CHANNEL_EVENTS))
        await fake.push("VOICE_STATE_UPDATE", vstate(SELF_ID, "Selfie Name", self_mute=True, mute=False))
        await until(lambda: h.call()["me"] == {"mute": True, "deaf": False})
        # a server mute shows on your tile but is not your self mute
        await fake.push("VOICE_STATE_UPDATE", vstate(SELF_ID, "Selfie Name", mute=True))
        await until(lambda: h.call()["me"]["mute"] is False)
        assert h.call()["participants"][0]["muted"] is True
    for s in SECRETS:
        assert s not in caplog.text, s


async def test_leave(fake, caplog):
    caplog.set_level(logging.DEBUG)
    fake.channel = channel()
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        await h.voice.leave()
        (_, _, args), = fake.cmds("SELECT_VOICE_CHANNEL")
        assert args == {"channel_id": None}
        await until(lambda: h.call() is None)
        with pytest.raises(DiscordError, match="Not connected"):
            await h.voice.leave()
        assert len(fake.cmds("SELECT_VOICE_CHANNEL")) == 1
    for s in SECRETS:
        assert s not in caplog.text, s


async def test_voice_channels_and_move(fake, caplog):
    caplog.set_level(logging.DEBUG)
    fake.channel = channel()
    fake.guild_channels = [
        {"id": CHANNEL_A, "name": "General Chat", "type": 2},   # the current one: excluded
        {"id": "5003", "name": "Backroom Two", "type": 2},
        {"id": "5004", "name": "Text Lobby", "type": 0},        # text: excluded
        {"id": "5005", "name": "Stage", "type": 13},            # stage: excluded
        {"id": "5006", "name": None, "type": 2},
        "junk",
    ]
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        with pytest.raises(DiscordError, match="not available"):
            await h.voice.move("5003")  # no list fetched yet
        assert not fake.cmds("SELECT_VOICE_CHANNEL")

        chans = await h.voice.voice_channels()
        (_, _, args), = fake.cmds("GET_CHANNELS")
        assert args == {"guild_id": "9"}
        assert chans == [{"id": "5003", "name": "Backroom Two"}, {"id": "5006", "name": "Voice channel"}]

        with pytest.raises(DiscordError, match="not available"):
            await h.voice.move("5004")
        await h.voice.move("5003")
        assert fake.cmds("SELECT_VOICE_CHANNEL")[-1][2] == {"channel_id": "5003", "force": True}
        await until(lambda: h.call()["channel"] == "Backroom Two")
        # the list belonged to the old channel
        with pytest.raises(DiscordError, match="not available"):
            await h.voice.move("5006")

        fake.action_error = 4000
        with pytest.raises(DiscordError, match="refused"):
            await h.voice.voice_channels()
    for s in SECRETS:
        assert s not in caplog.text, s


async def test_dm_calls_cannot_move(fake):
    fake.channel = channel(type_=1, name="Secret DM Title")
    async with Harness(fake, token=good_token()) as h:
        await until(lambda: h.call() is not None)
        with pytest.raises(DiscordError, match="server"):
            await h.voice.voice_channels()
        with pytest.raises(DiscordError):
            await h.voice.move(CHANNEL_B)
        assert not fake.cmds("GET_CHANNELS") and not fake.cmds("SELECT_VOICE_CHANNEL")


async def test_controls_not_connected(sock_path):
    v = DiscordVoice(CLIENT_ID, store=MemoryStore(), http=FakeHttp(), ipc_paths=[sock_path])
    for coro in (v.self_voice(mute=True), v.leave(), v.voice_channels(), v.move(CHANNEL_B)):
        with pytest.raises(DiscordError, match="Not connected"):
            await coro


async def test_mock_voice_call_controls():
    changes = []
    m = MockVoice(on_change=lambda: changes.append(1), seed=2, rejoin=5.0)
    assert m.message()["call"]["me"] == {"mute": False, "deaf": False}

    await m.self_voice(mute=True)
    call = m.message()["call"]
    assert call["me"]["mute"] is True and call["participants"][0]["muted"] is True
    await m.self_voice(deaf=True)
    assert m.message()["call"]["participants"][0]["deafened"] is True
    for _ in range(200):
        m.step()
        assert not m.message()["call"]["participants"][0]["speaking"]  # muted people don't talk
    await m.self_voice(mute=False, deaf=False)
    n = len(changes)
    await m.self_voice(mute=False)
    assert len(changes) == n  # no change, no on_change

    chans = await m.voice_channels()
    assert "Late Night Lounge" not in [c["name"] for c in chans] and len(chans) == 3
    await m.move(chans[0]["id"])
    assert m.message()["call"]["channel"] == chans[0]["name"]
    with pytest.raises(DiscordError):
        await m.move(chans[0]["id"])  # already there
    with pytest.raises(DiscordError):
        await m.move("nope")

    await m.leave()
    assert m.message() == {"type": "discord", "status": "connected", "call": None}
    assert m.status()["inCall"] is False
    with pytest.raises(DiscordError):
        await m.leave()
    m.step()  # nobody talks while away
    assert m.rejoin_due(time.monotonic() + 1) is False
    assert m.rejoin_due(time.monotonic() + 5.1) is True
    assert m.message()["call"] is not None and m.status()["inCall"] is True

    dm = MockVoice(kind="dm")
    with pytest.raises(DiscordError):
        await dm.voice_channels()

    # the run loop brings the demo call back
    fast = MockVoice(tick=0.01, rejoin=0.03)
    t = asyncio.create_task(fast.run())
    await fast.leave()
    await until(lambda: fast.message()["call"] is not None, timeout=1)
    t.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await t
