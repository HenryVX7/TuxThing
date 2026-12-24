# TuxThing packages

The service ships as `tuxthing` and the status window as `tuxthing-desktop`. Since 1.0.0-alpha.2 they replace the `tuxthing-rs` and `tuxthing-rs-desktop` packages and the Python `tuxthing` 0.x (owner decision, 2026-12-20). Moving over is in [Upgrading from tuxthing-rs or Python](#upgrading-from-tuxthing-rs-or-python).

| Path | Builds |
|---|---|
| `arch/PKGBUILD` | `tuxthing` from a local source tarball |
| `aur/PKGBUILD` | `tuxthing` from the GitHub tag |
| `arch-desktop/PKGBUILD` | `tuxthing-desktop`, the status window, from a local source tarball |
| `aur-desktop/PKGBUILD` | `tuxthing-desktop` from the GitHub tag |
| `fedora/tuxthing.spec` | `tuxthing` RPM from the GitHub tag and the vendored crates tarball of the release |
| `fedora/tuxthing-desktop.spec` | `tuxthing-desktop` RPM from the GitHub tag; fetches npm packages and crates while it builds |

AUR account registration is closed for now, so `tuxthing` and `tuxthing-desktop` are not on the AUR yet. `aur/` and `aur-desktop/` are kept ready for when it opens again. Until then, on Arch, install the package from the release, or build it with `makepkg` from `arch/` (and `arch-desktop/` for the status window) as in [Build locally](#build-locally).

## What gets installed

- `/usr/bin/tuxthing`. The web UI for the Car Thing is compiled into the binary, and so are the loader page and the sleep daemon (`device/loader`, `device/sleepd`) that TuxThing installs on the Car Thing. There is no data directory.
- `/usr/lib/systemd/user/tuxthing.service`, a user unit. It runs with no flags: control of playback, volume, the mic and macros is on (owner decision, 2026-12-20), for the Car Thing and for any local program, and it touches only Car Things enrolled with `tuxthing setup`. To make it read-only, or to forward a Car Thing that is not enrolled, run `systemctl --user edit tuxthing` and add:

  ```ini
  [Service]
  ExecStart=
  ExecStart=/usr/bin/tuxthing --read-only
  ```

  (or `--device SERIAL`). Overrides that still pass `--allow-control` keep working; the flag is accepted and ignored.

- `/usr/lib/udev/rules.d/60-tuxthing.rules` for the Car Thing's normal boot (adb gadget, `18d1:4e40` and `1d6b:1014`): mode `0660`, owner root, plus `uaccess` so the user logged in at the seat gets an ACL. Other users cannot open the device.
- `/usr/share/tuxthing/udev/`, optional rules that are not active until copied to `/etc/udev/rules.d/`:
  - `60-tuxthing-burn.rules` grants the seat user the USB and burn modes (`1b8e:c003`, `1b8e:c004`) used for reflashing. Copy it in only while flashing.
  - `61-tuxthing-group.rules` gives a `tuxthing` group access without a login, for a lingering user service that must reach the Car Thing before anyone logs in. Create the group before copying it in; until then `udevadm verify` reports it as failed.

  Run `sudo udevadm control --reload` and replug after changing rules.

The Python package's `60-tuxthing.rules` had the same name and set `0666`; the new package replaces that file. A copy in `/etc/udev/rules.d` (from a source install) still overrides it, and `tuxthing doctor` warns about it.

## Upgrading from tuxthing-rs or Python

pacman and dnf replace the packages but cannot touch user units, so each user moves the service over once:

```sh
systemctl --user disable --now tuxthing-rs.service
systemctl --user daemon-reload
systemctl --user enable --now tuxthing.service
```

Run the first line before upgrading if you can. Afterwards the unit file is gone and `systemctl` may refuse; then remove `~/.config/systemd/user/default.target.wants/tuxthing-rs.service` instead. A `systemctl --user edit tuxthing-rs` override lives in `~/.config/systemd/user/tuxthing-rs.service.d/`: move it to `tuxthing.service.d/` and change `/usr/bin/tuxthing-rs` to `/usr/bin/tuxthing` in it. A `~/.config/systemd/user/tuxthing.service` from a Python source checkout overrides the packaged unit; remove it. `tuxthing doctor` reports all of these (`old_unit`, `service_installed`).

Settings, enrolled Car Things with their device keys, and the Discord login stay where they are: the service always used `tuxthing` for its config, state and runtime directories and the keyring entry. On Arch the install script prints these steps. On Windows the new installer upgrades the existing TuxThing install in place and removes the old `tuxthing-rs.exe`.

## Service hardening

The unit sets `UMask=0077`, so the config file, the admin socket and anything else the service creates is private to the user. It also sets `NoNewPrivileges`, `RestrictRealtime` and `RestrictSUIDSGID`. These apply to everything the service starts: `adb` and its server, `pactl`, `wpctl`, `secret-tool` and macros. Under `NoNewPrivileges`, a macro cannot gain privileges through `sudo`, `pkexec` or other setuid programs.

Macros run `sh -c` directly from the service, so every restriction on the unit also lands on the programs a macro starts. That rules out more for now:

- `MemoryDenyWriteExecute` crashes anything with a JIT: Node, Electron apps, Chrome, Spotify, Firefox.
- `RestrictNamespaces` blocks the Chromium and Electron sandbox.
- `SystemCallArchitectures=native` breaks 32-bit programs such as Steam, and `SystemCallFilter`, `LockPersonality` and `RestrictAddressFamilies` break whatever needs a call or socket family outside the list.

The service itself, `adb` (server start, device listing), the session bus, `pactl`/`wpctl` and the admin socket were checked under `LockPersonality`, `MemoryDenyWriteExecute`, `RestrictNamespaces`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`, `SystemCallArchitectures=native` and `SystemCallFilter=@system-service`. Add them once macros start their commands through the user manager (`systemd-run --user`) instead of as children. Stopping or restarting the service leaves the apps a macro opened running (`KillMode=process`); they stay in its control group until they exit.

Options that need a mount, UTS or user namespace (`ProtectSystem`, `ProtectHome`, `PrivateTmp`, `ProtectHostname` and similar) are left out. In a user unit they only work where unprivileged user namespaces are allowed, and where they are not, the service fails to start. `PrivateDevices` would hide `/dev/bus/usb` from `adb`.

The unit restarts the service on failure. That includes exit status 75, which the service uses when its installed executable is replaced by an upgrade, so a running service picks up a new package within about 10 seconds.

## Desktop app

The status window is a separate package, `tuxthing-desktop`, rather than a split package. Building it needs Node, npm and WebKitGTK 4.1. A split package would make every service build pay for that. The service package is complete without it. All three desktop recipes build the frontend with `npm ci` and `npm run build`, then `desktop/src-tauri` with `cargo` from `Cargo.lock` and the `tauri/custom-protocol` feature, which embeds the frontend in the binary. Tauri's bundler is not used.

It installs `/usr/bin/tuxthing-desktop`, the menu entry `app.hphan.tuxthing.desktop`, the icon and the user unit `/usr/lib/systemd/user/tuxthing-desktop.service`, which starts the app with the session, tray only. `aur-desktop/PKGBUILD` and the RPM install it at the same path when the source tree has `packaging/rust/tuxthing-desktop.service`, so they also build tags from before the unit; without it, Start at sign-in falls back to an autostart entry. The unit is not enabled by the package; each user turns it on with the tray menu's Start at sign-in or:

```sh
systemctl --user enable --now tuxthing-desktop.service
```

It is tied to `graphical-session.target`, which niri reaches only when started with `niri-session`. Started any other way, add `spawn-at-startup "tuxthing-desktop" "--hidden"` to the niri config instead. Run from a terminal, the app starts `tuxthing-desktop.service` when the unit is installed and the session runs under systemd, and otherwise moves itself to the background; either way it gives the prompt back, and `--foreground` keeps it attached. Its output goes to `journalctl --user -t tuxthing-desktop` (`-u tuxthing-desktop` under the unit). Details in Desktop in `docs/plans/rust-pilot.md`.

The RPM downloads npm packages and crates during the build, so it needs a build host with network access (for COPR, see [COPR](#copr)). The service RPM builds offline from the vendored crates tarball. Doing the same here would mean a second, larger vendor tarball with the crates of `desktop/src-tauri` plus an npm cache that has to carry the platform builds of Rollup and esbuild for every architecture, for a frontend that is a few hundred kB of built files. If COPR's network option ever has to go, that is the way: `scripts/release.sh` would build `tuxthing-desktop-<version>-vendor.tar.xz` and the spec would use `%cargo_prep -v` and `npm ci --offline`.

It depends on `gtk-layer-shell` (the RPM only recommends it, which dnf installs by default), which the app loads at run time to show its flyout as a layer surface on niri, sway, Hyprland and KDE. Without it the flyout is a normal undecorated window, which a tiling compositor would tile. The tray icon talks StatusNotifierItem over D-Bus itself, so `libappindicator` is not needed. `xdg-utils` opens the two web pages of the first setup. See Desktop in `docs/plans/rust-pilot.md` for the Linux tray, start at sign-in and why the app never starts the service.

## Windows

The Windows build is a per-user NSIS installer with the desktop app and the service beside it, installed into `%LOCALAPPDATA%\Programs\TuxThing`. GitLab CI builds and signs it on Linux for every release (`windows-build` and `windows-installer`, see `RELEASING.md`). To build it on Windows:

```powershell
cd desktop
npm ci
npm run package
```

The result is `desktop\src-tauri\target\release\bundle\nsis\TuxThing_<version>_x64-setup.exe`. Building needs the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), Node 24 and `signtool.exe` from the Windows SDK (part of the C++ build tools, or Visual Studio Installer, Individual components, Windows 11 SDK). `npm run package -- --no-sign` builds without signing, for local tests only.

`npm run package` (`desktop/scripts/package.mjs`) builds the service into `rust\target\package` and then runs `tauri build`, both with `--remap-path-prefix` for the home folder (`~`), `CARGO_HOME` (`/cargo`), `RUSTUP_HOME` (`/rustup`) and the repository (`/build`), as `scripts/release.sh` does for the Linux binary, so neither executable carries the build user's profile path. The flags go in `CARGO_ENCODED_RUSTFLAGS`, which keeps paths with spaces whole, after any `CARGO_ENCODED_RUSTFLAGS` or `RUSTFLAGS` already set; like any rustflags from the environment they replace `build.rustflags` from Cargo config files for this build. Debug builds (`npm run dev`, `cargo build` in `rust`) are not affected and keep their incremental caches.

Installing over a running copy and uninstalling it work without closing TuxThing first: the installer asks the tray app to quit, which ends its service, and terminates what is left of this install's own processes. The finish page starts the app again. Details in `docs/plans/rust-pilot.md`, Windows installer.

### Signing

Owner decision, 2026-12-20: releases are signed with a self-signed certificate, not a paid one.

`npm run package` signs through `bundle.windows.signCommand` in `desktop/src-tauri/tauri.package.conf.json`, which runs `desktop/scripts/sign-windows.ps1` on every binary the bundler packs: the `tuxthing` sidecar, `tuxthing-desktop.exe`, the NSIS plugin DLLs, the uninstaller and finally the installer. Signing the finished installer alone would leave the programs it installs unsigned. Each file gets a SHA-256 signature and an RFC 3161 timestamp from DigiCert, or Sectigo or GlobalSign if that fails. With no timestamp server reachable the build stops; `$env:TUXTHING_SIGN_NO_TIMESTAMP = "1"` signs without one, but such a signature stops verifying when the certificate expires, so don't publish that build.

What a self-signed signature does:

- Any change to a signed file breaks its signature.
- Every release is signed by the same key, so anyone can check that a new installer comes from whoever made the earlier ones, by comparing the signer's thumbprint with the one below or with the `.cer` from an earlier release.
- The timestamp keeps signatures valid after the certificate expires.

What it does not do:

- Windows does not trust it. SmartScreen still shows "Windows protected your PC" for a downloaded installer, and the publisher shows as unknown. Only a certificate from a trusted authority, plus download reputation built up over time, changes that.
- It does not prove who made it. Anyone can create a certificate with the same name, so check the thumbprint, never the name.
- It cannot be revoked. If the key leaks, all that can be done is to say so and switch keys.

To check an installer, in PowerShell:

```powershell
(Get-AuthenticodeSignature .\TuxThing_<version>_x64-setup.exe).SignerCertificate.Thumbprint
```

It must match the thumbprint below. `Status` says `UnknownError` (the root is not trusted), which is expected. Importing `TuxThing-code-signing.cer` into Trusted Root Certification Authorities and Trusted Publishers makes Windows show the publisher and treat the signature as valid on that PC. That is optional and we should not ask it of users: it tells Windows to trust anything that key signs, and SmartScreen may warn anyway.

Current certificate, created 2026-12-20, valid until 2041-12-20:

- Subject: `CN=TuxThing Release Signing`, RSA 3072
- Thumbprint (SHA-1): `6F3E3D817643A6E5ADDFEF8E908C79A59C7F9141`
- SHA-256 of `TuxThing-code-signing.cer`: `A99D61C18DC23CE28557C115E4E97A105CBD201472C5C62CB5563C61854F25D5`

Attach `TuxThing-code-signing.cer` to each GitHub release.

### The signing key

CI signs with a copy of the key in two protected GitLab variables that only the `windows-installer` job gets (owner decision, 2026-12-21; `RELEASING.md`, CI secrets). Project Maintainers can read or replace them.

The key was created once, on a Windows PC:

```powershell
powershell -ExecutionPolicy Bypass -File desktop\scripts\sign-windows.ps1 -Init
```

This makes an RSA 3072, SHA-256 code-signing certificate with the subject `CN=TuxThing Release Signing`, valid for 15 years, in `Cert:\CurrentUser\My`, and exports only the public part to `TuxThing-code-signing.cer` in the current directory (`-CerPath` to choose). Running it again re-exports the existing certificate. Signing never creates a key on its own, so a build on a PC without the key fails instead of switching to a new one.

The private key lives in that Windows user's profile (`%APPDATA%\Microsoft\Crypto\Keys`), protected by the Windows login. It is a CNG key (Microsoft Software Key Storage Provider), and Windows PowerShell 5.1's `Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert` does not list certificates with CNG keys. Look the certificate up by its thumbprint instead, as below; `sign-windows.ps1` checks the Code Signing EKU itself. Any program running as that user can sign with it. It is exportable so that it can be backed up. Never commit it, and upload it nowhere but to those variables; `.gitignore` excludes `*.pfx` and `*.p12`.

Back it up right after creating it, to offline storage (a USB stick or a password manager), with the password kept somewhere else, not in a synced folder:

```powershell
$cert = Get-Item Cert:\CurrentUser\My\6F3E3D817643A6E5ADDFEF8E908C79A59C7F9141
Export-PfxCertificate -Cert $cert -FilePath E:\TuxThing-code-signing.pfx -Password (Read-Host -AsSecureString 'Password') -CryptoAlgorithmOption AES256_SHA256
```

Restore it on a new PC with `Import-PfxCertificate -FilePath E:\TuxThing-code-signing.pfx -CertStoreLocation Cert:\CurrentUser\My -Exportable -Password (Read-Host -AsSecureString 'Password')`.

To rotate it (before it expires, or at once if the key may have leaked or is lost):

1. If it leaked, say so in the repository and the next release notes. Otherwise, keep the backup of the old key.
2. Remove it: `Remove-Item Cert:\CurrentUser\My\<old thumbprint> -DeleteKey`.
3. Run `sign-windows.ps1 -Init` and back up the new key. Under "Current certificate" above, update the dates, the thumbprint and the SHA-256, and update the thumbprint in the backup command. `(Get-FileHash .\TuxThing-code-signing.cer).Hash` prints the SHA-256. Replace the two GitLab variables too. Keep that line's form, because the `windows-installer` job and `scripts/release.sh` read it from the release commit and refuse another certificate. So commit this before you run the release.
4. Publish the new `.cer` and its thumbprint with the next release, saying that the key changed. For a planned rotation, also add the old key's signature to that release's installer, so users who know the old thumbprint can follow the change: restore the old key, then `signtool sign /as /fd sha256 /sha1 <old thumbprint> /tr http://timestamp.digicert.com /td sha256 <installer>`.

## Build locally

`scripts/release.sh --artefacts` builds `tuxthing-<version>.tar.gz` from HEAD, the vendored crates tarball and a binary tarball, scans them against `.release-denylist` and runs `smoke.sh` on the binary. Then:

```sh
mkdir build && cd build
cp ../packaging/rust/arch/{PKGBUILD,tuxthing.install} .
cp <dist dir>/tuxthing-<version>.tar.gz .
makepkg -si
```

Build as a normal user, also in a container: `makepkg` refuses to run as root, and the Rust test `admin::tests::refuses_directories_it_does_not_own` fails as root, because it uses `/` as the directory owned by someone else (`check()` and `%check` run it).

The PKGBUILDs set `!debug`: the release profiles build without debug info and strip the symbols, so makepkg's debug package would be empty. The RPM build uses its own `rpm` profile, which keeps both for Fedora's debuginfo packages.

The same tarball works for `arch-desktop/PKGBUILD`. For the RPM, the spec expects the GitHub layout, so repack the source with the prefix `TuxThing-<version>/`, put it and the vendor tarball in `~/rpmbuild/SOURCES`, then run `rpmbuild -ba packaging/rust/fedora/tuxthing.spec`. The same repacked source tarball is all `fedora/tuxthing-desktop.spec` needs; it downloads the rest.

`smoke.sh [binary] [version]` checks `--version`, starts the demo with a temporary home and runtime directory, and checks `/health`, `/status`, the embedded web assets, that the admin socket and config file are `0600`, and a clean exit on SIGTERM.

`stop-smoke.sh [binary] [unit]` checks an idle stop, a program a macro opened, an open keyring prompt and the rollback of an install. It needs a systemd user session and `python3`. Stopping the service during an install can take up to 75 s while it rolls back.

## Release

Releases are published by GitLab CI from a tag (`RELEASING.md`). This section describes `scripts/release.sh`, which the CI job runs and which can do the same from a PC.

`scripts/release.sh X.Y.Z[-pre]` runs the checks and tests, bumps the version in `rust/Cargo.toml`, `desktop/` and these package files, commits and tags `vX.Y.Z` locally, builds the artefacts from the tag and scans them. Without `--publish` it pushes nothing. It does not build the Windows installer; it prints the steps for that. Pacman versions drop the dash (`1.0.0alpha.1`), RPM versions use a tilde (`1.0.0~alpha.1`), so pre-releases sort before the final release.

`scripts/release.sh --publish`, run from the tagged release commit on `main`, publishes it to GitHub's `main` (owner decision, 2026-12-20). GitHub's `main` keeps its history: the release lands on it as one new commit on top.

1. Checks: clean tree, on `main`, `origin/main` contained in HEAD, HEAD is `vX.Y.Z`, there is no GitHub release for the tag, a tag already on GitHub is the one this clone pushed, `gh` is logged in, and GitHub's `main` is exactly where the local `public` branch says it is. If someone pushed to GitHub's `main` since, it stops; it never force-pushes. The release notes (generated, or `--notes FILE`) are scanned against `.release-denylist` here, before anything is built or pushed.
2. Pushes `main` and `vX.Y.Z` to `origin` if they are not there, then stops unless the newest GitLab pipeline for the tag has passed (needs `GITLAB_TOKEN`).
3. Rebuilds and scans the artefacts from the tag. A `TuxThing_<version>_x64-setup.exe` and `TuxThing-code-signing.cer` copied into the output directory go into `SHA256SUMS`, and the certificate must have the SHA-256 documented here and must have signed the installer; `osslsigncode` and `openssl` are required for that.
4. Commits the tag's tree onto the local branch `public` as one child commit by the public identity (`git config tuxthing.publicName` / `publicEmail`), tags it `public/vX.Y.Z` and scans it. The whole tree goes public; what must stay out of it is kept out by `.release-denylist`, which is untracked.
5. Shows a summary (public commit, files, notes) and asks `[y/N]`; `--yes` skips the question. Answering no leaves `public` and `public/vX.Y.Z` in place locally, and running `--publish` again reuses them.
6. Pushes `public` to GitHub's `main` (a plain push, so fast-forward only) and `public/vX.Y.Z` as `vX.Y.Z`, then runs `gh release create vX.Y.Z --verify-tag` with the source, vendor and Linux binary tarballs, `SHA256SUMS`, and the Windows installer and `.cer` when present. A version with a suffix (`1.0.0-alpha.2`) is marked `--prerelease --latest=false`; a plain `X.Y.Z` becomes a normal, latest release.

The GitHub branch is the variable `GITHUB_BRANCH` at the top of the script; changing that one word publishes to another branch.

`--dry-run` prints every push and `gh` command without running them, creating refs or calling `gh`. `X.Y.Z --publish` releases, pushes to `origin` and stops until the tag pipeline has passed; when the Windows installer should be on the release, release first, build it from the tag, then `--publish`. Step by step in `RELEASING.md`.

`--artefacts` builds and scans the artefacts for the version in `rust/Cargo.toml` from HEAD, with no tests, bump, tag or push. `--publish --from-ci` takes the artefacts from the tag pipeline instead of rebuilding them. The tag pipeline also builds the Arch packages and installs them in a clean container; a release test does the same with the RPMs. Both are described in `RELEASING.md`, CI.

The Fedora service build is offline: it needs the vendored crates tarball attached to the GitHub release. The desktop RPM and the AUR builds fetch crates (and the desktop ones npm packages) in `%prep` and `prepare()`.

## COPR

The packages go into the COPR project the Python package was built in (`henryvx/TuxThing`, the one the top-level README tells users to enable), wired the same way: an SCM package that clones the GitHub repository and builds the SRPM with rpkg from a spec path. No `.copr/Makefile` is needed. COPR sets `%_disable_source_fetch 0` for SRPM builds, so rpkg downloads `Source0` (the tag tarball) and, for the service, `Source1` (the vendor tarball from the GitHub release).

Before the first build, `scripts/release.sh --publish` must have put the tree and its tag `vX.Y.Z` on GitHub's `main` and attached `tuxthing-X.Y.Z-vendor.tar.xz` to the GitHub release (see [Release](#release)). Committish is always the release tag, so a build matches a published release and its vendor tarball.

The project already has a `tuxthing` package, built from the removed Python spec `packaging/fedora/tuxthing.spec` with an empty Committish. Its *Auto-rebuild* is off now. Repoint that package rather than adding a new one with the same name: spec `packaging/rust/fedora/tuxthing.spec`, Committish the release tag, *Auto-rebuild* left off. Keeping the package keeps its users on the upgrade path from 0.3.x.

In the COPR web UI, once:

1. Project, *Settings*, *Project details*:
   - Chroots: keep the Fedora ones the Python package used. These packages are not noarch, so they build for each architecture ticked: `x86_64` is needed, `aarch64` is optional and slow.
   - Tick *Enable internet access during builds* and save. `tuxthing-desktop` runs `npm ci` and `cargo fetch` in `%prep`. The setting applies to the whole project; the other two packages build the same with or without it.
2. *Packages*, `tuxthing`, *Edit* for the service (the package already exists from the Python spec; keep its name so users upgrade):
   - Package name: `tuxthing`
   - Clone URL: `https://github.com/HenryVX7/TuxThing.git`
   - Committish: the tag, e.g. `v1.0.0-alpha.2`
   - Subdirectory: empty
   - Spec File: `packaging/rust/fedora/tuxthing.spec`
   - Type `git`, SRPM build method `rpkg`
   - Leave *Auto-rebuild* unticked: if the project has a GitHub webhook, it fires on every push, and with a pinned tag that only rebuilds the same version.
3. *New package*, *SCM*, for the desktop app: Package name `tuxthing-desktop`, Spec File `packaging/rust/fedora/tuxthing-desktop.spec`, everything else as in step 2.
4. Build `tuxthing`, then `tuxthing-desktop` (*Rebuild* on each package). The desktop package requires the service only at install time, so the order matters for users, not for the build.

For each release, change *Committish* on both packages to the new tag, then rebuild them. Users then install with `sudo dnf copr enable henryvx/TuxThing` and `sudo dnf install tuxthing tuxthing-desktop`.

With `copr-cli` instead of the web UI:

```sh
copr-cli edit-project henryvx/TuxThing --enable-net on
for pkg in tuxthing tuxthing-desktop; do
  [ "$pkg" = tuxthing ] && verb=edit-package-scm || verb=add-package-scm
  copr-cli "$verb" henryvx/TuxThing --name "$pkg" \
    --clone-url https://github.com/HenryVX7/TuxThing.git --commit v1.0.0-alpha.2 \
    --spec "packaging/rust/fedora/$pkg.spec" --type git --method rpkg
done
copr-cli build-package henryvx/TuxThing --name tuxthing
copr-cli build-package henryvx/TuxThing --name tuxthing-desktop
```

For a new release, point both packages at the new tag and build them, the service first (`--publish` prints these commands):

```sh
for pkg in tuxthing tuxthing-desktop; do
  copr-cli edit-package-scm henryvx/TuxThing --name "$pkg" \
    --clone-url https://github.com/HenryVX7/TuxThing.git --commit vX.Y.Z \
    --spec "packaging/rust/fedora/$pkg.spec" --type git --method rpkg
  copr-cli build-package henryvx/TuxThing --name "$pkg"
done
```

## Known lint warnings

- namcap: `Dependency included, but may not be needed` for `android-tools`, `pipewire-pulse` and `wireplumber`. The service runs `adb`, `pactl` and `wpctl`, so they are needed. For the desktop package the same note about `tuxthing` and `gtk-layer-shell` is expected: the app talks to the service over its socket and loads `libgtk-layer-shell.so.0` at run time.
- rpmlint: `spelling-error` for `adb` and `systemd` (for the desktop package `niri`, `flyout` and `gtk`), `no-manual-page-for-binary`, `no-documentation` for the desktop package, and `setlocale` warnings in minimal containers.
- rpmlint in CI also reports `use-of-home-in-%post` for `tuxthing`, because the `%post` message tells users which files under `~/.config` to move; `%post` itself never reads `$HOME`. It reports `strange-permission` for the specs, because the runner checks files out with mode `0666`.
- namcap in CI also reports `Unused shared library '/usr/lib64/ld-linux-x86-64.so.2'` for both binaries. That is the dynamic loader, which every binary needs.
