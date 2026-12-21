# Known gaps

The Python service was removed in 1.0.0-alpha.2 without the parity gate that was planned for it (owner decision, 2026-12-20: "Lets go all in on rust", then "Remove Python now"). The gate wanted every row of a parity table done, the hardware checklist in `docs/plans/rust-pilot.md` passed on Linux and Windows, and a week of daily use on each. What it still listed as open:

## Not tested

- Windows (the rest passed on Windows 10 22H2 on 2026-12-20, see `rust-pilot.md`): a second Windows account (the admin pipe, and the installer leaving another user's TuxThing running), an interactive install through the SmartScreen warning, the Spotify desktop app's icon, a player without an icon, and Windows 11.
- The hardware checklist in `rust-pilot.md` on a real Car Thing, on both platforms: install and recovery from an interrupted install, device keys (steps 13 to 15), `no permissions` (16), restart takeover (17), `doctor` on the device (21), slot switches (22).
- The live mirror and screenshot on the Car Thing's Chrome 69.
- The udev rule through a real replug after login; a real PipeWire session under the packaged unit.
- The Linux tray and flyout on niri with DMS, and with other real tray hosts.
- The desktop packages: `aur-desktop` has not been built, and the desktop RPM only in a small container with reduced build settings.

## Not done

- The desktop app has no view for the live mirror or screenshots (the admin operations exist).
- `doctor` does not port Python's warnings for a leftover `ctp-sleepd` or for Chromium or the backlight not running.
- `setup` does only the Car Thing part; dependencies, the udev rule and the user service come from the package.
- The service polls players and audio once a second instead of subscribing to events (measure first).
- Stronger unit sandboxing waits for macros to start through `systemd-run --user` (`packaging/rust/README.md`).
- Publishing: the Rust tree and tag on GitHub, the AUR packages once account registration reopens, and the COPR packages (the existing `tuxthing` package switched to `packaging/rust/fedora/tuxthing.spec`, plus `tuxthing-desktop`).
- Python's `devices.json` is not imported: Car Things set up by Python are enrolled again with `tuxthing setup --serial SERIAL`.
