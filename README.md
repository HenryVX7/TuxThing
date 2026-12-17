# TuxThing

TuxThing turns a Spotify Car Thing into a desk screen for your Linux PC. A small service on the PC drives the Car Thing over USB, so it keeps working after Spotify's shutdown and needs no account.

| Now Playing | Lyrics | Stats |
|---|---|---|
| ![Now Playing](docs/screenshots/now-playing.png) | ![Synced lyrics](docs/screenshots/lyrics.png) | ![PC stats](docs/screenshots/stats.png) |

- **Now Playing** for any MPRIS player: Spotify, Firefox and YouTube, mpv. The screen shows album art and progress, and updates the moment a track changes.
- **Volume knob** that follows the player on screen (Spotify's volume, Firefox's volume) and falls back to system volume.
- **Synced lyrics** from [lrclib.net](https://lrclib.net). Drag to scroll, tap a line twice to jump to it.
- **PC stats**: CPU and GPU load and temperature, VRAM, RAM, with 60 second graphs.
- **Mic mute** on the M button, with a red badge while muted.
- **Macros**: long-press 1, 3 or 4 to run your own commands.
- **Discord voice page** that shows who is speaking in your call, with per-person volume, mute, deafen, move and leave. See [Discord voice page](#discord-voice-page).
- **Idle clock, dimming, and sleep.** The screen turns off after 30 minutes without the PC.
- **Settings page** in your browser, with a live mirror of the Car Thing's screen.

## Requirements

- A Car Thing flashed with DeskThing or ThingLabs firmware. TuxThing does not flash firmware; follow the [DeskThing guide](https://deskthing.app) or [superbird-tool](https://github.com/Car-Thing-Hax-Community/superbird-tool) first.
- Linux with PipeWire or PulseAudio, Python 3.11 or newer, and a systemd user session. See [Supported distributions](#supported-distributions).
- Close the DeskThing desktop app before you start. It ships its own `adb`, and the two fight over the device.

## Supported distributions

I use TuxThing with a real Car Thing on Arch Linux and on Fedora 44. The Fedora 45 package also builds and runs in a clean container. The other rows come from what TuxThing needs: Python 3.11 or newer, PipeWire or PulseAudio, a systemd user session, `adb` and udev. If you try one, open an issue with what happened.

| Distribution | Status | How to install |
|---|---|---|
| Arch, EndeavourOS, CachyOS, Manjaro | Tested on Arch | Arch package |
| Fedora 44 | Tested on Fedora 44 | COPR |
| Fedora 45 | Package tested in a container | COPR |
| Debian 12+, Ubuntu 24.04+, Linux Mint 22+, Pop!_OS 24.04 | Expected to work | From source |
| openSUSE Tumbleweed | Expected to work | From source |
| Ubuntu 22.04, Linux Mint 21 | Needs Python 3.11 | From source, with a newer Python |
| NixOS, Fedora Silverblue, Bazzite, SteamOS | Needs extra work | Add the udev rule through your system configuration |
| Distros without systemd (Void, Alpine, Artix, Gentoo with OpenRC) | Runs, without service management | Start `tuxthing serve` from your init system; `tuxthing setup` can't manage the service |

## Install

### Arch

Download `tuxthing-<version>-1-any.pkg.tar.zst` from the [latest release](https://github.com/HenryVX7/TuxThing/releases/latest) and install it:

```sh
sudo pacman -U ./tuxthing-*-any.pkg.tar.zst
```

To build the package yourself instead:

```sh
git clone https://github.com/HenryVX7/TuxThing.git
cd TuxThing
make package
sudo pacman -U /tmp/tuxthing-pkg-build/tuxthing-*.pkg.tar.zst
```

### Fedora

Install from the [COPR repository](https://copr.fedorainfracloud.org/coprs/henryvx/TuxThing/). dnf then updates TuxThing with the rest of your system:

```sh
sudo dnf copr enable henryvx/TuxThing
sudo dnf install tuxthing
```

You can also download the RPM for your Fedora release from the [latest release](https://github.com/HenryVX7/TuxThing/releases/latest) and install it with `sudo dnf install ./tuxthing-*.fc45.noarch.rpm`. The spec file is in `packaging/fedora/`.

### Then run setup

Plug in the Car Thing, then run setup as your normal user:

```sh
tuxthing setup
```

### Other distributions (from source)

Install the dependencies. Package names can differ between releases.

```sh
sudo dnf install python3-aiohttp python3-dbus-next android-tools pulseaudio-utils      # Fedora
sudo apt install python3-aiohttp python3-dbus-next adb pulseaudio-utils               # Debian, Ubuntu, Mint
sudo zypper install python3-aiohttp python3-dbus-next android-tools pulseaudio-utils  # openSUSE
```

Clone into `~/Applications/tuxthing`, since the user service from a checkout expects that path. Then install the udev rule and run setup from the checkout:

```sh
git clone https://github.com/HenryVX7/TuxThing.git ~/Applications/tuxthing
cd ~/Applications/tuxthing
python3 -m venv --system-site-packages .venv && .venv/bin/pip install --no-deps -e .
sudo install -m644 packaging/arch/60-tuxthing.rules /etc/udev/rules.d/60-tuxthing.rules
sudo udevadm control --reload-rules
.venv/bin/tuxthing setup
```

### What setup does

Setup enables the user service, waits for the Car Thing, installs the loader page and sleep daemon on it, turns off the unused stock apps, and checks the result. You can run it again at any time. Run `tuxthing doctor` when something looks wrong; it explains each problem and how to fix it.

## Set up with an AI agent

The repo ships an agent skill at [`skills/tuxthing-setup/`](skills/tuxthing-setup/SKILL.md). It walks a coding agent through the prerequisites, install, `tuxthing setup`, verification and troubleshooting, and it asks before any `sudo` command.

To use it with Claude Code, copy the folder into your skills directory:

```sh
cp -r skills/tuxthing-setup ~/.claude/skills/
```

Other agents that read `SKILL.md` files work the same way; check your agent's docs for its skills folder. Then paste this prompt:

> Set up TuxThing on this machine using the tuxthing-setup skill. My Car Thing is plugged in over USB. Ask me before running anything with sudo, and finish when `tuxthing doctor` reports no problems.

If your agent has no skill support, point it at `skills/tuxthing-setup/SKILL.md` in the prompt instead.

## Controls

Swipe left or right to move between **Now Playing**, **Lyrics** and **Stats**. Back returns to Now Playing.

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

Open **TuxThing Settings** from your app menu, or go to <http://127.0.0.1:8780/settings>. Press `/` to search for a setting. Try `volume step` or `sleep`.

In **Overview**, you can watch the live screen or pause the mirror. Choose **Open desktop preview** to try the controls with your mouse and keyboard. Use **Back to settings** to return in the same tab.

![Settings page with status and a live mirror of the Car Thing](docs/screenshots/settings.png)

<details>
<summary>Button macros</summary>

![Macros for buttons 1, 3 and 4](docs/screenshots/settings-macros.png)

</details>

You can change the knob, timers, microphone and screen pages without pressing Save. For button commands, choose **Save macros** or **Discard changes**. **Test** runs the saved command on your PC.

TuxThing stores settings in `~/.config/tuxthing/config.toml` and macros in `~/.config/tuxthing/macros.toml`. You can edit both by hand; the service picks up changes within 2 seconds.

## Discord voice page

The Discord page shows you who is talking in your call. It needs the official Discord desktop app. Discord lets an application's owner connect over its local RPC socket, so you create your own Discord application first. That takes about two minutes.

![Discord page with people in two rows, one speaking](docs/screenshots/discord.png)

To set it up:

1. Create an application at <https://discord.com/developers/applications>. Any name works.
2. Copy its Application ID and paste it into Settings → Preferences → Discord voice.
3. Optional: on the application's OAuth2 page, turn on **Public Client**. TuxThing can then renew its access without asking you again.
4. Turn on **Discord voice page**, choose **Connect** and approve TuxThing in the Discord app.

You don't need a bot or a client secret. TuxThing reads your call from the Discord app on your PC and keeps its access token in your desktop keyring. It doesn't log or save names or call details.

During a call, you can swipe to the Discord page as the last page. It disappears when you hang up and won't open by itself. Anyone talking gets a white ring and three wave dots. With more than six people in the call, tap the arrows to page through groups of six.

To change someone's volume for yourself, tap them and turn the knob. Press the knob to mute them for you, and tap them again or press Back when you're done. With nobody selected, the knob controls music volume.

The buttons at the top of the page:

- **Move** lists the other voice channels in the server. Pick one, then confirm.
- **Mute** and **Deafen** set your Discord mute and deafen. M mutes you in Discord on this page and mutes your PC microphone on the others.
- **Leave** needs a one-second hold. A ring fills while you hold, and letting go early cancels.

If the song changes while you're on the Discord page, a pill with the title and artist drops in from the top for 4 seconds.

Turn on **Demo call** to try the page without Discord. You get a call with fictional people who take turns talking, and TuxThing doesn't contact Discord while it's on. The buttons work in the demo, and the call comes back 5 seconds after you leave it.

## Idle, dim and sleep

- Pause for 30 s on Now Playing and the Car Thing shows a full-screen clock.
- Leave it idle for 10 minutes with nothing playing and the PC dims the backlight.
- Shut down or unplug the PC and the Car Thing turns its backlight off after 30 minutes. A button, knob turn or touch lights up the clock for 30 s. The screen wakes for good when the PC comes back.

## Privacy

TuxThing talks to one outside service unless you turn on the Discord voice page. While you have the Lyrics page open, the PC sends the current track's title, artist, album and length to lrclib.net and keeps the results in memory. Turn lyrics off in Settings to stop that. The PC also downloads album art from the URL your player reports, such as Spotify's image CDN, and passes it to the Car Thing.

With the Discord voice page on, the PC reads your call from the Discord app over a local socket. It contacts discord.com only to get or renew its access token, and downloads avatars of the people in your call from Discord's CDN. Names and call details stay in memory.

The settings page and its API listen on 127.0.0.1 only, and the API rejects requests from other websites.

## Uninstall

```sh
tuxthing uninstall-device   # turns the Car Thing's stock apps back on, removes the sleep daemon
systemctl --user disable --now tuxthing
sudo pacman -R tuxthing      # Arch
sudo dnf remove tuxthing     # Fedora
```

The Car Thing keeps the TuxThing loader page until you reflash it or reinstall DeskThing.

## Troubleshooting

Run `tuxthing doctor` first. [`skills/tuxthing-setup/troubleshooting.md`](skills/tuxthing-setup/troubleshooting.md) lists symptoms and fixes for the common problems: missing permissions, a Car Thing stuck on "Waiting for PC", a screen that never sleeps, lyrics that don't show, and Discord connection problems.

## Develop

```sh
python3 -m venv .venv && .venv/bin/pip install -e . pytest pytest-asyncio
make test     # pytest + node --test web/test/
make dev      # run from the checkout on port 8781, without touching the Car Thing
```

- Open <http://127.0.0.1:8781/> for the desktop preview. Arrow keys or the mouse wheel act as the knob, Enter presses it, 1 to 4, M and Esc map to the buttons, and PageUp/PageDown change pages. Mouse drags act as touch.
- The Car Thing runs Chromium 69. Keep the files in `web/` (outside `web/settings/`) to ES2018: no `?.`, `??`, class fields or `globalThis`. In CSS, skip flexbox `gap`, `inset`, `aspect-ratio` and `backdrop-filter`, and animate only `transform` and `opacity`.
- To reload the Car Thing's page after you edit `web/`, run `adb forward tcp:9222 tcp:2222` and send `Page.reload` over the Chrome DevTools Protocol at `http://127.0.0.1:9222/json`. The same connection takes screenshots of the real screen.
- [SPEC.md](SPEC.md) documents the design and the WebSocket and settings APIs.
- `packaging/aur/README.md` and `packaging/fedora/README.md` explain how to build and publish the AUR and Fedora packages.

### Hardware notes

- `adb reverse --list` and `adb reverse --remove` crash adbd on this firmware, and the Car Thing then stays off USB until you replug it. TuxThing tracks its reverse rules per adb `transport_id` and only ever adds them.
- The Car Thing runs its own ambient-light brightness daemon (`sp-als-backlight`), which undoes brightness writes within seconds. TuxThing stops it while dimmed or asleep.
- `bl_power` has no effect on this panel. Brightness 0 turns the backlight off.
- The kernel is aarch64 but userspace is 32-bit, so input events are 16 bytes.
- The Car Thing has two system slots, `_a` and `_b`. If you unplug it during boot a few times, it can start from the other slot, which still has the stock software. TuxThing reinstalls itself the next time that Car Thing connects, and `tuxthing doctor` names the slot.
- The stock Spotify app (`qt-superbird-app`) keeps 60% of a CPU core busy after Spotify's shutdown. Setup turns it off along with the OTA updater and Bluetooth.

## Layout

```
tuxthing/        PC service: MPRIS, volume, mic, macros, lyrics, stats, settings API, adb device manager, setup
web/             Car Thing UI (Chromium 69) and settings page, with node tests
device/          loader page and sleep daemon that setup installs on the Car Thing
packaging/       Arch PKGBUILD, AUR PKGBUILD, Fedora spec, systemd unit, udev rule, desktop entry
skills/          agent skill for guided setup
tests/           pytest suite
```

## License

MIT. See [LICENSE](LICENSE).
