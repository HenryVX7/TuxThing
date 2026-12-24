# tuxthing — spec

A now-playing screen for a Spotify Car Thing (superbird) running DeskThing-flashed firmware,
driven by a small Python service on the Linux PC it's plugged into. Replaces DeskThing.

This spec was written for the Python service, which was removed in 1.0.0-alpha.2 (owner decision,
2026-12-20). The WebSocket protocol, the hardware facts, the Car Thing behaviour and the config keys
still hold: the Rust service in `rust/` serves the same `web/` UI and installs the same `device/`
files. Module names, the settings page, the setup flow and the packaging below describe the removed
Python code; `docs/plans/rust-pilot.md` describes the Rust service.

## Architecture

```
 Car Thing (Chromium 69 kiosk)                         PC (Arch, PipeWire, systemd --user)
 ┌──────────────────────────────┐   adb reverse     ┌──────────────────────────────────────┐
 │ file:///usr/share/qt-superbird│  tcp:8780 → 8780 │ tuxthing (aiohttp, 127.0.0.1)   │
 │ -app/webapp/index.html        │ ───────────────▶ │  GET /            → web/index.html     │
 │ = LOADER (device/loader/)     │                   │  GET /static/*    → web/*              │
 │  polls /health, then          │                   │  GET /ws          → WebSocket (JSON)   │
 │  location.replace(            │                   │  GET /art?u=...   → album art proxy    │
 │  http://127.0.0.1:8780/?device=1)                 │  GET /icon/<id>   → player icon        │
 └──────────────────────────────┘                   │  GET /health      → "ok"               │
                                                    │ MPRIS (dbus-next, session bus)         │
                                                    │ Volume (wpctl + `pactl subscribe`)     │
                                                    │ DeviceManager (adb: reverse, backlight)│
                                                    └──────────────────────────────────────┘
```

- Building, testing and running it: "Develop" in [README.md](README.md).
- Server binds **127.0.0.1:8780** only.
- Desktop preview: open `http://127.0.0.1:8780/` in a normal browser (no `?device=1`); keyboard simulates the hardware.

### Platform layer

The hub never talks to the OS directly. It depends on four ports, and `__main__.serve` gets the implementations from `tuxthing/platform.py`.

- `tuxthing/ports.py`: `typing.Protocol` classes.
  - `MediaSource`: `players` (id → `PlayerState`), `on_change`, `run()`, `stop()`, `refresh_all()`, `play_pause` / `next` / `previous` / `seek_to(id, position_ms)`, `owner_pid(id)`, `art(url) -> (bytes, content type) | None`.
  - `AudioBackend`: `player_streams(PlayerRef) -> StreamMatch | None`, `read_system()`, `step_system(delta)` (clamped 0..100), `set_system_mute(muted | None)` (None toggles), `set_streams_volume`, `set_streams_mute`. `Volume` keeps the queue, coalescing, target choice and state on top of it.
  - `MicBackend`: list inputs, the default input, read mute, toggle mute. `Mic` sits on top of it.
  - `AudioWatcher`: `async (on_event) -> None`, emitting `sink`, `sink-input`, `source`, `server` and `resync`. `resync` means the watcher (re)started and anything may have changed while it wasn't watching.
- `tuxthing/player.py`: `PlayerState` and `now_ms`, free of `dbus_next` so Windows code can import them (`mpris.py` re-exports both).
- `tuxthing/platform.py`: `media_source()`, `audio_backend()`, `mic_backend()`, `audio_watcher()` and `is_windows()`, chosen by `sys.platform` with lazy imports. Every other platform falls back to the Linux pieces, and the Linux build never imports `tuxthing.windows`.
- Linux backends: `MprisWatcher` (`mpris.py`, dbus-next), `PulseAudioBackend` and `watch_pactl` (`volume.py`, `wpctl` / `pactl`), `PulseMic` (`mic.py`).
- Windows backends (experimental, round 1): `SmtcSource` (`windows/media.py`, the media session API through pywinrt; player ids `smtc:<AppUserModelId>`, art handed over as bytes under the `tuxthing-art:` scheme that `ArtCache` serves through `art()`), `CoreAudioBackend`, `CoreAudioMic` and `watch_core_audio` (`windows/audio.py`, Core Audio through pycaw and comtypes on one COM thread; the watcher polls every second). Their pure logic lives in `windows/smtc_model.py` and `windows/audio_model.py` and is tested on Linux.
- Paths: config in `$XDG_CONFIG_HOME/tuxthing` on Linux and `%APPDATA%\tuxthing` on Windows, state (the set-up devices record) in `$XDG_STATE_HOME/tuxthing` and `%LOCALAPPDATA%\tuxthing`; `$TUXTHING_CONFIG_DIR` wins on both. Config and state files are read and written as UTF-8, and files pushed to the Car Thing keep LF line endings: the sleep daemon script and conf go through a temp file written with LF, and `.gitattributes` keeps the text files in `device/` LF in a Windows checkout.
- On Windows, `install_loader`, `install_sleepd` and `uninstall_device` accept and close connections on the service port while they run, unless the service already listens: a refused local connection blocks the adb server for 2 s, and the Car Thing retries all the time. `tuxthingw` is `tuxthing` without a console; it logs to `tuxthing.log` in the state directory, and adb runs without opening windows.
- Discord on Windows: the same RPC protocol over the named pipes `\\.\pipe\discord-ipc-{0..9}` (`windows/discord_pipe.py`), and the login in Windows Credential Manager (`windows/credentials.py`), else memory only.
- What round 1 leaves out on Windows fails quietly: a macro press shows a toast and logs one warning, and the default `macros.toml` (and the header the settings page writes) says macros aren't supported on Windows yet instead of describing `sh -c`; icons resolve to none; `tuxthing setup` (exit 2) and `tuxthing doctor` (exit 0) print how to run `tuxthing install-loader` and `tuxthing serve` instead. adb log lines carry a USB driver hint (Google USB driver, or WinUSB via Zadig for `1d6b:1014`) on Windows.

## Hardware facts (verified)

