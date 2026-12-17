# TuxThing troubleshooting

Match the symptom, apply the fix, then re-run `tuxthing doctor`.

## Car Thing not detected / `adb devices` empty

- Check `lsusb` for `1d6b:1014` (DeskThing/ThingLabs firmware) or `18d1:4e40`. Nothing listed means a cable, port or power problem: try a direct USB port on the PC and a known data-capable cable.
- Close the DeskThing desktop app; it runs a different adb that kills the system adb server.

## `no permissions` in `adb devices`

The udev rule is missing or adb started before the user's login ACLs applied.

- Confirm a rule for `1d6b:1014` exists (`/usr/lib/udev/rules.d/60-tuxthing.rules` or `/etc/udev/rules.d/`). Installing it needs sudo; ask first.
- Then `adb kill-server` (TuxThing also does this on its own after a few seconds) and re-plug.

## Car Thing drops off USB right after a command

Use only `adb reverse tcp:8780 tcp:8780` to add the port mapping. `adb reverse --list` and `--remove` crash adbd on this firmware, and the Car Thing then stays off USB until the user unplugs and replugs it. The service tracks its reverse rules itself, so add the mapping and leave the listing to the service.

## Screen stuck on "Waiting for PC"

- `systemctl --user status tuxthing` must be active; check `journalctl --user -u tuxthing -n 50`.
- Port 8780 must be free (`ss -ltnp | grep 8780`).
- The service log should show `adb reverse … applied` and `client hello (device=True)`. If reverse is never applied, see the two sections above.

## Screen never dims or sleeps

- The Car Thing runs its own ambient-light brightness daemon (`supervisorctl status backlight`); TuxThing pauses it while dimmed. Brightness 0 is how "off" works on this panel; `bl_power` has no effect.
- Sleep-without-PC is the on-device `tuxthing-sleepd` program: `adb shell supervisorctl status tuxthing-sleepd` should be RUNNING. Re-run `tuxthing setup --device-only` to reinstall it.

## Stock Spotify screen is back after replugging

Unplugging the Car Thing while it boots can make it switch to its other system slot, which still has the stock software. `tuxthing doctor` then reports "running its stock Spotify software again" and shows the slot (`_a` or `_b`).

- The service reinstalls TuxThing on its own the next time a Car Thing set up on this PC is plugged in (Settings → Clock & dimming → Reinstall automatically).
- To fix it by hand, run `tuxthing setup --device-only` or use Settings → System → Reinstall loader.

## Knob changes the wrong volume

The knob follows the player on screen and falls back to system volume when that player has no audio stream. Switch to system-only in Settings → Knob & volume if preferred.

## Lyrics never appear

Lyrics come from lrclib.net and only cover songs it knows; videos and podcasts usually have none. Check Settings → Features → Lyrics is on, and that the PC has internet access.

## Discord: "Discord not running"

TuxThing talks to the Discord desktop app on this PC, not the browser version. Start the Discord app and wait a few seconds; the status in Settings → Preferences → Discord voice updates on its own.

## Discord: "Needs approval" after about a week

Discord access tokens expire after a week. TuxThing can only renew them when the Discord application is a Public Client. On the application's OAuth2 page in the Discord Developer Portal, turn on Public Client, then choose Connect once more and approve in Discord.

## Discord: Connect fails with an error

- Discord only lets the application's owner and the testers they add connect. The Discord account in the desktop app must be one of them.
- Check the Application ID in Settings: it comes from the application's General Information page and is digits only. "Discord refused the connection" usually means a wrong ID.
- Approve the prompt in the Discord app within 2 minutes. Choose Connect again if it timed out.

## Discord page never appears

- Settings → Preferences → Discord voice page must be on, and the status must read Connected, In a call or Demo call.
- The page only exists while you are in a voice call. Join one, then swipe to the last page.
- Stage channels aren't supported. Server voice channels, direct calls and group calls are.

## Restore the Car Thing's stock apps

`tuxthing uninstall-device` re-enables the stock daemons and removes the sleep daemon. The loader page stays until the user reflashes the firmware or reinstalls DeskThing.
