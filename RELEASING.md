# Releasing TuxThing

`scripts/release.sh` releases TuxThing from `main`. `origin` is the private GitLab repository with the full history. `github` is the public repository, `HenryVX7/TuxThing`. Each release reaches GitHub's `main` as one new commit by the public identity, built from the release commit's tree, so the private history and author names stay private. The tree, the artefacts and the release notes are scanned against `.release-denylist` before anything is pushed.

A version with a suffix (`1.0.0-alpha.2`) becomes a GitHub pre-release; a plain `X.Y.Z` becomes the latest release.

## One-time setup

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

4. `.release-denylist` at the repository root: one extended regular expression per line, matched case-insensitively, `#` for comments. List what must never be public: personal names, private email addresses, host and machine names, internal domains and paths. It is in `.gitignore`; never commit it. Check the current tree against it:

   ```sh
   git grep -nIiE -f <(grep -vE '^\s*(#|$)' .release-denylist) HEAD
   ```

   No output means no hits.

5. Tools: the Rust toolchain, Node 24 (pass another one as `NODE=/path/to/node`), `xz`, and `dbus-daemon` for the MPRIS test. `osslsigncode` and `openssl` are optional; with them the script checks the Windows installer's signature.

6. GitHub CLI: install `gh`, run `gh auth login`, and check with `gh auth status`.

7. COPR CLI: `pip install copr-cli`, and put the API token from https://copr.fedorainfracloud.org/api/ in `~/.config/copr`. The project is [henryvx/TuxThing](https://copr.fedorainfracloud.org/coprs/henryvx/TuxThing/).

## Release

1. Release locally:

   ```sh
   git switch main && git pull
   scripts/release.sh X.Y.Z-alpha.N --dry-run
   scripts/release.sh X.Y.Z-alpha.N --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   This runs the tests, bumps the version, commits and tags `vX.Y.Z-alpha.N` locally, and builds and scans the Linux artefacts into the output directory: the source tarball, the vendored crates, the binary tarball and `SHA256SUMS`. Nothing is pushed yet.

2. Windows installer, optional. Push the release so the Windows PC can fetch it:

   ```sh
   git push origin main vX.Y.Z-alpha.N
   ```

   On the Windows PC with the signing key, from a clean checkout of the tag:

   ```powershell
   git fetch origin --tags
   git checkout vX.Y.Z-alpha.N
   cd desktop
   npm ci
   npm run package
   ```

   Copy `desktop\src-tauri\target\release\bundle\nsis\TuxThing_X.Y.Z-alpha.N_x64-setup.exe` and `TuxThing-code-signing.cer` into the output directory from step 1. Signing and the key are described in `packaging/rust/README.md`, Windows.

3. Publish, from the release commit:

   ```sh
   scripts/release.sh --publish --out ~/tuxthing-dist/X.Y.Z-alpha.N --dry-run
   scripts/release.sh --publish --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   It rebuilds and scans the artefacts from the tag, adds the Windows installer and `.cer` to `SHA256SUMS` and checks the signature, pushes `main` and the tag to `origin`, commits the tree onto `public` as one commit by the public identity, and scans it and the release notes. It then shows a summary and asks `[y/N]`. On yes it pushes `public` to GitHub's `main` and the tag, and creates the GitHub release with every file. `--notes FILE` replaces the generated release notes. For a Linux-only release, steps 1 and 3 can be one run: `scripts/release.sh X.Y.Z-alpha.N --publish`.

   The GitHub branch is `GITHUB_BRANCH` at the top of the script.

4. Check on GitHub that `main` has the new commit, and that the release has the files and, for a suffixed version, says Pre-release.

