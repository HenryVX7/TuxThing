---
name: tuxthing-setup
description: Set up, verify or troubleshoot TuxThing, the Linux companion that turns a Spotify Car Thing into a desk screen. Use when the user wants to install TuxThing, connect or reconnect a Car Thing, or when `tuxthing doctor` reports a problem.
---

# TuxThing setup

TuxThing has two halves: a user service on the Linux PC (`tuxthing.service`) and a small loader page on the Car Thing that pulls the UI from the PC over USB (`adb reverse`). Setup is done when **`tuxthing doctor` exits 0** and the Car Thing shows the now-playing screen.

Work through the steps in order. Each ends on a check; move on only when the check passes. Ask the user before any command that needs `sudo`, flashes firmware, or reboots their Car Thing, and say what it does first.

## 1. Prerequisites

Confirm with the user:

- The Car Thing runs **DeskThing/ThingLabs-compatible firmware** (adb + Chromium kiosk). Stock Spotify firmware does not work. If it isn't flashed, point them to the DeskThing flashing guide (https://deskthing.app) or superbird-tool (https://github.com/Car-Thing-Hax-Community/superbird-tool), and stop until it is. TuxThing does not flash firmware.
- The PC runs Linux with **PipeWire** and a systemd user session.
- DeskThing's desktop app is closed. It ships its own adb that fights the system one.

Check: the user has confirmed all three.

## 2. Install the package

- **Arch / pacman**: download `tuxthing-<version>-1-any.pkg.tar.zst` from the latest GitHub release, or build it with `make package`, then `sudo pacman -U <file>` (ask first: needs sudo). `make package` writes to `/tmp/tuxthing-pkg-build/`. This installs the udev rule, the user service and the `tuxthing` command.
- **Fedora / dnf**: download the RPM for the user's Fedora release from the latest GitHub release, then `sudo dnf install ./<file>.rpm` (ask first: needs sudo). dnf pulls in the dependencies.
- **From a git checkout (development)**: `python3 -m venv .venv && .venv/bin/pip install -e .` and install the udev rule from `packaging/arch/60-tuxthing.rules` into `/etc/udev/rules.d/` (sudo), then `sudo udevadm control --reload-rules`.

Check: `tuxthing --version` prints a version.

## 3. Run setup

Plug the Car Thing into the PC (a direct port is most reliable) and run:

```sh
tuxthing setup
```

It checks dependencies, enables the user service, waits for the Car Thing, installs the loader and sleep daemon on it, and disables unused stock apps. It is safe to re-run. Read its output: every line should be ✓; act on any ✗ or ! it prints.

Check: setup finished without ✗ lines.

## 4. Verify

```sh
tuxthing doctor
```

Check: exit code 0, and the user confirms the Car Thing shows the now-playing screen (or a clock with nothing playing). If anything fails, open [troubleshooting.md](troubleshooting.md) and match the symptom.

## 5. Optional: Discord voice page

Ask the user whether they want the Car Thing to show who is speaking in their Discord calls. Skip this step if not. They need their own Discord application, because Discord only lets an application's owner connect to it this way.

The user does these steps; you can't do them for them:

1. Create an application at https://discord.com/developers/applications (any name) and copy its Application ID from General Information.
2. Optional, recommended: on the OAuth2 page, turn on Public Client so TuxThing can renew its access. Without it, Discord asks for approval again after a week.
3. In Settings → Preferences → Discord voice, paste the Application ID, turn on Discord voice page, choose Connect, and approve TuxThing in the Discord desktop app within 2 minutes.

No bot or client secret is needed. The token goes into the desktop keyring.

Check: the Discord status in Settings reads Connected (or In a call), and the Discord page appears on the Car Thing while the user is in a voice call. To try the page without Discord, turn on Demo call. If something fails, see the Discord sections of [troubleshooting.md](troubleshooting.md).

## 6. Hand-off

Tell the user:

- Settings live at http://127.0.0.1:8780/settings (also "TuxThing Settings" in the app menu): macros, mic, timings, features, device actions, live screen mirror, logs.
- Controls: knob = volume of the player on screen, press = play/pause, 1/3 = prev/next, 4 = switch player, M = mic mute, swipe = pages (Now Playing, Lyrics, Stats).
- `tuxthing doctor` is the first thing to run when something looks wrong.
