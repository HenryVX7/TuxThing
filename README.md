# TuxThing

TuxThing turns a Spotify Car Thing into a desk screen for your Linux PC, with [experimental Windows support](#windows-experimental). A small service written in Rust on the PC drives the Car Thing over USB, so it keeps working after Spotify's shutdown and needs no account.

| Now Playing | Lyrics |
|---|---|
| ![Now Playing](docs/screenshots/now-playing.png) | ![Synced lyrics](docs/screenshots/lyrics.png) |

- **Now Playing** for any MPRIS player: Spotify, Firefox and YouTube, mpv. The screen shows album art and progress, and updates the moment a track changes.
- **Volume knob** that follows the player on screen (Spotify's volume, Firefox's volume) and falls back to system volume.
- **Synced lyrics** from [lrclib.net](https://lrclib.net). Drag to scroll, tap a line twice to jump to it. The page hides itself when a song has none.
- **Mic mute** on the M button, with a red badge while muted.
- **Macros**: long-press 1, 3 or 4 to run your own commands.
- **Discord voice page** that shows who is speaking in your call, with per-person volume, mute, deafen, move and leave. See [Discord voice page](#discord-voice-page).
- **Idle clock, dimming, and sleep.** The screen turns off after 30 minutes without the PC.
- **Desktop app** with a tray icon: what's playing, checks with fixes, logs and settings.

## Requirements

- A Car Thing flashed with DeskThing or ThingLabs firmware. TuxThing does not flash firmware; follow the [DeskThing guide](https://deskthing.app) or [superbird-tool](https://github.com/Car-Thing-Hax-Community/superbird-tool) first.
- Linux with PipeWire (`wpctl`, `pactl`), a systemd user session and `adb`. The packages pull these in.
- Windows 10 or 11 for an experimental build. See [Windows (experimental)](#windows-experimental).
- Close the DeskThing desktop app before you start. It ships its own `adb`, and the two fight over the device.

## Install

TuxThing 1.0 is in pre-release. Packages are built from this repository; the AUR and COPR packages follow once they are published (`packaging/rust/README.md`).

### Arch

Download `tuxthing-<version>-x86_64.pkg.tar.zst` and, for the tray app, `tuxthing-desktop-<version>-x86_64.pkg.tar.zst` from the [releases](https://github.com/HenryVX7/TuxThing/releases), or build them with `makepkg` from `packaging/rust/arch` and `packaging/rust/arch-desktop` as described in `packaging/rust/README.md`. Install both in one go:

```sh
sudo pacman -U ./tuxthing-*.pkg.tar.zst
```
AUR registration is still closed so this will do for now :(

### Fedora

Once the COPR packages are built, dnf installs and updates TuxThing with the rest of your system:

```sh
sudo dnf copr enable henryvx/TuxThing
sudo dnf install tuxthing tuxthing-desktop
```

`packaging/rust/fedora/` has the specs for a local `rpmbuild`.

### Upgrading from tuxthing-rs or TuxThing 0.x

The `tuxthing` package replaces the `tuxthing-rs` packages and the Python TuxThing 0.x. Your settings and Discord login stay, and so do Car Things set up by `tuxthing-rs`; a Car Thing set up by TuxThing 0.x needs `tuxthing setup` once. The service unit is now `tuxthing.service`; see [Upgrading](packaging/rust/README.md#upgrading-from-tuxthing-rs-or-python) for the one-time steps, or run `tuxthing doctor`, which lists anything left over.

### Then set up

As your normal user, start the service:

```sh
systemctl --user enable --now tuxthing
```

The Car Thing's buttons, knob and macros control playback, volume and the mic on the PC. Any program on the PC can send those controls and run your macros too. To make it read-only, run `systemctl --user edit tuxthing` and add:

```ini
[Service]
ExecStart=
ExecStart=/usr/bin/tuxthing --read-only
```

An override from an older version that passes `--allow-control` still works; the flag no longer does anything.

Plug in the Car Thing, then run setup:

```sh
tuxthing setup
```

Setup waits for the Car Thing, installs the loader page and sleep daemon on it, turns off the unused stock apps, enrolls it with this PC and checks that the screen connects. With more than one Car Thing or Android device plugged in, add `--serial SERIAL` (from `adb devices`). TuxThing only talks to Car Things you enrolled this way. Run `tuxthing doctor` when something looks wrong; it explains each problem and how to fix it.

Open **TuxThing** from your app menu for the tray app. Its menu has **Start at sign-in**.

## Windows (experimental)

The Windows build is a per-user installer with the tray app and the service, in `%LOCALAPPDATA%\Programs\TuxThing`. It isn't released yet; `packaging/rust/README.md` explains how to build it with `npm run package`. Now Playing, the volume knob, mic mute and the desktop window were tried on one Windows 10 PC with an earlier build; the installer, its upgrade and uninstall, signing and player icons have not been tested on Windows yet.

- Now Playing comes from apps that show up in the Windows media overlay, such as Spotify and Firefox. The knob turns the volume of that app, or the system volume if Windows has no audio session for it.
- The Car Thing's buttons, knob and macros control the PC, and any program on the PC can send those controls and run your macros too. To make it read-only, turn off **Controls** at the top of Settings; TuxThing restarts the service and remembers the choice. This switch hasn't been tested on Windows yet.
- You need [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools) with the folder on your `PATH`, so `adb` works in a new terminal. Windows 10 lists the Car Thing in `adb devices` with its built-in WinUSB driver. If yours doesn't, install the [Google USB driver](https://developer.android.com/studio/run/win-usb), or use [Zadig](https://zadig.akeo.ie/) to install WinUSB for the device with USB ID `1d6b:1014`.
- Set the Car Thing up with `tuxthing.exe setup` from the install folder.

TuxThing keeps its settings in `%APPDATA%\tuxthing` and its Car Things in `%LOCALAPPDATA%\tuxthing`.

## Controls

Swipe left or right to move between **Now Playing** and **Lyrics**. The Lyrics page only shows up for songs with synced lyrics. Back returns to Now Playing.

| Input | Press or turn | Long press (0.6 s) |
|---|---|---|
| Knob | Volume of the player on screen | |
| Knob press | Play/pause | Seek mode: each click moves 5 s. Press keeps the spot, Back reverts |
| 1 | Previous track | Macro 1 |
| 2 | Play/pause | Mute |
| 3 | Next track | Macro 3 |
| 4 | Next player | Macro 4 |
| M (top edge, right of the presets) | Mute or unmute your microphone | |
| Back (below the knob) | Return to Now Playing | |

| Touch | Action |
|---|---|
| Swipe sideways | Change page |
| Tap the album art | Play/pause |
| Tap the progress bar, then swipe | Scrub through the track. Tap the bar again to stop |
| Tap the volume popup | Mute |
| Drag the lyrics | Scroll. Lyrics follow the song again 4 s after you let go |
| Tap a lyric line twice | Play from that line |

When the screen shows the idle clock or sits dimmed, your first touch or press wakes it and does nothing else.

| Knob volume | Idle clock |
|---|---|
| ![Volume popup for the player on screen](docs/screenshots/volume.png) | ![Idle clock](docs/screenshots/clock.png) |

## Settings

Open **TuxThing** from your app menu or the tray icon, then **Settings**. It covers controls, lyrics, the knob, seek, idle, the microphone, Discord, the Car Thing and button macros, and saves each change at once. **Details** lists the service's checks with fixes, and **Logs** its recent log.

TuxThing stores settings in `~/.config/tuxthing/config.toml` and macros in `~/.config/tuxthing/macros.toml`. You can edit both by hand; the service picks up changes within 2 seconds. Macros run unless the service is read-only (`--read-only`, or Controls off in Settings on Windows).

## Discord voice page

The Discord page shows you who is talking in your call. It needs the official Discord desktop app. Discord lets an application's owner connect over its local RPC socket, so you create your own Discord application first. That takes about two minutes.

![Discord page with people in two rows, one speaking](docs/screenshots/discord.png)

To set it up:

1. Create an application at <https://discord.com/developers/applications>. Any name works.
2. Copy its Application ID and paste it into the desktop app's Settings → Discord.
3. Optional: on the application's OAuth2 page, turn on **Public Client**. TuxThing can then renew its access without asking you again.
4. Turn on **Voice page**, choose **Connect** and approve TuxThing in the Discord app.

You don't need a bot or a client secret. TuxThing reads your call from the Discord app on your PC and keeps its access token in your desktop keyring (Windows Credential Manager on Windows). It doesn't log or save names or call details.

During a call, you can swipe to the Discord page as the last page. It disappears when you hang up and won't open by itself. Anyone talking gets a white ring and three wave dots. With more than six people in the call, tap the arrows to page through groups of six.

To change someone's volume for yourself, tap them and turn the knob. Press the knob to mute them for you, and tap them again or press Back when you're done. With nobody selected, the knob controls music volume.

The buttons at the top of the page:

- **Move** lists the other voice channels in the server. Pick one, then confirm.
- **Mute** and **Deafen** set your Discord mute and deafen. M mutes you in Discord on this page and mutes your PC microphone on the others.
- **Leave** needs a one-second hold. A ring fills while you hold, and letting go early cancels.

If the song changes while you're on the Discord page, a pill with the title and artist drops in from the top for 4 seconds.

Set `demo = true` under `[discord]` in `config.toml` to try the page without Discord. You get a call with fictional people who take turns talking, and TuxThing doesn't contact Discord while it's on. The buttons work in the demo, and the call comes back 5 seconds after you leave it.

## Idle, dim and sleep

- Pause for 30 s on Now Playing and the Car Thing shows a full-screen clock.
- Leave it idle for 10 minutes with nothing playing and the PC dims the backlight.
- Shut down or unplug the PC and the Car Thing turns its backlight off after 30 minutes. A button, knob turn or touch lights up the clock for 30 s. The screen wakes for good when the PC comes back.

## Privacy

Lyrics are off until you turn them on; the desktop app asks once. With lyrics on, the PC sends every track's title, artist, album and length to lrclib.net while the Car Thing is connected, to know whether to show the Lyrics page. That includes videos playing in your browser. It keeps the results in memory. The PC also downloads album art from the URL your player reports, such as Spotify's image CDN, and passes it to the Car Thing.

With the Discord voice page on, the PC reads your call from the Discord app over a local socket. It contacts discord.com only to get or renew its access token, and downloads avatars of the people in your call from Discord's CDN. Names and call details stay in memory.

The Car Thing's web page listens on 127.0.0.1 only and rejects requests from other websites. Settings go through a socket only your user can open.

## Uninstall

```sh
tuxthing uninstall-device   # turns the Car Thing's stock apps back on, removes the sleep daemon, forgets it
systemctl --user disable --now tuxthing
sudo pacman -R tuxthing-desktop tuxthing      # Arch
sudo dnf remove tuxthing-desktop tuxthing     # Fedora
```

The Car Thing keeps the TuxThing loader page until you reflash it or reinstall DeskThing.

## Troubleshooting

Run `tuxthing doctor` first. It checks the service, the audio tools, adb, the udev rule, the settings and the Car Thing itself, and prints a fix for each problem. The desktop app shows the same checks under **Details**.

## Develop

You need stable Rust and Node 24. For the desktop app also the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) (WebKitGTK 4.1 on Linux).

```sh
make test     # Rust format, clippy and tests, the Node service and web tests, the desktop checks
make dev      # the service in demo mode on port 8781, without touching the Car Thing or your players
```

- Open <http://127.0.0.1:8781/> for the desktop preview. Arrow keys or the mouse wheel act as the knob, Enter presses it, 1 to 4, M and Esc map to the buttons, and PageUp/PageDown change pages. Mouse drags act as touch.
- `cd desktop && npm ci && npm run dev` runs the desktop app against the running service.
- The Car Thing runs Chromium 69. Keep the files in `web/` to ES2018: no `?.`, `??`, class fields or `globalThis`. In CSS, skip flexbox `gap`, `inset`, `aspect-ratio` and `backdrop-filter`, and animate only `transform` and `opacity`. `make test` runs `scripts/check-es2018.js`, which flags newer syntax in that code.
- To reload the Car Thing's page after you edit `web/`, run `adb forward tcp:9222 tcp:2222` and send `Page.reload` over the Chrome DevTools Protocol at `http://127.0.0.1:9222/json`. The same connection takes screenshots of the real screen.
- `docs/plans/rust-pilot.md` documents the service, the desktop app and the hardware checklist, `docs/known-gaps.md` what is still open, and [SPEC.md](SPEC.md) the WebSocket protocol and the Car Thing's behaviour.
- `packaging/rust/README.md` explains the packages, the Windows installer and releases.

### Hardware notes

- `adb reverse --list` and `adb reverse --remove` crash adbd on this firmware, and the Car Thing then stays off USB until you replug it. TuxThing tracks its reverse rules per adb `transport_id` and only ever adds them.
- The Car Thing runs its own ambient-light brightness daemon (`sp-als-backlight`), which undoes brightness writes within seconds. TuxThing stops it while dimmed or asleep.
- `bl_power` has no effect on this panel. Brightness 0 turns the backlight off.
- The kernel is aarch64 but userspace is 32-bit, so input events are 16 bytes.
- The Car Thing has two system slots, `_a` and `_b`. If you unplug it during boot a few times, it can start from the other slot, which still has the stock software. TuxThing reinstalls itself the next time that Car Thing connects, and `tuxthing doctor` names the slot.
- The stock Spotify app (`qt-superbird-app`) keeps 60% of a CPU core busy after Spotify's shutdown. Setup turns it off along with the OTA updater and Bluetooth.

## Layout

```
rust/            the service: MPRIS and SMTC, volume, mic, macros, lyrics, Discord, adb device manager, setup, doctor
desktop/         Tauri 2 tray and settings app, and the Windows installer
web/             Car Thing UI (Chromium 69), compiled into the service, with node tests
device/          loader page and sleep daemon that setup installs on the Car Thing
packaging/rust/  Arch, AUR and Fedora packages, systemd units, udev rules, desktop entry
docs/            design notes, known gaps, screenshots
```

## License

MIT. See [LICENSE](LICENSE).