5. COPR. Point both packages' Committish at the new tag and build them, the service first; the script prints these commands with the current package names:

   ```sh
   copr-cli edit-package-scm henryvx/TuxThing --name <package> \
     --clone-url https://github.com/HenryVX7/TuxThing.git --commit vX.Y.Z-alpha.N \
     --spec <spec path> --method rpkg
   copr-cli build-package henryvx/TuxThing --name <package>
   ```

   The builds fetch the tag's source archive and the vendor tarball from the release, so they must come after step 3. The first time, set up the project as in `packaging/rust/README.md`, COPR, and before the first publish:

   - Turn on *Enable internet access during builds* in the project settings (`copr-cli edit-project henryvx/TuxThing --enable-net on`). It is off today, and the desktop spec runs `npm ci` and `cargo fetch` while it builds.
   - Repoint the old `tuxthing` package instead of adding a new one with the same name. It was built from the removed Python spec `packaging/fedora/tuxthing.spec` with an empty Committish; its *Auto-rebuild* is off now and stays off. Keeping the package keeps 0.3.x users on the upgrade path:

     ```sh
     copr-cli edit-package-scm henryvx/TuxThing --name tuxthing \
       --clone-url https://github.com/HenryVX7/TuxThing.git --commit vX.Y.Z-alpha.N \
       --spec packaging/rust/fedora/tuxthing.spec --type git --method rpkg
     ```

   - Add `tuxthing-desktop` with `add-package-scm` and the same options, spec `packaging/rust/fedora/tuxthing-desktop.spec`.

6. AUR, once the AUR package exists: the script prints the steps.

## CI

`.gitlab-ci.yml` runs on the GitLab Kubernetes runner. Each job's work is a script in `ci/`. Run as root in the job's image, a script installs what it needs and then runs the checks as an unprivileged `builder` user. Run as a normal user, it only runs the checks. Root is avoided because `admin::tests::refuses_directories_it_does_not_own` fails as root, and `makepkg` refuses to run as root. To run a script in a container, give it a copy of the tree, because it chowns the tree to `builder`.

What runs when:

| Pipeline | Jobs |
|---|---|
| Merge request | The checks below. Each one is skipped only when nothing it builds from has changed. |
| Push to `main`, or a pipeline started from the web UI or the API | Every check |
| Tag `vX.Y.Z` or `vX.Y.Z-pre` | Every check, then the release jobs |
| Branch push without a merge request, or any other tag | Nothing |

Checks:

- `web`: the `web/` Node tests and `scripts/check-es2018.js`.
- `rust`: `cargo fmt --check`, `clippy -D warnings`, `cargo test` and `cargo build` in `rust/`.
- `rust-e2e`: `rust/tests/pilot.mjs` and `mpris.mjs` against the binary from `rust`, with `dbus-daemon`. It fails if a real `adb` is on `PATH`.
- `desktop-web`: `npm ci`, `npm run check` and `npm run build` in `desktop/`.
- `desktop-tauri`: fmt, clippy and `cargo test` in `desktop/src-tauri`, with the WebKitGTK 4.1 and gtk-layer-shell dev packages. It uses `desktop/dist` from `desktop-web`.
- `windows-cross`: `clippy -D warnings` for `x86_64-pc-windows-gnu` on both crates, with mingw-w64.

The desktop jobs also run when `rust/` changes, because the desktop crate compiles `rust/src/admin.rs`. The Rust jobs also run when `web/` or `device/` changes, because the binary embeds those files. A merge request that changes `scripts/release.sh`, `packaging/` or `ci/` also runs `release-artefacts`. When it changes `packaging/`, it gets the two package jobs as manual jobs.

Release jobs, on a tag:

