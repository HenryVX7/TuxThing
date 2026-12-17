# Fedora / COPR packaging

`tuxthing.spec` builds a noarch RPM from the GitHub release tarball
(`https://github.com/HenryVX7/TuxThing/archive/refs/tags/v<version>.tar.gz`).
The installed layout matches the Arch package (`/usr/share/tuxthing/{web,device,VERSION}`,
user unit, udev rule, desktop entry).

Tested in containers: Fedora 41, 42, 43, 44 and 45. On Fedora ≤ 42, `%prep`
rewrites the PEP 639 `license = "MIT"` in pyproject.toml to the table form because
setuptools < 77 rejects it.

## Local build

```sh
sudo dnf install rpm-build rpmdevtools pyproject-rpm-macros python3-devel \
    systemd-rpm-macros desktop-file-utils
rpmdev-setuptree
cp packaging/fedora/tuxthing.spec ~/rpmbuild/SPECS/
cd ~/rpmbuild/SPECS
spectool -g -R tuxthing.spec          # downloads the tag tarball into SOURCES/
sudo dnf builddep tuxthing.spec
rpmbuild -ba tuxthing.spec            # add --without check to skip the pytest run
```

`%generate_buildrequires` adds the Python deps (aiohttp, dbus-next, pytest, pytest-asyncio)
dynamically. Outside mock/COPR, loop `rpmbuild -br tuxthing.spec` and
`sudo dnf builddep ~/rpmbuild/SRPMS/*.buildreqs.nosrc.rpm` until `-br` exits 0, then run `-ba`.
mock and COPR handle this automatically.

For a source RPM only: `rpmbuild -bs tuxthing.spec`.

## COPR setup (once)

1. Log in at https://copr.fedorainfracloud.org with a FAS account. Then go to
   *New Project*: name `tuxthing`, select the chroots (e.g. `fedora-41-x86_64`,
   `fedora-42-x86_64`, `fedora-43-x86_64`, `fedora-rawhide-x86_64`; it's noarch, so one arch is
   enough, but adding `aarch64` doesn't hurt). Leave "Follow Fedora branching" on.
2. Add the package. Pick one of these:
   - **SCM** (recommended): *Packages → New package → SCM*
     - Clone URL: `https://github.com/HenryVX7/TuxThing.git`
     - Committish: `v0.3.1` (or empty for the default branch)
     - Subdirectory: empty
     - Spec File: `packaging/fedora/tuxthing.spec`
     - Type: git, SRPM build method: `rpkg`. rpkg runs `spectool` to fetch Source0 from the
       GitHub tag, so the tag must already exist on GitHub.
     - Tick "Auto-rebuild" if you want the webhook below.
   - **Upload SRPM**: build it with `rpmbuild -bs tuxthing.spec` (see above), then use
     *Builds → New build → Upload* or run `copr-cli build tuxthing ~/rpmbuild/SRPMS/tuxthing-*.src.rpm`.
3. Users install with:
   ```sh
   sudo dnf copr enable <your-fas-name>/tuxthing
   sudo dnf install tuxthing
   tuxthing setup            # as the normal user
   ```

CLI alternative: `pip install copr-cli`, put your API token from
https://copr.fedorainfracloud.org/api/ in `~/.config/copr`, then:

```sh
copr-cli create tuxthing --chroot fedora-42-x86_64 --chroot fedora-43-x86_64 --chroot fedora-rawhide-x86_64
copr-cli add-package-scm tuxthing --name tuxthing \
    --clone-url https://github.com/HenryVX7/TuxThing.git \
    --spec packaging/fedora/tuxthing.spec --method rpkg --webhook-rebuild on
copr-cli build-package tuxthing --name tuxthing
```

## Releasing a new version

1. `scripts/release.sh X.Y.Z` sets `Version:`, resets `Release:` to `1%{?dist}` and adds a
   `%changelog` entry before it tags, so the spec inside each GitHub tag matches the tag.
   For packaging-only fixes, bump `Release:` by hand instead (2, 3, …) and add a changelog entry.
2. Commit and push the tag to GitHub. The tarball must exist before COPR builds.
3. COPR: run `copr-cli build-package tuxthing --name tuxthing` (SCM), or upload a new SRPM.
   If the SCM package pins *Committish* to a tag, update it first.

`/usr/share/tuxthing/VERSION` holds `%{version}-%{release}`. When an upgrade changes it, a running
`tuxthing.service` restarts itself.

## Optional: auto-rebuild on push

In COPR, go to *Settings → Integrations*, copy the GitHub webhook URL, and add it in GitHub under
*Settings → Webhooks* (content type `application/json`, "Just the push event", or also tags).
The SCM package must have "Auto-rebuild" ticked. Each push then rebuilds from the committish
configured in COPR. Leave the committish empty to build the default branch. The spec still pulls
Source0 for `Version:`, so a rebuild without a version bump produces the same package.

## Known rpmlint warnings (expected)

- `spelling-error` for `adb` and `systemd` in `%description`.
- `non-executable-script .../device/sleepd/tuxthing-sleepd.sh 644`: setup pushes this script to the
  Car Thing and makes it executable there. It never runs on the PC.
- `no-manual-page-for-binary tuxthing`: there is no man page.
- `desktopfile-without-binary ... xdg-open`: `xdg-utils` is in `Requires`.
- `setlocale` warnings in minimal containers.

`%check` runs the pytest suite, which needs `ps` (procps-ng) for one macro test. The spec lists it
as a build dependency because minimal buildroots (containers, mock, COPR) lack it.
