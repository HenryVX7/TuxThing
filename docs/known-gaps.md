# Known gaps

The Python service was removed in 1.0.0-alpha.2 without the parity gate that was planned for it (owner decision, 2026-12-20: "Lets go all in on rust", then "Remove Python now"). The gate wanted every row of a parity table done, the hardware checklist in `docs/plans/rust-pilot.md` passed on Linux and Windows, and a week of daily use on each. What it still listed as open:

## Not tested

- The signed Windows installer from CI, and updating to a higher version with it. The unsigned one passed on Windows 10 22H2 on 2026-12-22: install through SmartScreen over a running copy, every screen, a Car Thing, uninstall and reinstall.
- Two paths of the `github-release` job against the real GitHub: a retry after a half-finished publish, and a public `main` that was edited there. `ci/release.test.mjs` runs both against local repositories and fake tools. The plain path of `github-release` and `copr` published 1.0.0-alpha.3 on 2026-12-22.
- Windows (the rest passed on Windows 10 22H2 on 2026-12-20, see `rust-pilot.md`): a second Windows account (the admin pipe, and the installer leaving another user's TuxThing running), the Spotify desktop app's icon, a player without an icon, and Windows 11.
- The hardware checklist in `rust-pilot.md` on a real Car Thing, on both platforms: install and recovery from an interrupted install, device keys (steps 13 to 15), `no permissions` (16), restart takeover (17), `doctor` on the device (21), slot switches (22).
- The live mirror and screenshot on the Car Thing's Chrome 69.
- Power off (`sync; poweroff`, checklist step 28) has not run on a Car Thing. The rest of steps 24 to 35, 37, 43 to 45 and 47 ran on one on Linux on 2026-12-21 and 22, with a single Car Thing. Not repeated after its fix: forgetting a Car Thing (32), which passes in the tests only.
- The udev rule through a real replug after login; a real PipeWire session under the packaged unit.
- The Linux tray and flyout on niri with DMS, and with other real tray hosts.
- The desktop packages: `aur-desktop` has not been built. CI builds and installs the Arch packages on every tag, and the RPMs in a release test, but nothing starts the app from them there.
- The sports page on a real Car Thing (checklist steps 48 to 57): it ran without errors in an x86 build of Chromium 69.0.3497.0, but not on the device's own build, GPU, fonts or touch panel. Also untested: a real ESPN game end to end, Windows, and the desktop's Sports settings against the real service. A live scoreboard for MLB, MLS, WNBA and NBA has not been seen; see Sports in `rust-pilot.md`.
- The rest of the changes of 2026-12-23 on a real Car Thing (checklist steps 61 to 63): `alive` in place of a state every second, and `adb devices` only on a change. The tests use a fake adb. Step 58 for a song and step 59, the audio events on PipeWire, passed on Arch on 2026-12-24 at `67e4d46`.
- The clock after a lost Discord call (step 58). At `67e4d46` the call stayed on screen on the Car Thing. That is fixed since, but the fix has run in the page tests only.
- The changes of 2026-12-24 on a real Car Thing (steps 64 to 69): the load of the page and the sleep daemon, the stepped dot, dimming while the PC is away, a dimmed screen after the sleep daemon restarts, smaller covers and logos, and saving the Discord login again with a real keyring.
- From Spotify's software to TuxThing (steps 70 to 75). Thing Labs 8.9.2 has not been flashed through Terbium by us: its files match the format Terbium expects, and the steps come from Terbium's own pages, read on 2026-12-24. The desktop's buttons that open the two pages are compiled and linted for Windows and tested with a stand-in on Linux, not with a real browser. The setup's steps ran in Chrome with a stand-in for the app, not in WebKitGTK or WebView2, and the drawing of the buttons, made to scale, has not been held next to a Car Thing. Finding adb through the registry's `PATH` on Windows and keeping the window open beside the browser are compiled, and tested only in their platform-free parts. The refusal of other firmware ran against a fake Car Thing without `supervisord` and the Spotify app folder, not on Nocturne or another real one.
- Windows: how the volume and the microphone behave when a device goes away or can't be read (step 60). That code is compiled and linted only.

## Not done

- A forgotten Car Thing that is still plugged in can read HTTP `/status` (title, artist, player names, shortened serials) and already published images through the device port while another Car Thing is enrolled. It gets no control, and unplugging it ends this.
- The desktop app has no view for the live mirror or screenshots (the admin operations exist).
- `doctor` does not port Python's warnings for a leftover `ctp-sleepd` or for Chromium or the backlight not running.
- `setup` does only the Car Thing part; dependencies, the udev rule and the user service come from the package.
- The service polls players once a second, and on Windows the audio too while a page is connected. On Linux `pactl subscribe` triggers the audio reads.
- Stronger unit sandboxing waits for macros to start through `systemd-run --user` (`packaging/rust/README.md`).
- Publishing: the AUR packages, once account registration reopens. GitHub and COPR have had the Rust version since 1.0.0-alpha.3.
- Python's `devices.json` is not imported: Car Things set up by Python are enrolled again with `tuxthing setup --serial SERIAL`.