- `release-artefacts`: `scripts/release.sh --artefacts` builds the source tarball, the vendored crates, the Linux binary tarball and `SHA256SUMS`, and runs `smoke.sh`. First, `ci/release-version.sh` checks that the tag matches the version in `rust/Cargo.toml`, `desktop/` and the package files.
- `arch-packages`: builds `tuxthing` and `tuxthing-desktop` with `makepkg` in `archlinux:latest`, running `check()`. It then installs both and runs namcap, which only reports.
- `fedora-packages`: builds both RPMs with `rpmbuild` in `fedora:latest`. The service builds from the vendored tarball and the desktop package downloads what it needs. The job then installs both with `dnf` and runs rpmlint, which only reports.
- Both package jobs run `systemd-analyze --user verify` on the installed units.
- `gitlab-release`: runs after every other job has passed. It uploads the artefacts, the packages and `PACKAGES.SHA256SUMS` to the generic package `tuxthing/X.Y.Z` in the GitLab package registry, then creates the GitLab release for the tag with links to those files. GitLab has no pre-release flag, so a suffixed version is named "TuxThing vX.Y.Z-pre (pre-release)". If the job is run again after the release exists, it fails. Delete the release first.

To try the release jobs without a tag, start a pipeline on a branch with the variable `RELEASE_TEST=true`, from *Build › Pipelines › New pipeline* or the API. `gitlab-release` then only prints what it would upload and release.

### RELEASE_DENYLIST

CI has no `.release-denylist`. Add it once as a project variable under *Settings › CI/CD › Variables*:

- Key `RELEASE_DENYLIST`, type **File**, and the contents of your `.release-denylist` as the value.
- **Protected**, so that only protected refs get it. Then protect the release tags under *Settings › Repository › Protected tags* (`v*`, allowed to create: Maintainers). Otherwise tag pipelines do not get the variable.
- Clear **Expand variable reference**, because the patterns contain `$`.
- It cannot be masked, because GitLab masks only single-line values without spaces. The job never prints it. A hit prints the matching line of the tree, as it does locally.

When it is set, `release-artefacts` scans as `scripts/release.sh` does locally. When it is not set, the job prints `NOT SCANNED` for each scan it skips, and the release text says so. Either way, `--from-ci` scans again with your local `.release-denylist` before anything goes public.

### Publishing a CI build

Instead of rebuilding in step 3 of [Release](#release):

1. Run step 1 as usual, then `git push origin main vX.Y.Z-alpha.N`. The tag pipeline builds and checks everything and creates the GitLab release.
2. Optional: copy the Windows installer and `.cer` into the output directory, as in step 2.
3. Once the pipeline has passed, run from the release commit:

   ```sh
   env GITLAB_TOKEN=<token with read_api> scripts/release.sh --publish --from-ci --out ~/tuxthing-dist/X.Y.Z-alpha.N --dry-run
   env GITLAB_TOKEN=<token with read_api> scripts/release.sh --publish --from-ci --out ~/tuxthing-dist/X.Y.Z-alpha.N
   ```

   `--from-ci` downloads the source, vendor and binary tarballs and `SHA256SUMS` from the package registry of `origin`'s project. It then checks:

   - the files against `SHA256SUMS`;
   - that the source tarball is exactly `git archive` of the tag;
   - the source and binary tarballs against `.release-denylist`;
   - the binary, with `smoke.sh`.

   It replaces the locally built artefacts in the output directory. Everything after that is the same as a normal `--publish`: the Windows installer, `SHA256SUMS`, the pushes, the y/N prompt and the GitHub release. The binary on GitHub is then the one CI built in Debian trixie (glibc 2.41).

The Arch and Fedora packages from the GitLab release are for testing. They are not uploaded to GitHub. COPR and the AUR still build from the GitHub tag.

## When something stops halfway

- A denylist hit stops the script before any push. Fix the tree on `main` and release again, or fix the notes file.
- "github main is at …, local public expects …": GitHub's `main` changed outside this script. Fetch `github`, look at what changed, and bring `public` up to date by hand. Never force-push.
- Answering no at the prompt leaves `public` and `public/vX.Y.Z` in place locally. Run `--publish` again to continue; it reuses them.
- If `gh release create` fails after the GitHub push, the script prints the command; run it again by hand once the cause is fixed. Running `--publish` again refuses, because the tag is already on GitHub.