- Car Thing browser: **Chromium 69.0.3497.128**, aarch64, 800×480 landscape. JS must be **ES2018 max**: NO `?.`, NO `??`, NO class fields / private fields, NO `globalThis`, NO top-level await, NO ES modules needed (plain `<script>` tags are fine; `type="module"` works in 69 but keep it simple). CSS: no `backdrop-filter`, no `gap` for flexbox (grid `gap` is OK), no `aspect-ratio`, no `inset`. `filter: blur()` is fine. `scripts/check-es2018.js` checks this (v13).
- Device clock is wrong (shows 2015). Always use server time: client offset = `serverTime - Date.now()` at receipt.
- Inputs arrive as DOM events:
  - Knob turn → `wheel` events. Direction rule (same as DeskThing's client): if `|deltaX| > |deltaY|`: `deltaX > 0` → UP else DOWN; otherwise `deltaY > 0` → DOWN else UP. One wheel event = one detent = one step. (Exact clockwise sign to be confirmed on hardware; keep the mapping in one place so it can be flipped.)
  - Preset buttons 1–4 → `keydown`/`keyup` with `code` `Digit1`..`Digit4`.
  - Top-right button → `KeyM`. Knob press → `Enter`. Back button (below knob) → `Escape`.
  - Ignore `event.repeat` keydowns.
- Backlight: `/sys/class/backlight/aml-bl/brightness` (current 108, max 255). Writable as root via `adb shell`.
- Root FS is read-only; `mount -o remount,rw /` before writing. Chromium is a supervisord program: `supervisorctl restart chromium`. It launches `--app=file:///usr/share/qt-superbird-app/webapp/index.html` with `--remote-debugging-port=2222` (use `adb forward tcp:9222 tcp:2222` + CDP for screenshots).
- `adb` is the system one (`/usr/bin/adb`). Device serial currently `SB0000000001`. Do NOT run DeskThing (it ships a different adb and they fight).
- Stock supervisord programs that setup turns off: `superbird` (the dead stock Spotify UI, about 60 % of a core), `swupdate` (the OTA updater), `bluetoothd` (unused). `backlight`, `chromium`, `earlyoom` and the sleep daemon are never touched (`PROTECTED_PROGRAMS`).
- Backlight: `supervisorctl start` of a program that is already running exits non-zero ("already started"), so `DIM_CMD` and `ON_CMD` (one `adb shell` call each) discard supervisorctl's status and take their exit status from the sysfs write. Stopping a stopped stock daemon or starting a running one fails the same way, so those calls are best effort.
- adb server restarts: every reverse rule dies with the adb server, and transport ids restart from 1, so a new id can equal one recorded before the restart. When the server restarts (or `adb track-devices` dies with it), `DeviceManager` forgets every applied rule instead of comparing transport ids.
- After a PC suspend the adb server can stop listing a Car Thing that is still on USB, until the server is restarted. The Rust service does that itself on Linux; see `docs/plans/rust-pilot.md`.
- `adb track-devices` only sends a frame when something changes. While a device sits in "no permissions", the tracker re-evaluates the last frame every `NOPERM_RECHECK` (2 s), and after `NOPERM_POLLS` (2) observations in a row it runs `adb kill-server` (at most once per `KILL_SERVER_MIN_INTERVAL`).
- Screenshot forward: the first `adb forward` uses `tcp:0` so adb picks a free local port and prints it. After a reconnect drops the forward, TuxThing rebinds that same local port, so a repair doesn't leak a new forward each time. DevTools' `webSocketDebuggerUrl` names whatever host and port Chromium thinks it has, so TuxThing points it at the forward.
- Sleep daemon activation: `supervisorctl reread` + `update` picks up a new or changed conf and drops the legacy `ctp-sleepd` program; the `restart` after it applies a changed script when the conf itself didn't change.
- `sync; reboot` exits non-zero as a rule, because adbd is killed mid-command.

## Behaviour (user-approved)

| Input | Short press / turn | Long press (≥ 600 ms) |
|---|---|---|
| Knob turn | volume ±2 % per detent (system default sink, capped 100 %); turning **up** while muted unmutes | — |
| Knob press (Enter) | play/pause | enter **seek mode** |
| 1 | previous track | — |
| 2 | play/pause | toggle mute |
| 3 | next track | — |
| 4 | cycle to next player (sticky pin) + toast with player name | — |
| M | toggle now-playing ⇄ clock view | — |
| Back (Escape) | go to now-playing view | — |

- Long press fires when the 600 ms timer elapses while still held (don't wait for keyup); the following keyup is then swallowed. Short action fires on keyup if < 600 ms.
- **Seek mode**: each knob detent seeks ±5 s **live** (client computes target from extrapolated position, clamps to [0, length], sends `seek_to`, throttled/trailing ~150 ms). Knob press = exit keeping position. Back = revert to the position at entry, then exit. 5 s without turning = exit keeping position. While in seek mode: "Seek" badge, progress bar highlighted. Ignore seek mode if `canSeek` false or no length.
- **Player selection** (server): follow whichever player most recently entered `Playing`. Button 4 pins the next player in the list (stable order); pin sticks until that player disappears from the bus. Players with no title AND no artist are ignored.
- **Clock**: full-screen clock view automatically after 30 s with the current player paused/stopped or no player; returns to now-playing when playback starts. M toggles anytime. Small 12-hour clock also shown on now-playing view. 12-hour format, e.g. `3:07 PM`.
- **Dim**: after 10 min with nothing playing, the device client sends `backlight: dim`; any input or playback starting sends `backlight: on`. Without the PC the sleep daemon dims the screen (v13).
- **Wake-only**: when the clock view was shown automatically or the screen is dimmed, the FIRST button press/knob turn only wakes (restore backlight, go to now-playing if auto-clock) and performs no action.
- **No album art**: show player icon (`/icon/<id>`) on a dark tile; if no icon, the player's name in large text on a dark tile.
- **Disconnected** (WebSocket down): keep the clock running (last known offset, persisted in localStorage), show a "Disconnected" badge, reconnect with backoff (1 s → 5 s max). A song on Now Playing gives way to the clock (v13).
- Layout 800×480: big square album art left (~400px), right column: title (large, 2 lines max, ellipsis), artist, album, progress bar with elapsed/total, play/pause icon, player name, small clock in a corner. Background: same album art, `filter: blur(40px) brightness(0.35)`, scaled to cover. Volume overlay (bar + percentage, muted icon) appears while turning and fades out ~1.5 s after the last detent.

## WebSocket protocol (`/ws`, JSON text frames)

### Client → server
```jsonc
{"type": "hello", "device": true, "key": "<64 hex>"} // first message; device=true only when loaded with ?device=1; key from the loader's #k= fragment
{"type": "subscribe", "topics": ["lyrics"]}       // replaces this connection's topics (v2, Subscriptions; "sports" in v12)
{"type": "volume_step", "id": 17, "steps": -1}    // id: client-monotonic int; steps: ±n detents
{"type": "mute_toggle"}                           // output mute (the knob's target: player or system)
{"type": "mic_toggle"}                            // PC microphone mute (v2, Mic mute)
{"type": "play_pause"}
{"type": "next"}
{"type": "previous"}
{"type": "seek_to", "position_ms": 63000}         // absolute, current player
{"type": "cycle_player"}
{"type": "macro", "slot": 1}                      // run macro 1, 3 or 4 (v2, Macros)
{"type": "backlight", "on": false}                // only honoured from device clients
{"type": "discord_user", "id": "…", "volume": 80} // v7.1; discord_self, discord_leave, discord_channels, discord_move in v7.2
```
Rust service (`rust/src/web.rs`):
- Messages are JSON text frames of at most 4096 bytes; a larger one closes the connection. Anything that doesn't parse, has an unknown `type` or lacks a required field (`on`, `position_ms`, `id` and `steps`) is ignored without a reply. `device`, `key`, `topics` and `slot` are optional.
- `hello` may come again; each one is answered with a `state`. A connection counts as the device only when it came through the device port (Host `127.0.0.1:8780`) and the first such `hello` with `device: true` carries the key of an enrolled serial, or needs no key while a legacy enrollment or an unenrolled `--device` serial allows it (rust-pilot.md, Device key). `backlight` from any other connection is dropped.
- `volume_step`: `steps` is clamped to ±50 and multiplied by `knob.volume_step`. Stepping up unmutes.
- `mic_toggle` flips the mute of the configured microphone (`[mic] match`, else the default input) and the next `state` carries the new `mic`. With no microphone found, nothing is toggled and `state.mic.present` stays false; the Rust service sends no "Mic not connected" toast.
- `seek_to` is clamped to the track length and refused when the current player can't seek.
- With control off (`--read-only`) every message except `hello`, `subscribe`, `backlight` and `macro` gets the toast `Controls are read-only`; `macro` gets the refusal from v2, Macros. A control that can't be queued (no current player, seek not allowed, the worker's queue full) gets the toast `Control unavailable`.

### Server → client
```jsonc
{"type": "hello", "build": "<16 hex>", "serverTime": 1797444437563,   // build: v13, sign of life
 "config": {"volumeStep": 2, "seekStepMs": 5000, "longPressMs": 600,
            "autoClockMs": 30000, "dimMs": 600000, "seekIdleMs": 5000}}

{"type": "state",
 "serverTime": 1797444437563,             // ms epoch when this message was built
 "volume": {"level": 40, "muted": false}, // integer percent 0..100 (rounded), from wpctl
 "volumeAck": 17,                         // last volume_step id applied for THIS connection (0 if none)
 "players": [{"id": "org.mpris.MediaPlayer2.spotify", "name": "Spotify"}],
 "pinned": null,                          // player id or null
 "player": null | {
   "id": "org.mpris.MediaPlayer2.spotify", "name": "Spotify",
   "status": "Playing",                   // Playing | Paused | Stopped
   "title": "…", "artist": "…", "album": "…",
   "artUrl": "/art?u=<urlencoded>" | null,
   "iconUrl": "/icon/org.mpris.MediaPlayer2.spotify" | null,
   "lengthMs": 239314 | null,
   "positionMs": 175631, "positionAt": 1797444437563, "rate": 1.0,  // extrapolate when Playing
   "canSeek": true, "canGoNext": true, "canGoPrevious": true, "canPlayPause": true
 },
 "audioAvailable": true}                  // false: the volume is not known (v13)

{"type": "alive", "serverTime": 1797444437563, "tzOffsetMinutes": 60}  // no `state` for 10 s (v13)
```
- Server sends `state` after `hello` and when something in it changed: player, pin, volume, microphone, icon. v13 lists the exceptions. Player positions don't count as a change while they run as expected.
- A player's name, title, artist and album are cut at 300 characters, with "…" after the cut.
- **Volume correctness**: server processes `volume_step` messages strictly in order (single asyncio queue), runs `wpctl set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ N%+|-` (and `wpctl set-mute @DEFAULT_AUDIO_SINK@ 0` when stepping up while muted), re-reads the level, then sends `state` with the updated `volumeAck` for that connection. Client display = `state.volume.level + sum(steps of pending ids > volumeAck) * volumeStep`, clamped 0..100. Pending entries with id ≤ volumeAck are dropped. This makes the knob drift-free.
- Seeking: MPRIS `SetPosition(trackid, pos_us)` (trackid from `mpris:trackid`); fall back to `Seek(offset_us)` if no trackid. The new position is applied optimistically; a `Seeked` signal, if the player sends one, corrects it.
- MPRIS position: `Position` never emits `PropertiesChanged`, so the watcher re-reads it whenever `PlaybackStatus`, `Metadata` or `Rate` changes. Before applying a status or rate change it extrapolates the old position up to now, so the new base stays right. MPRIS has no `CanPlayPause`: `canPlayPause` is true when the player can play or pause.
- `/art?u=` only serves URLs equal to an artUrl currently/previously (LRU ~50) reported by a player (no open proxy / arbitrary file read). Supports `http(s)://` (fetch, cache in memory, LRU) and `file://`. Discord avatars have their own list of 200. JPEG and PNG images with a side over 800 px are handed out as PNGs of 800 px on the longer side; other formats, CMYK JPEGs, animated PNGs and images that can't be decoded go out unchanged.
- `/icon/<id>`: resolve MPRIS `DesktopEntry` → `<entry>.desktop` in XDG data dirs (incl. flatpak exports) → `Icon=` → absolute path, or icon-theme lookup (hicolor + current theme, prefer largest png ≤ 512 or scalable svg; also `/usr/share/pixmaps`). 404 if none.

## Module ownership (parallel work — only touch your files)

- **Backend core** (agent A): `tuxthing/{__init__,__main__,config,selection,volume,mpris,icons,art,server}.py`, `tests/test_{selection,volume,server,icons}.py`, `pyproject.toml`/`requirements.txt`.
- **Device & ops** (agent B): `tuxthing/device.py`, `device/loader/index.html`, `systemd/tuxthing.service`, `scripts/install.sh`, `tests/test_device.py`.
- **Frontend** (agent C): everything under `web/` (incl. `web/test/` node:test tests).
- Orchestrator: `README.md`, `SPEC.md`, final integration.

### Interface between A and B
```python
# tuxthing/device.py  (B implements; A's __main__ / server use it)
class DeviceManager:
    def __init__(self, port: int, adb: str = "adb") -> None: ...
    connected: bool                                   # a Car Thing is attached & reversed
    async def run(self) -> None: ...                  # forever: poll `adb devices` ~2 s, for each superbird device ensure `adb -s S reverse tcp:PORT tcp:PORT`; reapply after reconnect; never raise
    async def set_backlight(self, on: bool) -> None:  # dim to 12 / restore brightness captured at first connect; no-op if not connected
async def install_loader(port: int, adb: str = "adb") -> None   # remount rw, replace /usr/share/qt-superbird-app/webapp with device/loader/*, restart chromium
```
CLI (A's `__main__`): `python -m tuxthing` (serve) · `python -m tuxthing install-loader` · `--port` option (default 8780).

---

## v2 features (user-approved, supersedes conflicting v1 rules above)

### Navigation & input changes
- Pages: **nowplaying → lyrics**, horizontal swipe changes page (swipe left = next, right = previous), **wraps**. Page dots at bottom. Back (Escape) always → nowplaying. There is **no clock page**; the full-screen clock only appears automatically (30 s paused/stopped/no player) **and only from nowplaying**; lyrics stays put. Any input dismisses auto-clock (wake-only rule unchanged). Dim after 10 min idle applies on every page.
- **M (KeyM) = toggle the PC microphone mute** (no longer toggles the clock). Short press only.
- Long-press **1, 3, 4** = run macro slot 1/3/4. (Short presses unchanged: 1 prev, 3 next, 4 cycle player.)
- Touch (device has a touchscreen; Chromium 69 gets touch events; desktop preview uses mouse — support both):
  - Horizontal swipe anywhere (≥ 60 px, mostly horizontal, < 600 ms) = change page.
  - nowplaying: tap album art = play/pause; tap or drag on the progress bar = **live** seek (throttled ~150 ms like knob seek; only when canSeek && lengthMs); tap the volume overlay while visible = output mute toggle.
  - Touches count as input for wake-only / dim / auto-clock timers.
- Knob = volume on all pages (seek mode only from nowplaying).

### Mic mute (PC side)
- Target is the source whose description/nick contains the configured `[mic] match` string (empty = system default input; superseded by v6 config). Resolve via `pactl -f json list sources` (skip `.monitor` sources). Toggle with `pactl set-source-mute <name> toggle`; read with `pactl get-source-mute <name>`. Refresh on `pactl subscribe` source/server events (already watched) and on each toggle.
- `state.mic = {"present": bool, "muted": bool, "name": "<mic name>"}`.
- If not present on toggle → send that connection `{"type":"toast","text":"Mic not connected"}`.
- UI: red mic-off badge on every page while muted; big toast "Mic muted" / "Mic live" when it changes.

### Macros (PC side)
- File `~/.config/tuxthing/macros.toml` (tomllib). Create with commented examples if missing. Format:
  ```toml
  [macros.1]
  label = "Open Discord"
  command = "discord"
  ```
  Slots "1", "3", "4". Reload when mtime changes (check on each macro request + every 5 s).
  A file that can't be read leaves the macros loaded before it in use, and `macros.get` returns the `error`. A save then
  first keeps that file as `macros.toml.bak`; if the copy fails, nothing is saved.
- Client → `{"type":"macro","slot":1}`. Server runs `sh -c <command>` detached (own process group, stdin/stdout/stderr to DEVNULL, cwd $HOME), replies to that conn `{"type":"macro_result","slot":1,"label":"Open Discord","phase":"started"}`; if it exits non-zero within 10 s → `{"type":"macro_result",...,"phase":"failed","code":N}`. Unconfigured slot → `{"type":"toast","text":"Macro 1 not set"}`. UI toasts "▶ label" / "✗ label failed".

### Subscriptions (on-demand data)
- Client → `{"type":"subscribe","topics":["lyrics"]}` (replaces that connection's topic set; sent after every hello, `[]` when the lyrics page is turned off). Topic: `"lyrics"`. Subscribing again retries a failed lookup; the client does that when the page is opened after an error.

### Lyrics (only fetched while some connection subscribes to "lyrics")
- Source: `GET https://lrclib.net/api/get?track_name=&artist_name=&album_name=&duration=<s>` (User-Agent `tuxthing`), fallback `GET https://lrclib.net/api/search?track_name=&artist_name=` picking the best match with `syncedLyrics`. **Synced only** (`syncedLyrics` LRC → parse `[mm:ss.xx]` tags, multiple tags per line allowed, skip empty/metadata lines). In-memory LRU cache (~100 tracks, including "none" results). No disk cache. Timeouts 8 s. Lyrics over a limit count as an error and are not cached: 500 times on one line, 1000 characters per line, 5000 lines, or 256 KB of text with repeated lines counted each time.
- Server → subscribed conns, on subscribe and on current-track change while subscribed:
  `{"type":"lyrics","trackKey":"<player id>|<title>|<artist>","status":"loading"|"ok"|"none"|"error","lines":[{"t":12340,"text":"..."}]}` (`lines` only when ok; `t` = ms). Client picks the current line from the extrapolated position (same as progress bar).
- The lyrics page is only in the carousel while the current track has synced lyrics (or the lookup failed, so it can be retried). While loading it stays if it is on screen and is hidden otherwise. When it goes away under the user, Now Playing is shown, and lyrics come back with the next track that has them unless the user changed page or is seeking.
- UI: lyrics page — small art + title/artist header; current line large & centered, ±2 surrounding lines dimmed, smooth-ish scroll (CSS transform transition). Status texts: "Loading lyrics…", "No synced lyrics", "Couldn't load lyrics".

---

## v5: knob follows the player (user-approved)

- The knob, long-press 2 (mute) and tapping the volume popup act on the **current player's audio
  stream** (PipeWire sink-input). If the current player has no matching stream right now (or there is
  no player), they act on the **system** default sink instead (old behaviour).
- Matching a player (MPRIS bus name) to sink-inputs (`pactl -f json list sink-inputs`):
  1. PID: the bus name owner's PID (`org.freedesktop.DBus.GetConnectionUnixProcessID`) equals the
     stream's `application.process.id` (Firefox: exact match verified).
  2. Else name: case-insensitive match between the stream's `application.name` /
     `application.process.binary` and the player's Identity or bus-name suffix (Spotify: stream has
     no pid, `application.name` = "Spotify" = Identity; Firefox Identity is "Mozilla firefox",
     stream name "Firefox" → match if either contains the other as a whole word, at least 3
     characters long ("firefox" in "mozilla firefox", not "vlc" in "vlcsomething"), or bus suffix
     `firefox` matches).
  - A player can have several streams (e.g. Firefox tabs): set ALL matched streams; report the level of
    the first uncorked one (else the first).
- Applying: compute the absolute target (current level ± steps × volumeStep, clamped 0..100) and
  `pactl set-sink-input-volume <index> N%` (pactl's relative steps don't stop at 100%); mute via
  `pactl set-sink-input-mute <index> 1|0`, an explicit value rather than `toggle`, so several streams
  of one player stay in sync; turning up while muted unmutes (same rule as system). Resolve stream indices fresh for every
  operation (they change when streams are recreated). System fallback keeps using wpctl as today.
- Refresh on `pactl subscribe` **sink-input** events too (new/change/remove), plus current-player changes.
- `state.volume` becomes:
  `{"level": 76, "muted": false, "target": "player"|"system", "playerId": "org.mpris…"|null,
    "name": "Spotify"|"System", "iconUrl": "/icon/…"|null}`
  (level/muted are of the target). `volumeAck` semantics unchanged (ordered queue, per connection).
- UI: volume popup shows the target's icon + name (player icon, or a speaker icon + "System") next to
  the bar/percentage. When `target`/`playerId` changes, drop pending (unacked) steps so they don't
  apply to the wrong baseline.

---

## v6: TuxThing package (user-approved). Repo moved to ~/Applications/tuxthing; module `tuxthing`.

### Config (`~/.config/tuxthing/config.toml`, owner: agent A)
Missing file/keys = defaults. Written by the settings API (and hand-editable; watched by mtime, ~2 s).
```toml
[knob]
volume_step = 2          # % per detent (1..10)
target = "player"        # "player" (follows current player, falls back to system) | "system"
[seek]
step_s = 5               # knob seek mode step (1..30)
idle_s = 5
[idle]
auto_clock_s = 30        # 0 = never
dim_min = 10             # 0 = never; the sleep daemon uses it too while the PC is away (v13)
[device]
sleep_after_min = 30     # PC unreachable → backlight off (device-side ctp sleep daemon)
wake_for_s = 30
[mic]
match = ""               # "" = system default input; else substring of the source description/nick
[features]
lyrics = true            # false = lyrics page hidden, never contacts lrclib
```
- Live apply: changes take effect without restart. Device clients get the new client config by a fresh
  `hello` (server re-sends hello to all conns). Changing `dim_min`, `sleep_after_min` or `wake_for_s` re-pushes the sleep daemon
  (agent B's `device.install_sleepd(port, sleep_after_s, wake_for_s)`).
- `hello.config` gains `pages` (e.g. `["nowplaying","lyrics"]` minus disabled features).
- First start: if config.toml doesn't exist, write it with defaults (`[mic] match = ""`, the system default input).
- Strings are written with `json.dumps`: JSON string escapes are valid TOML basic-string escapes.
- Data files: `config.data_dir()` → directory containing `web/` and `device/`. Order: `$TUXTHING_DATA_DIR`,
  then the repo checkout (if `<pkg>/../web/index.html` exists, i.e. dev), then `/usr/share/tuxthing`.

### Settings API (owner: agent A; UI: agent C) — security is mandatory
- Served on the same 127.0.0.1 server. `GET /settings` → `web/settings/index.html` with a per-process random
  token injected (e.g. `<meta name="tuxthing-token" content="…">`). Static assets under `/static/settings/…`.
- Every `/api/*` request MUST: have `Host` = `127.0.0.1:<port>` or `localhost:<port>` (anti DNS-rebinding);
  carry header `X-TuxThing-Token: <token>` (mirror WebSocket: `Sec-WebSocket-Protocol: tuxthing, <token>`
  instead, negotiating only `tuxthing`; constant-time compare); if an `Origin` header is present it must be
  `http://127.0.0.1:<port>` or `http://localhost:<port>`. No CORS headers ever: the middleware also strips
  any `Access-Control-*` header a handler sets on `/api` and `/settings` responses. Otherwise 403.
- Browser WebSockets cannot set custom headers, which is why the mirror carries the token in
  `Sec-WebSocket-Protocol`. Never put credentials in URLs (query strings end up in logs and history), and
  never echo the token back as the selected protocol: the server selects `tuxthing` only.
- `GET /settings` embeds the token in the page, so it gets the same `Host` and `Origin` checks as `/api`: the
  token must never be handed to a DNS-rebinding hostname or to a framing origin.
- `hub.discord_lock` serialises Discord authorize and forget: a running `authorize()` must not save a token
  after `forget()` (Settings → Disconnect) has deleted it.
  The Car Thing UI (`/`, `/ws`, `/art`, `/icon`, `/static`) is unchanged and does not use `/api`.
- Endpoints (JSON):
  - `GET /api/status` → `{version, uptime_s, device: {connected, serial, transport, brightness?}, players:[…],
    current_player, volume: <state.volume>, mic: <state.mic>, clients: n}`
  - `GET /api/config` / `PUT /api/config` (full or partial object; validated + clamped; returns saved config)
  - `GET /api/macros` / `PUT /api/macros` (`{"1": {"label","command"}, "3": …, "4": …}`; empty command = unset)
  - `POST /api/macros/test/{slot}` → runs it, returns `{phase, code?}` like macro_result.
    Settings sends `{expected: command}`; return 409 without running if the saved command changed.
  - `GET /api/mics` → `[{name, description, is_default, muted}]` (non-monitor sources)
  - `GET /api/logs?n=200` → recent log lines from an in-memory ring buffer (no journal dependency)
  - `GET /api/device/screenshot` → `image/png` of the Car Thing screen (via agent B's `device.screenshot()`),
    404 when not connected. Cache ≥ 1 s.
  - `WS /api/device/mirror` → binary JPEG frames, up to 5 fps per viewer. Visible settings panels share
    one CDP screencast. Stop it when the last viewer leaves.
  - `POST /api/device/{reinstall,restore-stock,disable-stock,reboot}` → `{ok, message}` (calls agent B's functions)

### Device / setup / packaging (owner: agent B)
- `tuxthing.device` functions used by the API: `screenshot(serial=None) -> bytes|None` (adb forward to Chromium's
  CDP port 2222 + Page.captureScreenshot; reuse a forward; time-boxed), `reboot()`, `install_loader(port, …)`,
  `install_sleepd(port, sleep_after_s, wake_for_s)`, `disable_stock_daemons()`, `restore_stock_daemons()`,
  `uninstall_device()` (restore stock + remove sleep daemon files/conf; leave the loader).
- Rename device artifacts `ctp-sleepd` → `tuxthing-sleepd` (`/etc/tuxthing-sleepd.sh`,
  `/etc/supervisor.d/tuxthing-sleepd.conf`); installers remove the legacy `ctp-sleepd` files/program.
- CLI (agent A wires argparse in `__main__`, calling B's functions): `tuxthing [serve] [--port] [--no-device]`,
  `tuxthing setup [--device-only] [--no-wait]`, `tuxthing doctor`, `tuxthing uninstall-device`,
  `tuxthing install-loader`, `tuxthing --version`. B implements `tuxthing/setup.py` (`run_setup(...)`,
  `run_doctor(...)` returning exit codes) and A just dispatches.
- Logging: `serve` logs at INFO for the journal. `setup`, `doctor` and `uninstall-device` log at WARNING,
  because they print their own ✓/✗ lines and library INFO lines would only be noise there.
- Upgrades: the package writes its version to `<data_dir>/VERSION`. When that file changes under a running
  service, `serve` exits with status 75 (`EX_TEMPFAIL`, `RESTART_EXIT_CODE`). It must be non-zero, because
  the unit has `Restart=on-failure` and systemd then starts the new version; a clean exit 0 would leave the
  service stopped.
- Packaging (B): `packaging/arch/PKGBUILD` (pkgname tuxthing, arch any, depends python python-aiohttp
  python-dbus-next android-tools pipewire-pulse wireplumber) built from the local git
  checkout/tag; installs: python package (python -m build/installer), `/usr/bin/tuxthing`,
  `/usr/share/tuxthing/{web,device}`, `/usr/lib/systemd/user/tuxthing.service` (ExecStart=/usr/bin/tuxthing serve),
  `/usr/lib/udev/rules.d/60-tuxthing.rules`, `/usr/share/applications/tuxthing-settings.desktop`
  (xdg-open http://127.0.0.1:8780/settings), README/LICENSE?. `Makefile` targets: `test`, `package` (makepkg in a
  temp build dir), `dev` (run on 8781 --no-device). Setup on a pacman install needs no sudo.

## v7: Discord voice page (private prototype, user-approved; branch `discord-voice`)

Goal: glance at the Car Thing to see **who is speaking** in the Discord call you are in. v7 is the
roster; v7.1 adds per-person volume and mute-for-you, v7.2 the call controls (Discord mute and
deafen, hold to leave, move within the current server). Shipped in v0.3.0.

Hard limits: official Discord client over local RPC IPC only. No bot, no client mods, no audio
processing, no hosted service, no client secret. Never log or persist names, ids, channel names or
tokens (tokens: desktop keyring via `secret-tool`, Windows Credential Manager on Windows, else memory only).

### Discord access (verified 2026-12-16 on the user's machine)
- IPC socket `$XDG_RUNTIME_DIR/discord-ipc-{0..9}` (then `$TMPDIR`, `$TMP`, `$TEMP`, `/tmp`; Flatpak and
  Snap builds put it in `$XDG_RUNTIME_DIR/app/com.discordapp.Discord` and `$XDG_RUNTIME_DIR/snap.discord`,
  tried last). Frame =
  `<uint32 LE opcode><uint32 LE length><json>`; ops 0 HANDSHAKE `{v:1, client_id}`, 1 FRAME, 2 CLOSE,
  3 PING (answer 4 PONG with the same payload). READY can take up to ~20 s while the client is busy.
- `AUTHORIZE` with `{client_id, scopes: ["rpc", "identify"], code_challenge, code_challenge_method: "S256"}`
  and **no** `redirect_uri` (Discord rejects it in the RPC flow). `rpc.voice.read` is rejected
  (`invalid_scope`) for unapproved apps; `rpc` works for the app owner.
- Token exchange: `POST https://discord.com/api/v10/oauth2/token`, form body
  `grant_type=authorization_code, client_id, code, code_verifier`. Must send a
  `User-Agent: DiscordBot (https://github.com/HenryVX7/TuxThing, <version>)` header (403 otherwise).
  Refresh (`grant_type=refresh_token`, `client_id`) only works when the app is marked Public Client;
  on failure state becomes `needs_auth`.
- Then `AUTHENTICATE {access_token}`. `AUTHORIZE` shows a prompt inside Discord, so it only ever runs
  on an explicit user action (Settings → Connect), never automatically.
- Events: `SUBSCRIBE VOICE_CHANNEL_SELECT {}`; per channel `VOICE_STATE_CREATE/UPDATE/DELETE` and
  `SPEAKING_START/STOP` with `{channel_id}` (UNSUBSCRIBE the old channel on switch). Roster from
  `GET_SELECTED_VOICE_CHANNEL` (channel `type` 2 = server voice, 1 = DM, 3 = group DM; 13 = stage: ignored).
  Display name = `nick` or `user.global_name` or `user.username`. Avatar
  `https://cdn.discordapp.com/avatars/{user.id}/{user.avatar}.png?size=128` (none → initials), served
  to the Car Thing through the existing `/art?u=` proxy after `ArtCache.allow(url)`.

### Python module `tuxthing/discord.py` (owner: agent A)
```python
class DiscordError(Exception): ...
class DiscordVoice:
    def __init__(self, client_id: str, *, on_change=None, store=None, http=None,
                 ipc_paths=None, avatar_url=None, version: str = __version__): ...
    async def run(self) -> None        # connect/reconnect loop until cancelled; never prompts
    async def authorize(self, timeout: float = 120.0) -> None   # explicit; raises DiscordError(user-safe msg)
    async def forget(self) -> None     # delete stored token, drop the connection, state needs_auth
    def status(self) -> dict           # {"state", "inCall", "error"}; no names/ids
    def message(self) -> dict          # the WS payload below
class MockVoice:                       # same interface; fictional people, cycling speakers (dev/screens)
```
`state` ∈ `no_client` (Discord not running), `needs_auth`, `authorizing`, `connected`, `reconnecting`,
`error`. `on_change()` is called synchronously after every change of `message()`. `avatar_url(url) -> str`
maps a CDN URL to what the Car Thing loads (Hub passes one that allows it in ArtCache and returns
`/art?u=…`). Losing the IPC connection during a call: `reconnecting` with `call: null` for 10 s, then
`no_client` (or `connected` without call if it came back). Reconnect backoff 1 s → 30 s.

### WebSocket (server → every client; sent on change and right after `hello`)
```json
{"type": "discord", "status": "connected" | "reconnecting" | "off",
 "call": null | {"kind": "server" | "dm" | "group", "channel": "General" | null,
   "participants": [{"id": "…", "name": "Alex", "avatarUrl": "/art?u=…" | null,
                     "self": false, "muted": false, "deafened": false, "speaking": true}]}}
```
`channel` is only set for `kind: "server"` (never show private chat titles). Participant order is
join order and stable. `status: "off"` whenever the feature is disabled or not connected. Speaking
updates leave the server at once when nothing was sent in the last 50 ms; changes within those 50 ms
go out together at their end. Target ≤ 250 ms end to end.

### Car Thing page (owner: agent C)
- Page `discord` is appended to the swipe order only while `call` is non-null or `status` is
  `reconnecting`. It never opens by itself. When it disappears while shown, go back to the page
  shown before it (default nowplaying).
- Discord's dark palette (page #313338 solid, surfaces/pills/panels/dialogs #2b2d31, badges #1e1f22,
  title #f2f3f5, names #dbdee1, secondary #b5bac1, dimmed #949ba4, accent blurple #5865f2 for the
  selection halo, volume fill and primary buttons, red #f23f43 status icons, leave button #da373c, bar
  track and 100 % mark #4e5058), **except the speaking highlight, which stays white** (white ring +
  white wave dots, never green). Initials avatars use Discord's default-avatar colours (#5865f2,
  #757e8a, #3ba55c, #faa61a, #eb459f; Discord red left out because red means muted / leave here) picked stably
  from the participant id, white initials.
  No blur/filters. Animations are transform/opacity only: the stepped wave dots, the 1 s leave
  ring, the roster-group slide (out 150 ms, in 230 ms) and the song pill dropping in from the top.
- Floating avatars, no boxes: two loose rows of three (top row shifted right), avatar (or initials), name,
  status badges, own tile labelled "You". Every applicable badge shows, stacked up the avatar's
  lower-right edge (bottom to top: deafened, mic off (server or self mute), muted for you), each 30 px
  round #1e1f22 with a dark outline ring, overlapping the one below by ~6 px without covering its glyph.
  Speaking = white ring around the avatar + three wave dots under the name (no Discord green). The wave is a
  stepped ~7 fps CSS transform animation: the Car Thing draws in software and a smooth 60 fps wave
  measured ~100 % of a core (stepped: ~27–33 % with two speakers, only while the page is shown). It
  cannot follow loudness (Discord sends start/stop only). The highlight
  stays 500 ms after SPEAKING_STOP so overlaps read at a glance. Header: server channel name or
  "Direct call" / "Group call", and the participant count.
- More than 6 people: tiles keep their slots; touch arrows (3/4 down the screen, clear of the knob) page the roster (the group slides out toward the arrow and the next slides in); a strip names speakers
  who are on another roster page.
- `reconnecting`: clear names, show "Reconnecting to Discord…".
- While the Discord page is shown during a call: no auto-dim (until the PC goes away, v13). Other pages keep their timers.
- Song changes (new title, artist or player) while the Discord page is shown: a Discord-dark pill
  "♫ Title · Artist" for 4 s. It drops in from the top edge (over the call header, clear of the
  clock) and slides back up when it leaves. Never on other pages.
- Chromium 69 / ES2018 rules apply.

### Settings (`[discord]` in config.toml; owner: agent B; UI: agent D)
- `enabled = false`, `client_id = ""` (digits only, ≤ 32). Discord page is never in `pages`; it is dynamic.
- `GET /api/discord` → `status()` plus `{enabled, configured, keyring}`;
  `POST /api/discord/connect` → runs `authorize()` (≤ 120 s; user approves inside Discord) →
  `{ok, message}`; `POST /api/discord/disconnect` → `forget()`.
- `tuxthing serve --discord-mock` uses `MockVoice` regardless of settings (desktop preview, screenshots).
- `demo = true` (Settings → Demo call) swaps in `MockVoice` on the running service so the page can be
  tried on the real Car Thing: 8 fictional people take turns (1–6 s), with pauses, occasional
  interjections and some longer silences. Discord is not contacted while it is on.

### v7.1: per-person volume (user-approved; build against the Demo call, then verify on real Discord)
- Participants gain `"volume": 0..200` (your local volume for them; 100 = normal; RPC voice-state
  top-level `volume`, default 100) and `"localMute": bool` (you muted them for yourself; top-level
  `mute` of the RPC voice-state object, **not** `voice_state.mute`, which is a server mute and stays in
  `muted`). Your own entry: `volume: 100, localMute: false`, never adjustable.
- Client → server: `{"type": "discord_user", "id": "<participant id>", "volume"?: int, "mute"?: bool}`.
  Server clamps volume to 0..200, ignores unknown ids and your own id, and coalesces per person
  (latest value wins; one request in flight per person). Real backend: RPC `SET_USER_VOICE_SETTINGS
  {user_id, volume?, mute?}`. Failure: log the error class only, and send one `{"type": "toast",
  "text": "Couldn't change their volume"}` to the client that asked.
- `DiscordVoice` / `MockVoice`: `async set_user(user_id: str, *, volume: int | None = None,
  mute: bool | None = None) -> None` (raises `DiscordError`); the next `message()` reflects it
  (MockVoice: immediately; real: from Discord's VOICE_STATE_UPDATE, plus an optimistic update).
- Car Thing (Discord page only):
  - Tap a person (not yourself, not while reconnecting) to select them. Tap them again, press Back
    (Escape), swipe to another page, or have them leave or move to another roster group: selection
    clears. Tapping another person moves the selection.
  - While selected: knob turn = their volume ±5 per detent (0..200; optimistic, sent immediately);
    turning never unmutes. Knob press (Enter, short) = toggle `localMute`. Long press does nothing.
    Without a selection the knob keeps controlling music volume as everywhere else.
  - Selected tile: soft blurple halo behind the avatar (the white ring stays for speaking only). A
    panel replaces the bottom strip: name, a bar with a mark at 100 %, and the percent (no text for
    local mute; the bar fill dims while muted). No auto-dim while someone is selected.
  - Locally muted people: dimmed, with a red speaker-off badge (distinct from the mic-off badge).
  - Wake-only input rules still apply (the first touch or turn on a dimmed screen only wakes it).

### v7.2: call controls (user-approved; build against the Demo call, then verify on real Discord)
- Capabilities: the `discord` WS message gains `"caps": {"selfMute": bool, "deafen": bool, "leave": bool,
  "move": bool}` (always present; all false while the feature is off). Each control is hidden on the
  Car Thing unless its cap is true. Backends expose a `caps` dict: `DiscordVoice` defaults to
  all four on (constructor `caps=` overrides keys); `MockVoice` enables all four. Discord's docs say
  RPC voice settings may be undone when the controlling app disconnects. Tested on the official Linux
  client (2026-12-17): self mute and deafen applied, survived a disconnect + reconnect and were not
  reverted, so they are on. GET_CHANNELS works with the `rpc` scope (lists the server's voice
  channels). Leave and move (SELECT_VOICE_CHANNEL) were tried live by the user the same day and
  worked. Still untested live: per-person volume and mute-for-you (need a second person). The Hub sanitises caps (only `True` counts) and adds them to every message.
- Calls gain `"me": {"mute": bool, "deaf": bool}`: your own Discord self-mute / self-deafen (RPC
  voice state `self_mute` / `self_deaf` of your entry, plus an optimistic update after a change).
- Python API on both voice classes (raise `DiscordError` with user-safe text; logs carry error class
  names only, never names, ids, channel names or tokens):
  `async self_voice(*, mute=None, deaf=None)` → RPC `SET_VOICE_SETTINGS {mute?, deaf?}`;
  `async leave()` → `SELECT_VOICE_CHANNEL {channel_id: null}`;
  `async voice_channels() -> [{"id", "name"}]` → `GET_CHANNELS {guild_id}`, type 2 only, excluding
  the current channel (server calls only; the result is remembered for `move`);
  `async move(channel_id)` → `SELECT_VOICE_CHANNEL {channel_id, force: true}`; only ids from the last
  `voice_channels()` of the same call are accepted.
- WS client → server (validated server-side; ignored when the cap is false or there is no call):
  `{"type": "discord_self", "mute"?: bool, "deaf"?: bool}` (mute needs `selfMute`, deaf needs
  `deafen`), `{"type": "discord_leave"}`, `{"type": "discord_channels"}` (server calls with `move`
  only) → reply to that client only `{"type": "discord_channels", "channels": [{"id", "name"}]}`
  (≤ 50, names ≤ 100 chars), `{"type": "discord_move", "id": "<channel id>"}`. Actions run one at a
  time. Failures send one toast to the client that asked: "Couldn't change Discord mute",
  "Couldn't change Discord deafen", "Couldn't leave the call", "Couldn't load channels",
  "Couldn't move".
- Car Thing (Discord page, connected call only):
  - **M** toggles your Discord mute when `caps.selfMute`; on every other page, or without the cap,
    M toggles the Linux mic as before. Each Discord toggle shows a small toast ("Muted in Discord" /
    "Unmuted in Discord"), never the big system-mic toast, and never touches the system mic. Your
    tile shows your Discord mute/deafen with the tile's round badges (distinct from the red system
    mic badge).
  - Control row in the header, right of the title and left of the mic badge / clock: Move (server
    calls with `caps.move`), Mute (`caps.selfMute`; same toggle as M; red mic-off while muted),
    Deafen (`caps.deafen`; lit while deafened), Leave (`caps.leave`). With buttons shown the title
    area ends at x 308 (four buttons start at x 320).
  - Leave: hold 1 s; a ring fills around the button (two rotating half-rings: transform only);
    releasing early or sliding off cancels. A tap never leaves. Then `discord_leave`.
  - Move: tap → a sheet lists the other voice channels of this server ("Loading…", "No other voice
    channels", 5 per page with arrows). Tap one → "Move to <name>?" with Cancel / Move. Move sends
    `discord_move`. Back (Escape), a tap outside the sheet, a page change or the call ending/changing
    closes it. While the sheet is open, swipes don't change page and a person selection is cleared.
  - The per-person volume panel keeps the bottom while someone is selected.
- `MockVoice`: all four work. Leave ends the fake call (the page disappears) and the demo call
  rejoins after ~5 s; move switches between a few fictional channels; mute/deafen flip your entry.

## v8: repair after a firmware slot switch (user-approved)

Incident: repeated unplugging during boot made the Car Thing's bootloader switch from system slot `_a`
to `_b` (`androidboot.slot_suffix=_b` in `/proc/cmdline`). Slot `_b` had the untouched stock
firmware: no loader, no sleep daemon, superbird/swupdate/bluetoothd running.
- Set-up record: `device.remember_device(serial)` keeps serials in `$XDG_STATE_HOME/tuxthing/devices.json`
  (default `~/.local/state/tuxthing/`). Added when an install succeeds (`install_loader`, which setup and
  Settings → Reinstall loader use, and `tuxthing setup` itself) and when an attach finds the loader and the
  sleep daemon conf present (migrates existing users). `uninstall_device` removes the serial.
- `DeviceManager.on_attach(serial)` fires once per attach (new appearance or new transport id of a
  known serial; not on an adb server restart) right after `adb reverse` is applied. The callback is called
  synchronously while `DeviceManager` holds its lock, so it must not block: it only spawns work. The Hub then runs
  one read-only probe (`probe_install`: `grep` the loader + `test -f` the sleepd conf; no remount;
  5 s timeout) under `device_lock`. Loader missing on a recorded serial → `install_loader(port,
  sleep_after_s, wake_for_s, serial=…)` once; success logs "Car Thing was back on its stock software
  (it may have switched system slots); TuxThing reinstalled it". A failure logs the error class and
  waits for the next attach. Unknown serials are never installed on.
- `[device] auto_repair = true` (bool) turns it off; Settings shows it under Clock & dimming. Changing
  it doesn't re-push the sleep daemon (only `dim_min`, `sleep_after_min` and `wake_for_s` do).
- `tuxthing doctor`: loader missing + a stock daemon running → "The Car Thing is running its stock
  Spotify software again (system slot _b)" with the fix (`tuxthing setup --device-only` or
  Settings → System → Reinstall loader). The slot comes from `/proc/cmdline` (`_a` / `_b` only).

## v9: device clock (user-approved)

The Car Thing has no battery-backed clock: every power-up starts at 2015-01-01 00:00 UTC
(`/dev/rtc0` is the virtual `aml_vrtc`). `/` is read-only; `/var` and `/var/lib` are persistent ext4.
- On every attach (`on_attach`, before the v8 install probe; independent of `auto_repair`) the Hub
  runs one time-boxed `adb shell` under `device_lock` (`device.clock_set_cmd`): `date -u -s @EPOCH`,
  falling back to `date -u -D %s -s EPOCH`, then `hwclock -w -u` best effort, printing `date +%s`.
  Best effort, one DEBUG log line, never delays the attach or the repair. While the same serial
  stays attached it resyncs every `Hub.clock_resync_s` (4 h) for drift; the loop is cancelled on
  `close()` and ends on unplug.
- `tuxthing-sleepd` saves `date +%s` to `/var/lib/tuxthing/clock` every 5 min (`CLOCK_SAVE_EVERY`),
  after a clock step and on exit (temp file + `mv`; never saves a clock still before 2016). At start
  it sets a clock that is behind the saved value to saved + 5 s. Missing/corrupt/out-of-range
  files are ignored. A clock step (> 120 s or backwards) shifts its timers, so a PC sync never
  counts as time without the PC. Existing installs get it on the next loader reinstall / repair.
- UI: `CTP.effectiveTimeOffset(stored, deviceNow)` (copied verbatim into the loader page, tested
  for parity) ignores a saved offset over a year when the device clock is 2025 or later
  (it was learned against the 2015 clock); otherwise the saved offset is used as before.
- `tuxthing doctor` reads `date +%s` on the device: OK within 60 s of the PC, else a warning
  with the fix (replug; reinstall loader).

## v10: device info, brightness, restart and power off (user-approved)

- `device.info`, `device.reboot`, `device.poweroff` (admin channel, enrolled serial required) and `[device] brightness` (0 = automatic, else 1 to 100 %). Details in `docs/plans/rust-pilot.md`.
- The chosen level lives on the device in `/var/lib/tuxthing/brightness` (raw sysfs value) so that `tuxthing-sleepd` restores it on every wake instead of starting the `backlight` ambient-light program. The file is absent while brightness is automatic.
- Read-only mode refuses restart, power-off and brightness changes; `device.info` stays available.
- The panel is inverted (checked on hardware 2026-12-21): a higher raw level is darker, 0 is off. 100 % is raw 1, 1 % is raw 235, and dimmed is raw 243. "Dim to 12" in the older sections is superseded.

## v11: boot result

The bootloader (`spsgsb/uboot`, `common/cmd_bootctl_avb.c`) takes one try and clears the success mark on every boot, and fails over to the other system slot, with 7 new tries, once none are left. The stock app marked each boot as successful. TuxThing turns that app off, so `tuxthing-sleepd` runs `phb -r 1 /dev/misc` once per boot, after 60 s of uptime and only while `chromium` is RUNNING. A boot that never gets there still counts against the slot. `phb` leaves the CRC of the slot data stale; that bootloader doesn't check it and writes a new one on the next boot.

### USB after a long time without a PC

On a hub that stays powered, `adbd` on the Car Thing exited about 20 minutes after its last contact with the PC (measured twice on 2026-12-22: 1219 s and 1221 s; why is not known). The kernel then unbinds the USB gadget, and the firmware starts `adbd` only at boot, so the PC saw nothing until a replug. `tuxthing-sleepd` checks every 15 s of uptime, starts a missing `adbd` in its own session, waits for its endpoints (`/dev/usb-ffs/adb/ep1`) and writes the controller name to the gadget's `UDC`. It never unbinds a gadget: binding without `adbd` fails with ENODEV, and unbinding under a running `adbd` was followed by a crash of the Car Thing.

## v12: sports page (user-approved)

Live scores for followed teams in the NFL, NBA, MLB, NHL, MLS and WNBA, from ESPN's public scoreboards. Off until chosen (`[features] sports`, like lyrics); while off, ESPN is never contacted. The service side is in `docs/plans/rust-pilot.md`, Sports.

### Behaviour

- Only games of followed teams (`[sports] teams`, for example `"nfl/kc, nba/lal"`, most important first, 30 at most) appear, preseason and exhibition games included.
- A game is in its window from 30 minutes before its start until 15 minutes after the service saw it final. A delayed, postponed or suspended game stays for up to an hour with that status, then leaves until play resumes. The service stops looking 36 hours after the original start.
- When the source fails, the last score stays with `staleSince` set, and the game leaves after 5 minutes. A score counts as current only if ESPN was asked for it at most 90 s ago (30 s while the source is failing), measured by the longer of the PC clock and the machine's uptime, so a clock that is set back or jumps ahead never keeps an old score up as live.
- While a league's scoreboards fail during a game, ESPN is asked for them at growing intervals, up to 60 seconds, so a score is back within about a minute of the end of an outage. Only when ESPN refuses (it answers 403 or 429) or names a wait itself can the interval grow to 5 minutes.
- The page is in the carousel (`nowplaying`, `lyrics`, `sports`, `discord`) exactly while the last `sports` message has a game. The screen never switches to it by itself, and no other page shows a banner. When it leaves while on screen, Now Playing shows.
- One game fills the page; a vertical swipe moves to the next or previous game in followed order and wraps. `SPORTS_TAP_CYCLES` in `web/controls.js` (off) makes a tap do the same. The knob and buttons keep their meaning.
- Away team left, home team right. Each side's colour glows in from its edge, darkened by the page so white text reads. Scores sit beside the logos; both look the same during play, and after a final with a winner the loser's dims. When a score changes while its game is on screen, the digits that change roll like a mechanical scoreboard: the old digit scrolls up out of a window one digit tall and the new one scrolls in from below, units first, 120 ms apart, in under a second. A correction downward rolls down. Nothing rolls when the page opens, the game changes or a score is refreshed unchanged.
- One situation line: NFL down, distance and spot with a possession marker; MLB count and last play with a bases diamond and outs; elsewhere the last play, or the last goal or card in MLS.
- Line score: when a game has no situation line to show (halftime, between periods, a delay, after the final), a small table takes its place with each side's points per quarter, period, inning or half, and runs, hits and errors for MLB. The columns cover the regulation length from the start, with blanks for parts not played yet; overtime, a shootout and extra innings are added as they happen, and with more than 16 columns the first ones are dropped. The service sends `lineScore` only when its columns add up to the score, so a line score never contradicts the score above it. MLS has no values per half from ESPN; they are counted from the goal list.
- NBA and WNBA scores always use the three-digit size, centred in their space, so a score passing 99 moves over by half a digit without shrinking.
- Pregame: the start time in the format of the idle clock, each team's record and the channel.
- Idle clock: one line under the date for a followed game. In play or delayed with a score on both sides, it shows both logos and scores, the period and the clock; before the start, both logos and the start time. Several such games take turns every 10 seconds. Dimming and sleep are unchanged.
- When the page loses the PC, scores grey after 15 s and games leave after 5 minutes.

### WebSocket

- Client to server: `subscribe` accepts the topic `"sports"` next to `"lyrics"`. The page sends it while the sports page is on screen. It only makes the scores refresh faster.
- Server to every client, after each `hello` (on a new connection after the first `state`) and whenever the games change:

```jsonc
{"type": "sports", "serverTime": 1797444437563, "games": [{
  "id": "nfl:1001", "league": "nfl",
  "state": "pre" | "in" | "post" | "delayed",    // delayed covers postponed and suspended
  "start": 1797444437563,                         // ms epoch
  "period": "4th" | "Halftime" | "Top 5th" | "Final/OT" | "Postponed" | null,
  "clock": "14:23" | "45+2'" | null,
  "channel": "ESPN" | null,
  "away": {"abbr": "DEN", "score": 10 | null, "color": "fb4f14",
           "logoUrl": "/sports/logo/nfl/den" | null, "record": "5-3" | null, "winner": false},
  "home": { /* same */ },
  "situation": null | {"text": "3rd & 4 at DEN 41", "possession": "away" | "home" | null,
                       "bases": [false, true, false] | null, "outs": 1 | null,
                       "balls": 2 | null, "strikes": 1 | null},
  "lineScore": null | {"labels": ["1", "2", "3", "4", "OT"],          // regulation columns always, extra ones as they happen
                      "away": [7, 6, 0, 0, 3], "home": [7, 7, 6, 0, 0],  // null for a part not played yet
                      "totals": null | {"labels": ["R", "H", "E"], "away": [4, 9, 0], "home": [3, 7, 1]}},  // MLB
  "staleSince": null | 1797444437563
}]}
```

`games` is in followed order, holds a game once even when both teams are followed, and is empty while sports is off or no game is in its window.

### HTTP

`GET /sports/logo/<league>/<abbr>` serves a team's logo from ESPN, kept in memory, with the guards and headers of `/art`. It answers 404 for a team that is in no current game and no loaded team list, for an opponent ESPN's team list doesn't contain (that side has `logoUrl: null`), and while sports is off. In demo mode it serves the fictional logos of the demo's own teams and answers 404 for every other team.

## v13: sign of life, unknown audio, and the PC going away

Owner decisions: the clock after a lost connection and the stepped blink of the Disconnected dot (2026-12-23), and dimming while the PC is away (2026-12-24).

### Sign of life

- The service sends an `alive` on a connection that had no `state` and no `alive` for 10 s. Other messages, such as Discord updates, don't count. When the last `state` is a minute old it sends a `state` instead. Both carry the PC's clock and time zone, and the page takes its time from each, so a message it handled late puts the clock, the position and the lyrics off for about 10 s at most.
- On the Car Thing, the page reloads itself after 30 s without a `hello`, `state` or `alive`, or when the connection has been down for 15 s. It first checks that the page would load.
- `hello` carries `build`, a hash of the page's files in the service. When a later `hello` has another one, the service was updated, and the page on the Car Thing reloads itself.
- A position gets a new `positionAt` only when it is more than 100 ms from the expected one, or when the status, rate or length changed.
- While the user seeks and for 1.5 s after the last `seek_to`, the page shows its own position. It remembers the last position the service reported and shows that one a second later, so a seek the player refused, or that landed elsewhere, is corrected without another `state`, and a player that answers within 2.5 s never takes the bar back first.
- A `state` without a change comes as the answer to a `hello` and to a `volume_step`, and once a minute as above. A player that says Playing while its position stands still gets one every second.

### Unknown audio

- The service keeps the last volume through three failed reads in a row. After the next one it sends `audioAvailable: false`. It also does so between a change of player and the first read of the new player's volume, and from the moment the first page connects until the volume is read again: nobody read it while no page was there. The first `state` waits up to 1 s for that read.
- With `audioAvailable: false`, `volume` and `mic` hold the last known values. If no volume was ever read, `volume` has `muted: false` and `null` in every other field.
- When the volume can be read but the microphone fails more than three times in a row, `mic.present` turns false.
- On `audioAvailable: false` the page keeps the volume it last showed and doesn't open the overlay. `mic` still counts. The overlay stays closed until a volume was read, also when the knob turns, and the first volume after a connection doesn't open it by itself.

### When the PC goes away

- 15 s after the connection drops, a playing song counts as stopped and its position stands still. On Now Playing the clock follows after the usual 30 s (`auto_clock_s`), so about 45 s after the loss. If the connection returns within 15 s, the song plays on. The next `state` shows the real player again.
- A Discord call gives way to the clock after the same 45 s. A touch, button or turn shows it again for 30 s. If the service reports the call within a minute of the new connection, it is on screen again, also after the page has reloaded itself, unless the user chose another page.
- Lyrics stay on screen. Sports keeps its own rule (v12).
- The page can't dim the backlight without the PC, because the service does that over adb. `tuxthing-sleepd` does it instead, see below. When the PC is back, the page sets the backlight.
- The Disconnected dot blinks in three steps over 4 s, on the page and on the loader page. A smooth fade is drawn 60 times a second for as long as the PC is gone.

### Sleep daemon

- Awake: the PC answers, or it has been away for less than `sleep_after_min`. After `dim_min` without the PC and without input, the daemon stops the light sensor and sets the dim level. It checks for the PC right before that, and leaves a screen alone that is as dark or darker already.
- Input brightens the dimmed screen and starts the `dim_min` again.
- Asleep: the backlight is off, `sleep_after_min` after the last contact with the PC, with or without input in between. Input lights the screen for `wake_for_s`, and more input extends that. When the PC answers again, the screen goes on, unless the page has dimmed it by then because nothing plays.
- The page sets the backlight on every new connection, and also when the service speaks again after 30 s of silence on the same one, because the daemon may have dimmed the screen in between.
- The daemon looks at each input device at most once a second, so it can see a touch that follows another one up to a second late.

### Page check

`scripts/check-es2018.js` parses the scripts in `web/` and the loader as ES2018 with acorn (`npm ci --prefix scripts`). It also refuses interfaces and CSS that Chromium 69 lacks: properties, functions, units, selectors, at-rules, nested rules, and `gap` outside a grid. It reports the first syntax error of each script, wants `display: grid` in a rule with the same selector as the `gap`, and doesn't see an interface reached through a variable or destructuring.
