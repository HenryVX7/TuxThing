# TuxThing

TuxThing turns a Spotify Car Thing into a desk screen for your Linux or Windows PC. A small service written in Rust on the PC drives the Car Thing over USB, so it keeps working after Spotify's shutdown and needs no account.

| Now Playing | Lyrics |
|---|---|
| ![Now Playing](docs/screenshots/now-playing.png) | ![Synced lyrics](docs/screenshots/lyrics.png) |

- **Now Playing** for any MPRIS player: Spotify, Firefox and YouTube, mpv. The screen shows album art and progress, and follows a track change within about a second.
- **Volume knob** that follows the player on screen (Spotify's volume, Firefox's volume) and falls back to system volume. On Windows that is the app's level in the volume mixer.
- **Synced lyrics** from [lrclib.net](https://lrclib.net). Drag to scroll, tap a line twice to jump to it. The page hides itself when a song has none.
- **Mic mute** on the M button, with a red badge while muted.
- **Macros**: long-press 1, 3 or 4 to run your own commands.
- **Discord voice page** that shows who is speaking in your call, with per-person volume, mute, deafen, move and leave. See [Discord voice page](#discord-voice-page).
- **Sports page** with live scores for the teams you follow in the NFL, NBA, MLB, NHL, MLS and WNBA, from ESPN. It shows up around their games and puts the score under the idle clock. See [Sports page](#sports-page).
- **Car Thing controls**: set the brightness, restart it or power it off from the desktop app or the command line.
- **Idle clock, dimming, and sleep.** The screen turns off after 30 minutes without the PC.
- **Desktop app** with a tray icon: what's playing, checks with fixes, logs and settings.

## Requirements

- A Car Thing with Thing Labs firmware 8.9.2. If yours still runs Spotify's software, start with [New Car Thing](#new-car-thing). One you flashed for DeskThing should work as it is.
- Linux with PipeWire, a systemd user session, `pactl` and `adb`. The packages pull in `pactl` and `adb`.
- Or Windows 10 or 11. See [Windows](#windows).
- Close the DeskThing desktop app before you start. It ships its own `adb`, and the two fight over the device.

## New Car Thing

A Car Thing on Spotify's own software doesn't show up on the PC at all, so it needs other firmware first. If yours no longer starts Spotify because you flashed Thing Labs or DeskThing firmware, skip this part. Other firmware, such as Nocturne, has to be replaced the same way.

You flash it with [Terbium](https://terbium.app), a community project that isn't part of TuxThing. **Flashing wipes the Car Thing.**

You need the Car Thing, a USB cable that carries data, and Chrome, Edge or another Chromium-based browser. Firefox can't do it.

On Windows, first [install adb](#adb-on-windows). TuxThing can't reach the Car Thing without it. The Linux packages bring it along.

1. Download `8.9.2-thinglabs.zip` (307 MB) from [thingify.tools](https://thingify.tools/firmware/P3QZbZIDWnp5m_azQFQqP/Sn_vBLpPfJjic6DZtCj6k). Leave it zipped.
2. Open <https://terbium.app> in Chrome or Edge. The firmware isn't in Terbium's own list: pick the option to use a .zip from your computer and choose the file.
3. Unplug the Car Thing. Hold preset buttons 1 and 4, and plug it in while you hold both. A black screen means it worked. If Spotify starts, try again.
4. Choose **GX-CHIP** in the browser's list. Terbium asks a second time, and the Car Thing then has another name.
5. When Terbium is done, unplug the Car Thing and plug it in again without holding anything.

Then [install TuxThing](#install) and set the Car Thing up. If you install TuxThing first, its desktop app takes you through these steps.

If the browser doesn't list the Car Thing, open **Don't see your device?** in Terbium. Windows may need a driver and Linux a udev rule. On Windows, that step runs an installer as administrator.

To check the download, compare its SHA-256 (`sha256sum` on Linux, `Get-FileHash` in PowerShell). This is what the file had on 2026-12-24:

```
b79282e98dcb375a9d696f0be048307b87b1c31eb544b068910b71b45a0873d3
```

To go back to Spotify's software, flash **Factory Reset to Spotify** from Terbium's list the same way.

## Install

TuxThing 1.0 is in pre-release. There are packages for Arch and Fedora, and a [Windows installer](#windows).

### Arch

Download both packages of the newest version from the [releases](https://github.com/HenryVX7/TuxThing/releases). Versions after 1.0.0-alpha.2 have them, for x86_64:

- `tuxthing-<version>-1-x86_64.pkg.tar.zst`: the service
- `tuxthing-desktop-<version>-1-x86_64.pkg.tar.zst`: the tray app

pacman doesn't allow a dash in a version, so 1.0.0-alpha.3 is `1.0.0alpha.3` in the file names. In the folder with the two files:

```sh
sudo pacman -U ./tuxthing-*.pkg.tar.zst
```
AUR registration is still closed so this will do for now :(

`pacman -Syu` doesn't know about these packages. To update, download the new ones into an empty folder and run the same command. The service restarts itself, and your settings and Car Things stay.

To build the packages yourself, see [Build locally](packaging/rust/README.md#build-locally).

### Fedora

From [COPR](https://copr.fedorainfracloud.org/coprs/henryvx/TuxThing/), dnf installs TuxThing and updates it with the rest of your system:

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

Setup waits for the Car Thing, installs the loader page and sleep daemon on it, turns off the unused stock apps, enrolls it with this PC and checks that the screen connects. With more than one Car Thing plugged in, add `--serial SERIAL` (from `adb devices`). TuxThing only talks to Car Things you set up, here or in the desktop app, which opens its setup by itself the first time. Run `tuxthing doctor` when something looks wrong; it explains each problem and how to fix it.

Open **TuxThing** from your app menu for the tray app. Its menu has **Start at sign-in**.

Lyrics, Sports and the Discord page are off until you turn them on in Settings.

## Windows

The Windows build is a per-user installer with the tray app and the service, in `%LOCALAPPDATA%\Programs\TuxThing`. Download `TuxThing_<version>_x64-setup.exe` from the [releases](https://github.com/HenryVX7/TuxThing/releases). It was tested on one Windows 10 PC with a Car Thing: playback, volume, mic mute, macros, the tray app, and the installer's upgrade and uninstall. Windows 11, a second Windows account and the icon of the Spotify desktop app have not been tested.

> **Windows will probably yell at you about the installer.** You'll get a blue "Windows protected your PC" screen. That's SmartScreen, and it does this to apps it hasn't seen many people install. Getting past it takes the Microsoft Store or a paid certificate plus a lot of downloads, and this is a hobby project, so I signed it with my own certificate :)
>
> If you got it from the [releases page](https://github.com/HenryVX7/TuxThing/releases), click **More info**, then **Run anyway**. Want to check it first? Compare the file with `SHA256SUMS` on the same page, or read the code and build it yourself. If you have Smart App Control on in Windows 11, it may block the installer with no way around it.

- Now Playing comes from apps that show up in the Windows media overlay, such as Spotify and Firefox. The knob turns that app's level in the Windows volume mixer; the volume slider inside the app stays where it is. If Windows has no audio session for the app, the knob turns the system volume.
- The Car Thing's buttons, knob and macros control the PC, and any program on the PC can send those controls and run your macros too. To make it read-only, turn off **Controls** at the top of Settings; TuxThing restarts the service and remembers the choice.
- You need `adb`, see [adb on Windows](#adb-on-windows). Windows 10 lists the Car Thing in `adb devices` with its built-in WinUSB driver. If yours doesn't, install the [Google USB driver](https://developer.android.com/studio/run/win-usb), or use [Zadig](https://zadig.akeo.ie/) to install WinUSB for the device with USB ID `1d6b:1014`.
- Set the Car Thing up in the app with **Set up a Car Thing**, or with `tuxthing.exe setup` from the install folder.

TuxThing keeps its settings in `%APPDATA%\tuxthing` and its Car Things in `%LOCALAPPDATA%\tuxthing`.

### adb on Windows

`adb` is Google's tool that TuxThing uses to talk to the Car Thing over USB. Open **Terminal** or **PowerShell** from the Start menu and run:

```powershell
winget install Google.PlatformTools
```

Then open a new terminal and run `adb version`. If it prints a version, you're done.

If Windows doesn't know `winget`, install it by hand:

1. Download [SDK Platform-Tools for Windows](https://developer.android.com/tools/releases/platform-tools) from Google.
2. Right-click the zip, choose **Extract All…** and enter your user folder, for example `C:\Users\you`. The files are then in `C:\Users\you\platform-tools`. Leave them there.
3. Press Start, type `environment variables` and open **Edit environment variables for your account**.
4. In the upper list, select **Path** and click **Edit…**, then **New**. Enter the folder from step 2, `C:\Users\you\platform-tools`, and click **OK** in both windows.
5. Open a new terminal and run `adb version`.

TuxThing finds `adb` within a few seconds, without a restart.

## Controls

Swipe left or right to move between **Now Playing**, **Lyrics**, **Sports** and **Discord**. Lyrics only shows up for songs with synced lyrics, Sports only around a followed team's game, and Discord only during a call. Back returns to Now Playing.

| Input | Press or turn | Long press (0.6 s) |
|---|---|---|
| Knob | Volume of the player on screen | |
| Knob press | Play/pause | Seek mode, on Now Playing: each click moves 5 s. Press or wait 5 s to keep the spot, Back reverts |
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
| Tap the progress bar, then swipe | Scrub through the track. Tap again or wait 3 s to stop |
| Tap the volume popup on Now Playing | Mute |
| Drag the lyrics | Scroll. Lyrics follow the song again 4 s after you let go |
| Tap a lyric line twice | Play from that line |
| Swipe up or down on Sports | Next or previous game |

When the screen shows the idle clock or sits dimmed, your first touch or press wakes it and does nothing else.

| Knob volume | Idle clock |
|---|---|
| ![Volume popup for the player on screen](docs/screenshots/volume.png) | ![Idle clock](docs/screenshots/clock.png) |

## Settings

Open **TuxThing** from your app menu or the tray icon, then **Settings**. It covers lyrics, sports, the knob, seek, idle, the microphone, Discord, the Car Thing and button macros, and saves each change at once. The Car Thing section installs and uninstalls TuxThing on a Car Thing, shows its firmware version, USID and Bluetooth MAC, sets brightness, sleep times and automatic repair, and starts the setup of another one. You can restart it or power it off there too. **Controls** can be switched on Windows; on Linux it shows the current state. **Details** in the main window lists the service's checks with fixes, and **Logs** inside it the recent log.

TuxThing stores settings in `~/.config/tuxthing/config.toml` and macros in `~/.config/tuxthing/macros.toml`. You can edit both by hand; the service picks up changes within 2 seconds. Macros run unless the service is read-only (`--read-only`, or Controls off in Settings on Windows).

Macros run with `sh -c` in your home folder, or in Windows PowerShell on Windows. On Linux they can't use `sudo` or `pkexec`, because the service runs without the right to gain privileges.

```toml
[macros.1]
label = "Open Discord"
command = "discord"
```

The tray menu has **Restart Car Thing…** and **Power off Car Thing…**. The same Car Thing controls are on the command line:

```sh
tuxthing device info
tuxthing device brightness 40     # 1 to 100, or auto for the light sensor
tuxthing device reboot
tuxthing device power-off         # stays off until you unplug and replug it
```

Brightness applies to every Car Thing you set up and stays where you put it, also after a restart of the Car Thing. For the other commands, `--serial SERIAL` picks one when several are connected. `--yes` skips the question before a restart or power-off. A read-only service refuses brightness changes, restart and power-off.

## Discord voice page

The Discord page shows you who is talking in your call. It needs the official Discord desktop app. Discord lets an application's owner connect over its local RPC socket, so you create your own Discord application first. That takes about two minutes.

![Discord page with people in two rows, one speaking](docs/screenshots/discord.png)

To set it up:

1. Create an application at <https://discord.com/developers/applications>. Any name works.
2. Copy its Application ID and paste it into the desktop app's Settings → Discord.
3. Optional: on the application's OAuth2 page, turn on **Public Client**. TuxThing can then renew its access without asking you again.
4. Turn on **Voice page**, choose **Connect** and approve TuxThing in the Discord app.

You don't need a bot or a client secret. TuxThing reads your call from the Discord app on your PC and keeps its access token in your desktop keyring (Windows Credential Manager on Windows). It doesn't log or save names or call details.

On Linux the keyring needs `secret-tool`. On Arch, install `libsecret`; Fedora installs it by default. Without it, you have to connect again each time the service restarts.

During a call, you can swipe to the Discord page as the last page. It disappears when you hang up and won't open by itself. Anyone talking gets a white ring and three wave dots. With more than six people in the call, tap the arrows to page through groups of six.

To change someone's volume for yourself, tap them and turn the knob. Press the knob to mute them for you, and tap them again or press Back when you're done. With nobody selected, the knob controls music volume.

The buttons at the top of the page:

- **Move** lists the other voice channels in the server. Pick one, then confirm.
- **Mute** and **Deafen** set your Discord mute and deafen. M mutes you in Discord on this page and mutes your PC microphone on the others.
- **Leave** needs a one-second hold. A ring fills while you hold, and letting go early cancels.

If the song changes while you're on the Discord page, a pill with the title and artist drops in from the top for 4 seconds.

Set `demo = true` under `[discord]` in `config.toml` to try the page without Discord. You get a call with fictional people who take turns talking, and TuxThing doesn't contact Discord while it's on. The buttons work in the demo, and the call comes back 5 seconds after you leave it.

## Sports page

Turn on **Sports** in Settings and pick your teams from the NFL, NBA, MLB, NHL, MLS and WNBA. Their order is the order of the games on the Car Thing.

| Live game | Final, with runs by inning |
|---|---|
| ![A football game in the 4th quarter with the score, the clock and the down](docs/screenshots/sports.png) | ![A finished baseball game with runs per inning, hits and errors](docs/screenshots/sports-mlb.png) |

The teams and logos in the pictures are made up, for this README and the demo.

- The page joins the carousel 30 minutes before a followed team's game, with the start time, each team's record and the channel. It leaves 15 minutes after the final. Preseason games count.
- During the game it shows the score, the period and clock, and one line about the play: down and distance in the NFL, runners, outs and count in MLB, the last play elsewhere, and the last goal or card in MLS.
- When there is no such line, at halftime, between periods, in a delay or after the final, a line score takes its place: points per quarter, period, inning or half, with runs, hits and errors in baseball.
- A score that changes rolls its digits like a mechanical scoreboard.
- The screen never switches to the page by itself. While the idle clock shows, a live game's score sits under the date, or the start time before the game; several games take turns every 10 seconds.
- A delayed or postponed game says so for up to an hour, then leaves until play resumes.
- If ESPN stops answering, the last score stays, greyed, with its age, for 5 minutes. While the Car Thing is connected, **Details** in the desktop app then says the scores stopped answering.

The scores come from ESPN's public scoreboards, which ESPN doesn't document and may change. NBA, MLB, MLS and WNBA were built from past games and have not been checked against a live game yet (`docs/known-gaps.md`).

## Idle, dim and sleep

- Pause for 30 s on Now Playing and the Car Thing shows a full-screen clock.
- Leave it idle for 10 minutes with nothing playing and the PC dims the backlight. The Discord page stays lit during a call. The screen also dims after the same 10 minutes when the PC is away.
- Shut down or unplug the PC and the Car Thing turns its backlight off after 30 minutes. A button, knob turn or touch lights up the clock for 30 s. The screen wakes for good when the PC comes back.

## Privacy

Lyrics are off until you turn them on; the desktop app asks once. With lyrics on, the PC sends every track's title, artist, album and length to lrclib.net while the Car Thing is connected, to know whether to show the Lyrics page. That includes videos playing in your browser. It keeps the results in memory. The PC also downloads album art from the URL your player reports, such as Spotify's image CDN, and passes it to the Car Thing.

Sports is off until you turn it on; the desktop app asks once. With sports on, the PC asks ESPN for the day's scoreboard of each league you follow a team in, and for team lists and logos. The requests name leagues and dates, never your teams, apart from the logos of the teams in a followed game. It asks a few times a day, once a minute around a followed game while the Car Thing is connected, and every 10 seconds while the Sports page is on screen. With sports off, ESPN is never contacted.

With the Discord voice page on, the PC reads your call from the Discord app over a local socket. It contacts discord.com only to get or renew its access token, and downloads avatars of the people in your call from Discord's CDN. Names and call details stay in memory.

The Car Thing's web page listens on 127.0.0.1 only and rejects requests from other websites. Any program on this PC can still read what it shows, including what's playing and who is in your Discord call. Settings go through a socket only your user can open.

## Uninstall

```sh
tuxthing uninstall-device   # turns the Car Thing's stock apps back on, removes the sleep daemon, forgets it
systemctl --user disable --now tuxthing
sudo pacman -R tuxthing-desktop tuxthing      # Arch
sudo dnf remove tuxthing-desktop tuxthing     # Fedora
```

The Car Thing keeps the TuxThing loader page until you reflash it or reinstall DeskThing.

Turn off **Start at sign-in** in the tray menu before you remove the tray app. Your settings stay in `~/.config/tuxthing` and the list of Car Things in `~/.local/state/tuxthing`, along with a note that you closed the first setup (`desktop-setup-closed`); delete both folders if you don't want them. **Disconnect** in Settings → Discord removes the Discord login.

On Windows, run `tuxthing.exe uninstall-device` from the install folder, then uninstall TuxThing in Windows Settings. Tick "Delete the application data" to remove the settings and the Discord login too.

## Troubleshooting

Run `tuxthing doctor` first. It checks the service, the audio tools, adb, the udev rule, the settings and the Car Thing itself, and prints a fix for each problem. The desktop app shows the same checks under **Details**; on Windows that is the only place.

## Develop

You need stable Rust and Node 24. For the desktop app also the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) (WebKitGTK 4.1 on Linux).

```sh
make test     # the service's Rust checks and tests, the Node tests, the ES2018 check, the desktop type check and build
make dev      # the service in demo mode on port 8781, with an invented player, call and games
```

- Stop the installed service first (`systemctl --user stop tuxthing`); it uses the same port. Unplug the Car Thing too, or it shows the demo. The demo uses your own settings, and macros really run.
- `make test` skips the MPRIS test without `dbus-daemon`. The desktop window tests are separate: `npm test` in `desktop/`, after a build, with Chrome or Chromium installed.
- Open <http://127.0.0.1:8781/> for the desktop preview. Arrow keys or the mouse wheel act as the knob, Enter presses it, 1 to 4, M and Esc map to the buttons, PageUp/PageDown change pages, and J/K change the game on the Sports page. Mouse drags act as touch. The demo plays invented NFL, MLB and MLS games in a loop, with fictional teams and logos, and never contacts ESPN.
- `cd desktop && npm ci && npm run dev` runs the desktop app against the running service.
- The Car Thing runs Chromium 69. Keep the files in `web/` to ES2018: no `?.`, `??`, class fields or `globalThis`. In CSS, skip flexbox `gap`, `inset`, `aspect-ratio` and `backdrop-filter`, and animate only `transform` and `opacity`. `make test` runs `scripts/check-es2018.js`, which flags newer syntax, interfaces and CSS in `web/` and the loader. To run it by itself, install its parser first: `npm ci --prefix scripts`.
- The service has the files in `web/` built in, so rebuild and restart it after an edit. Then reload the Car Thing's page: run `adb forward tcp:9222 tcp:2222` and send `Page.reload` over the Chrome DevTools Protocol at `http://127.0.0.1:9222/json`. The same connection takes screenshots of the real screen.
- `docs/plans/rust-pilot.md` documents the service, the desktop app and the hardware checklist, `docs/known-gaps.md` what is still open, and [SPEC.md](SPEC.md) the WebSocket protocol and the Car Thing's behaviour.
- `packaging/rust/README.md` explains the packages and the Windows installer, and [RELEASING.md](RELEASING.md) the releases and the CI pipeline, which tests every merge request and builds the Arch packages and the Windows installer for each tag.

### Hardware notes

- `adb reverse --list` and `adb reverse --remove` crash adbd on this firmware, and the Car Thing then stays off USB until you replug it. TuxThing tracks its reverse rules per adb `transport_id` and only ever adds them.
- The Car Thing runs its own ambient-light brightness daemon (`sp-als-backlight`), which undoes brightness writes within seconds. TuxThing stops it while the screen is dimmed or asleep, and for as long as you set a fixed brightness.
- `bl_power` has no effect on this panel. Its backlight is inverted: raw level 1 is brightest, 255 is dark, and 0 cuts the power. TuxThing's percentages run from 1 % (raw 235, the darkest level the stock light sensor program picks) to 100 % (raw 1).
- The kernel is aarch64 but userspace is 32-bit, so input events are 16 bytes.
- The Car Thing has two system slots, `_a` and `_b`. The bootloader takes one of 7 tries on every boot and changes slot when none are left, unless something marks each boot as good. The stock app did that; now TuxThing's sleep daemon does, after a minute of uptime with Chromium running. If you unplug it early in its boot a few times, it can still start from the other slot, which may have the stock software. TuxThing reinstalls itself the next time that Car Thing connects, and `tuxthing doctor` names the slot.
- The stock Spotify app (`qt-superbird-app`) keeps 60% of a CPU core busy after Spotify's shutdown. Setup turns it off along with the OTA updater and Bluetooth.

## Layout

```
rust/            the service: MPRIS and SMTC, volume, mic, macros, lyrics, sports, Discord, adb device manager, setup, doctor
desktop/         Tauri 2 tray and settings app, and the Windows installer
web/             Car Thing UI (Chromium 69), compiled into the service, with node tests
device/          loader page and sleep daemon that setup installs on the Car Thing
packaging/rust/  Arch, AUR and Fedora packages, systemd units, udev rules, desktop entry
docs/            design notes, known gaps, screenshots
ci/              the scripts the GitLab pipeline runs
scripts/         release script, ES2018 check, sports fixtures and recorder
```

## License

MIT. See [LICENSE](LICENSE).
