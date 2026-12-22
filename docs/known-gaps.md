# Known gaps

The Python service was removed in 1.0.0-alpha.2 without the parity gate that was planned for it (owner decision, 2026-12-20: "Lets go all in on rust", then "Remove Python now"). The gate wanted every row of a parity table done, the hardware checklist in `docs/plans/rust-pilot.md` passed on Linux and Windows, and a week of daily use on each. What it still listed as open:

## Not tested

- The signed Windows installer from CI, and updating to a higher version with it. The unsigned one passed on Windows 10 22H2 on 2026-12-22: install through SmartScreen over a running copy, every screen, a Car Thing, uninstall and reinstall.
- The `github-release` and `copr` jobs against the real GitHub and COPR. `ci/release.test.mjs` runs them against local repositories and fake tools.
- Windows (the rest passed on Windows 10 22H2 on 2026-12-20, see `rust-pilot.md`): a second Windows account (the admin pipe, and the installer leaving another user's TuxThing running), the Spotify desktop app's icon, a player without an icon, and Windows 11.
- The hardware checklist in `rust-pilot.md` on a real Car Thing, on both platforms: install and recovery from an interrupted install, device keys (steps 13 to 15), `no permissions` (16), restart takeover (17), `doctor` on the device (21), slot switches (22).
- The live mirror and screenshot on the Car Thing's Chrome 69.
- Power off (`sync; poweroff`, checklist step 28) has not run on a Car Thing. The rest of steps 24 to 35, 37, 43 to 45 and 47 ran on one on Linux on 2026-12-21 and 22, with a single Car Thing. Not repeated after its fix: forgetting a Car Thing (32), which passes in the tests only.
- The udev rule through a real replug after login; a real PipeWire session under the packaged unit.
- The Linux tray and flyout on niri with DMS, and with other real tray hosts.
- The desktop packages: `aur-desktop` has not been built, and the desktop RPM only in a small container with reduced build settings.
- The sports page on a real Car Thing (checklist steps 48 to 57): it ran without errors in an x86 build of Chromium 69.0.3497.0, but not on the device's own build, GPU, fonts or touch panel. Also untested: a real ESPN game end to end, Windows, and the desktop's Sports settings against the real service. A live scoreboard for MLB, MLS, WNBA and NBA has not been seen; see Sports in `rust-pilot.md`.

## Not done

- A forgotten Car Thing that is still plugged in can read HTTP `/status` (title, artist, player names, shortened serials) and already published images through the device port while another Car Thing is enrolled. It gets no control, and unplugging it ends this.
- The desktop app has no view for the live mirror or screenshots (the admin operations exist).
- `doctor` does not port Python's warnings for a leftover `ctp-sleepd` or for Chromium or the backlight not running.
- `setup` does only the Car Thing part; dependencies, the udev rule and the user service come from the package.
- The service polls players and audio once a second instead of subscribing to events (measure first).
- Stronger unit sandboxing waits for macros to start through `systemd-run --user` (`packaging/rust/README.md`).
- Publishing: the Rust tree and tag on GitHub, the AUR packages once account registration reopens, and the COPR packages (the existing `tuxthing` package switched to `packaging/rust/fedora/tuxthing.spec`, plus `tuxthing-desktop`).
- Python's `devices.json` is not imported: Car Things set up by Python are enrolled again with `tuxthing setup --serial SERIAL`.
