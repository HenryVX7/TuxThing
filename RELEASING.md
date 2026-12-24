# Releasing TuxThing

A release is a version tag on `main`. GitLab CI tests and builds everything from it, and publishes it to GitHub and COPR when you start the `github-release` job. `origin` is the private GitLab repository with the full history. `github` is the public repository, `HenryVX7/TuxThing`. Each release reaches GitHub's `main` as one new commit by the public identity, built from the release commit's tree, so the private history and author names stay private. The tree, the artefacts, the public commit and tag, and the release notes are scanned against `.release-denylist` before anything reaches GitHub. Nothing reaches GitHub either until every other job of the tag's pipeline has passed.

A version with a suffix (`1.0.0-alpha.2`) becomes a GitHub pre-release; a plain `X.Y.Z` becomes the latest release.

## Release

1. On `main`, with the changes merged:

   ```sh
   git switch main && git pull
   scripts/release.sh X.Y.Z-alpha.N --tag
   git push --atomic origin main vX.Y.Z-alpha.N
   ```

   `--tag` scans the tree, checks the dependencies for advisories and licences, bumps the version, commits and tags. When the check finds something it stops before the tag, so the version stays free. It needs the public identity and `.release-denylist` from [One-time setup](#one-time-setup), steps 3 and 4, and `cargo` and `npm`. `cargo-deny` is downloaded to `~/.cache/tuxthing` the first time, unless the version in `ci/cargo-deny.sh` is installed.

2. Wait for the tag's pipeline. It runs every check and builds the Linux files, the Arch packages and the signed Windows installer. `gitlab-release` puts them on the GitLab release, so you can install them before anyone else does.

3. Start `github-release` in that pipeline. It checks and scans the files, commits the tag's tree onto GitHub's `main` and creates the GitHub release. `copr` follows by itself and builds both Fedora packages.

If `github-release` or `copr` fails, fix the cause and retry the job. It continues where it stopped. When the cause is in the repository, retrying does not help, because the tag keeps its commit: fix it on `main` and release the next version.

`github-release` stops when someone edited GitHub's `main` directly and `main` here never had that edit, because publishing would undo it. It prints the edit. Commit it to `main` as it is, and release again. You can reword it in a later commit.

The AUR is still by hand, once its registration reopens (`packaging/rust/README.md`).

## CI secrets

Set these once under *Settings › CI/CD › Variables*. For each one tick **Protected**, clear **Expand variable reference** and set the environment named here. The environment keeps a secret out of every other job: the build jobs run code from npm and crates.io.

| Key | Type | Environment | Value |
|---|---|---|---|
| `WINDOWS_SIGNING_PFX` | Variable, masked and hidden | `windows-signing` | The signing key and certificate as a PFX file, in base64 on one line |
| `WINDOWS_SIGNING_PASSWORD` | Variable, masked and hidden | `windows-signing` | The password of that PFX file |
| `GITHUB_RELEASE_TOKEN` | Variable, masked and hidden | `github` | A fine-grained GitHub token for `HenryVX7/TuxThing` only, with *Contents: Read and write* |
| `COPR_CONFIG` | File | `copr` | The whole text from https://copr.fedorainfracloud.org/api/ |
| `RELEASE_DENYLIST` | File | All | See [RELEASE_DENYLIST](#release_denylist) |

The GitHub and COPR tokens expire. When `github-release` or `copr` reports an authentication error, make a new one, replace the variable and retry the job.

To get the PFX as base64 on the Windows PC that has the key, choose a password and run this in PowerShell. It leaves the text on the clipboard and deletes the file:

```powershell
$cert = Get-Item Cert:\CurrentUser\My\6F3E3D817643A6E5ADDFEF8E908C79A59C7F9141
$pfx = "$env:TEMP\tuxthing-ci.pfx"
Export-PfxCertificate -Cert $cert -FilePath $pfx -Password (Read-Host -AsSecureString 'Password') -CryptoAlgorithmOption AES256_SHA256
[Convert]::ToBase64String([IO.File]::ReadAllBytes($pfx)) | Set-Clipboard
Remove-Item $pfx
```

Clear the clipboard afterwards, and its history (Win+V) if that is on.

## CI

`.gitlab-ci.yml` runs on the GitLab Kubernetes runner. Each job's work is a script in `ci/`. Run as root in the job's image, a script installs what it needs and then runs the checks as an unprivileged `builder` user. Run as a normal user, it only runs the checks. Root is avoided because `admin::tests::refuses_directories_it_does_not_own` fails as root, and `makepkg` refuses to run as root. To run a script in a container, give it a copy of the tree, because it chowns the tree to `builder`.

What runs when:

| Pipeline | Jobs |
|---|---|
| Merge request | The checks below. Each one is skipped only when nothing it builds from has changed. |
| Push to `main` that changes more than docs | Every check |
| Push to `main` that only changes docs: `docs/`, or a file at the top such as `README.md` | Nothing |
| Started from the web UI or the API | Every check |
| Tag `vX.Y.Z` or `vX.Y.Z-pre` | Every check, then the release jobs |
| Branch push without a merge request, or any other tag | Nothing |

Checks:

- `web`: `npm ci --prefix scripts`, the `web/` Node tests and `scripts/check-es2018.js`.
- `rust`: `cargo fmt --check`, `clippy -D warnings`, `cargo test` and `cargo build` in `rust/`.
- `rust-e2e`: `rust/tests/pilot.mjs` and `mpris.mjs` against the binary from `rust`, with `dbus-daemon`. It fails if a real `adb` is on `PATH`.
- `desktop-web`: `npm ci`, `npm run check` and `npm run build` in `desktop/`.
- `desktop-ui`: `npm test` in `desktop/`, the window tests, against the build from `desktop-web` in Chromium.
- `release-script`: `ci/release.test.mjs` runs `scripts/release.sh` against local repositories with fake `gh`, `curl`, build and signing tools. It covers a publish, each refusal and each partial failure, and contacts no real remote.
- `desktop-tauri`: fmt, clippy and `cargo test` in `desktop/src-tauri`, with the WebKitGTK 4.1 and gtk-layer-shell dev packages. It uses `desktop/dist` from `desktop-web`.
- `windows-cross`: `clippy -D warnings` for `x86_64-pc-windows-gnu` on both crates, with mingw-w64.
- `cargo-deny`: `cargo deny check advisories licenses` for both `Cargo.lock` files, with the licences `deny.toml` allows.
- `npm-audit`: `npm audit --omit=dev` in `desktop/`.

`cargo-deny` and `npm-audit` only warn on merge requests and `main`. On a tag they must pass, so `scripts/release.sh` runs both before it tags. When one reports something, update the package. If there is no fixed version and the problem does not reach TuxThing, add the advisory's ID with a reason to `ignore` under `[advisories]` in `deny.toml`. Allow a new licence there only after reading what it asks of a shipped binary.

The desktop jobs also run when `rust/` changes, because the desktop crate compiles `rust/src/admin.rs`. The Rust jobs also run when `web/` or `device/` changes, because the binary embeds those files. `desktop-ui` runs only for `desktop/` and `.gitlab-ci.yml`. A merge request that changes `scripts/release.sh`, `packaging/` or `ci/` also runs `release-script`; `release-artefacts` runs for `scripts/release.sh`, `packaging/` and the scripts in `ci/` that it or the package jobs call. When it changes `packaging/`, it gets the Arch and Fedora package jobs as manual jobs.

Release jobs, on a tag:

- `release-artefacts`: `scripts/release.sh --artefacts` builds the source tarball, the vendored crates, the Linux binary tarball and `SHA256SUMS`, and runs `smoke.sh`. First, `ci/release-version.sh` checks that the tag matches the version in `rust/Cargo.toml`, `desktop/` and the package files.
- `rust-e2e-release`: the `rust-e2e` tests again, against the binary in that Linux tarball.
- `arch-service` and `arch-desktop`: build `tuxthing` and `tuxthing-desktop` with `makepkg` on Arch Linux, side by side and without `check()`, because `rust` has run the same tests. `arch-packages` then installs both on a clean Arch image and runs namcap, which only reports.
- `fedora-service`, `fedora-desktop` and `fedora-packages`: the same with `rpmbuild` on Fedora, without tests and debug packages. They don't run on a tag, because COPR builds the RPMs that users install. They run in a `RELEASE_TEST` pipeline, and by hand on a merge request that changes `packaging/`. Start them there when you change a spec: otherwise a mistake shows only in `copr`, after GitHub has the release.
- Both package jobs run `systemd-analyze --user verify` on the installed units.
- `windows-build`: compiles the service and the desktop app for Windows on Linux, with `cargo-xwin` (Microsoft's SDK libraries and LLVM's linker).
- `windows-installer`: bundles those two programs with NSIS. On a tag it signs every program, plugin and the installer with `osslsigncode`, and fails without the key or with a key other than the documented one. Anywhere else the result is unsigned, named `-unsigned.exe`, for testing.
- `gitlab-release`: runs after every other job has passed. It uploads the artefacts, the packages, the installer and `PACKAGES.SHA256SUMS` to the generic package `tuxthing/X.Y.Z` in the GitLab package registry, then creates the GitLab release for the tag with links to those files. GitLab has no pre-release flag, so a suffixed version is named "TuxThing vX.Y.Z-pre (pre-release)". If the job is run again after the release exists, it fails. Delete the release first.
- `github-release`: started by hand. `ci/github-release.sh` prepares the clone and runs `scripts/release.sh --publish --in-ci`.
- `copr`: runs after `github-release`. `ci/copr.sh` points both COPR packages at the tag and builds them.

A merge request that changes the installer scripts or settings also runs the two Windows jobs. On any other merge request that touches the apps, start `windows-build` by hand to get an unsigned installer to test.

To try the release jobs without a tag, start a pipeline on a branch with the variable `RELEASE_TEST=true`, from *Build › Pipelines › New pipeline* or the API. The installer is unsigned, and `gitlab-release` only prints what it would upload and release.

### Images and tools

`.gitlab-ci.yml` names every image with its version, most of them under `variables`. Nothing updates them by itself: change the version in a merge request, and for `ARCH_IMAGE` or `FEDORA_IMAGE` start the manual package jobs in it or a `RELEASE_TEST` pipeline before the next tag.

- `FEDORA_IMAGE` is the Fedora the RPM specs are tried on. Move it when a new Fedora is out. `dnf` still installs that Fedora's current updates.
- `ARCH_IMAGE` is only the starting point: `pacman -Syu` brings it up to date in the job, because packages for Arch must be built against its current libraries. So the compiler there can still change between two releases. Move the image when `pacman` no longer trusts new signatures, or every few months.
- `ci/cargo-deny.sh` and `ci/windows-build.sh` name the versions of `cargo-deny` and `cargo-xwin`. The first also has the download's SHA-256.

### Caches

Merge requests only read the job caches (`CACHE_POLICY: pull`); pipelines for `main` and tags write them. A merge request that changes a lock file therefore compiles from nothing until it is merged. `windows-build` reads no cache on a tag, because its result gets signed, nor in a `RELEASE_TEST` pipeline on `main`, which tries the same build. It writes a new one for merge requests. The release files and the Linux packages use no cache at all.

### RELEASE_DENYLIST

CI has no `.release-denylist`. Add it once as a project variable under *Settings › CI/CD › Variables*:

- Key `RELEASE_DENYLIST`, type **File**, and the contents of your `.release-denylist` as the value.
- **Protected**, so that only protected refs get it. Then protect the release tags under *Settings › Repository › Protected tags* (`v*`, allowed to create: Maintainers). Otherwise tag pipelines do not get the variable.
- Clear **Expand variable reference**, because the patterns contain `$`.
- It cannot be masked, because GitLab masks only single-line values without spaces. The job never prints it. A hit prints the matching line of the tree, as it does locally.

When it is set, `release-artefacts` scans as `scripts/release.sh` does locally, and an empty or invalid list fails the job. When it is not set, the job prints `NOT SCANNED` for each scan it skips, and the release text says so. Either way, `--from-ci` scans again with your local `.release-denylist` before anything goes public.

## Releasing without the publish jobs

The same release from a PC, for when the publish jobs cannot be used. It needs its own setup.

### One-time setup

1. Remotes. `git remote -v` must show `origin` (GitLab) and `github`:

   ```sh
   git remote add github git@github.com:HenryVX7/TuxThing.git
   ```

2. The local branch `public` must match GitHub's `main`; the script adds each release on top of it and refuses to publish when GitHub's `main` has moved. If it is missing:

   ```sh
   git fetch github
   git branch public github/main
   ```

3. Public identity, local to this clone. It is the author of every public commit and of the RPM changelog entries:

   ```sh
   git config tuxthing.publicName  "Public Name"
   git config tuxthing.publicEmail "id+user@users.noreply.github.com"
   ```

4. `.release-denylist` at the repository root: one extended regular expression per line, matched case-insensitively, `#` for comments. List what must never be public: personal names, private email addresses, host and machine names, internal domains and paths. It is in `.gitignore`; never commit it.

   The script checks the whole list before it scans anything, and stops on a line `grep -E` cannot use. It gives the line's number, never its text. Write `[0-9]`, not `\d`; a line may not start or end with a space, and the file must be UTF-8. `scripts/release.sh X.Y.Z --dry-run` checks the list and scans the current tree. Don't use `git grep` for that: it reads some patterns differently and skips binary files.

5. Tools: the Rust toolchain, Node 24 (pass another one as `NODE=/path/to/node`), `xz`, `strings` (binutils), and `dbus-daemon` for the MPRIS test. A release with a Windows installer also needs `osslsigncode` and `openssl`.

6. GitHub CLI: install `gh`, run `gh auth login`, and check with `gh auth status`.

7. A GitLab token with `read_api` for `origin`'s project, for every `--publish`. Export it without typing it into a command:

   ```sh
   read -rs GITLAB_TOKEN && export GITLAB_TOKEN
   ```

   When GitLab's web host is not the SSH host in `origin`'s URL, also set `GITLAB_API=https://<web host>/api/v4`.

8. COPR CLI: `pip install copr-cli`, and put the API token from https://copr.fedorainfracloud.org/api/ in `~/.config/copr`. The project is [henryvx/TuxThing](https://copr.fedorainfracloud.org/coprs/henryvx/TuxThing/).

### Steps

1. Release locally:

   ```sh
   git switch main && git pull
   scripts/release.sh X.Y.Z-alpha.N --dry-run
   scripts/release.sh X.Y.Z-alpha.N --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   This runs the tests, among them the web tests and the Chrome 69 check, bumps the version, commits and tags `vX.Y.Z-alpha.N` locally, and builds and scans the Linux artefacts into the output directory: the source tarball, the vendored crates, the binary tarball and `SHA256SUMS`. Nothing is pushed yet.

2. Push the release. The tag pipeline must pass before step 4:

   ```sh
   git push --atomic origin main vX.Y.Z-alpha.N
   ```

3. Windows installer, optional. On the Windows PC with the signing key, from a clean checkout of the tag:

   ```powershell
   git fetch origin --tags
   git checkout vX.Y.Z-alpha.N
   cd desktop
   npm ci
   npm run package
   ```

   Copy `desktop\src-tauri\target\release\bundle\nsis\TuxThing_X.Y.Z-alpha.N_x64-setup.exe` and `TuxThing-code-signing.cer` into the output directory from step 1. Signing and the key are described in `packaging/rust/README.md`, Windows.

4. Publish, from the release commit, once the tag pipeline has passed:

   ```sh
   scripts/release.sh --publish --out ~/tuxthing-dist/X.Y.Z-alpha.N --dry-run
   scripts/release.sh --publish --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   It pushes `main` and the tag to `origin` if they are not there yet, and stops unless the newest pipeline for the tag and its commit has passed. It rebuilds and scans the artefacts from the tag. A Windows installer must be signed by the certificate whose SHA-256 is in `packaging/rust/README.md`; it and the `.cer` go into `SHA256SUMS`. The script then commits the tree onto `public` as one commit by the public identity, and scans the commit, the tag and their metadata. It then shows a summary and asks `[y/N]`. On yes it pushes `public` to GitHub's `main` and the tag, and creates the GitHub release with every file. `--notes FILE` replaces the generated release notes. `scripts/release.sh X.Y.Z-alpha.N --publish` does steps 1 and 2 in one run and then stops for the pipeline.

   The output says what the scan did not read: the vendored crates, which are third-party and full of other people's names, and the files packed inside the Windows installer.

   The GitHub branch is `GITHUB_BRANCH` at the top of the script.

5. Check on GitHub that `main` has the new commit, and that the release has the files and, for a suffixed version, says Pre-release.

6. COPR. Point both packages' Committish at the new tag and build them, the service first; the script prints these commands with the current package names:

   ```sh
   copr-cli edit-package-scm henryvx/TuxThing --name <package> \
     --clone-url https://github.com/HenryVX7/TuxThing.git --commit vX.Y.Z-alpha.N \
     --spec <spec path> --method rpkg
   copr-cli build-package henryvx/TuxThing --name <package>
   ```

   The builds fetch the tag's source archive and the vendor tarball from the release, so they must come after step 4. The first time, set up the project as in `packaging/rust/README.md`, COPR, and before the first publish:

   - Turn on *Enable internet access during builds* in the project settings (`copr-cli edit-project henryvx/TuxThing --enable-net on`). The desktop spec runs `npm ci` and `cargo fetch` while it builds.
   - Repoint the old `tuxthing` package instead of adding a new one with the same name. It was built from the removed Python spec `packaging/fedora/tuxthing.spec` with an empty Committish; its *Auto-rebuild* is off now and stays off. Keeping the package keeps 0.3.x users on the upgrade path:

     ```sh
     copr-cli edit-package-scm henryvx/TuxThing --name tuxthing \
       --clone-url https://github.com/HenryVX7/TuxThing.git --commit vX.Y.Z-alpha.N \
       --spec packaging/rust/fedora/tuxthing.spec --type git --method rpkg
     ```

   - Add `tuxthing-desktop` with `add-package-scm` and the same options, spec `packaging/rust/fedora/tuxthing-desktop.spec`.

7. AUR, once the AUR package exists: the script prints the steps.

### Publishing a CI build

Instead of rebuilding in step 4 of [Steps](#steps):

1. Run steps 1 and 2 as usual. The tag pipeline builds and checks everything and creates the GitLab release.
2. Optional: copy the Windows installer and `.cer` into the output directory, as in step 3.
3. Once the pipeline has passed, run from the release commit:

   ```sh
   scripts/release.sh --publish --from-ci --out ~/tuxthing-dist/X.Y.Z-alpha.N --dry-run
   scripts/release.sh --publish --from-ci --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   `--from-ci` downloads the source, vendor and binary tarballs and `SHA256SUMS` from the package registry of `origin`'s project. It then checks:

   - the files against `SHA256SUMS`;
   - that the source tarball is exactly `git archive` of the tag;
   - the source and binary tarballs against `.release-denylist`;
   - the binary, with `smoke.sh`.

   It replaces the locally built artefacts in the output directory. Everything after that is the same as a normal `--publish`: the Windows installer, `SHA256SUMS`, the y/N prompt, the push and the GitHub release. The binary on GitHub is then the one CI built in Debian trixie (glibc 2.41).

This way does not upload the Arch packages to GitHub. COPR and the AUR still build from the GitHub tag.

## When something stops halfway

In the pipeline, fix the cause and retry the job. These notes are for `scripts/release.sh --publish` on a PC:

- A denylist hit stops the script before anything reaches GitHub. Fix the tree on `main` and release again, or fix the notes file.
- "github main is at …, local public expects …": GitHub's `main` changed outside this script. Fetch `github`, look at what changed, and bring `public` up to date by hand. Never force-push.
- Answering no at the prompt leaves `public` and `public/vX.Y.Z` in place locally. Run the printed command to continue; it reuses them.
- The pipeline failed, is still running, or GitLab cannot be reached: nothing is on GitHub. Run the printed command once it has passed. It repeats your `--from-ci`, `--notes` and `--out`; without `--out` the Windows installer would be left out.
- GitHub's `main` and the tag are pushed together or not at all. If that push fails, run the printed command again.
- If `gh release create` fails after the push, run the printed command once the cause is fixed; its notes are in `release-notes.md` in the output directory. Or run the printed `--publish` command: it sees that the push is done and only creates the release.
- "GitHub has an unfinished draft release": an upload was interrupted. Delete the draft with the printed command, which keeps the tag, and run the printed `--publish` command.
