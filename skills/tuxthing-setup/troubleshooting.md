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

## Knob changes the wrong volume

The knob follows the player on screen and falls back to system volume when that player has no audio stream. Switch to system-only in Settings → Knob & volume if preferred.

## Lyrics never appear

Lyrics come from lrclib.net and only cover songs it knows; videos and podcasts usually have none. Check Settings → Features → Lyrics is on, and that the PC has internet access.

## Restore the Car Thing's stock apps

`tuxthing uninstall-device` re-enables the stock daemons and removes the sleep daemon. The loader page stays until the user reflashes the firmware or reinstalls DeskThing.
