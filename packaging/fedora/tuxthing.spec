# Fedora / COPR package for TuxThing. See packaging/fedora/README.md.
# Builds from the GitHub release tarball; bump Version (and reset Release) per tag.

# The pytest suite needs pytest-asyncio; build with --without check to skip it.
%bcond check 1

Name:           tuxthing
Version:        0.3.3
Release:        1%{?dist}
Summary:        Now-playing screen for a Spotify Car Thing driven by a Linux PC

License:        MIT
URL:            https://github.com/HenryVX7/TuxThing
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz

BuildArch:      noarch

BuildRequires:  python3-devel
BuildRequires:  systemd-rpm-macros
BuildRequires:  desktop-file-utils
%if %{with check}
# tests/test_macros.py runs `ps` (not in minimal/mock buildroots)
BuildRequires:  procps-ng
%endif

Requires:       python3-aiohttp
Requires:       python3-dbus-next
Requires:       android-tools
# pactl (volume and mic control)
Requires:       pulseaudio-utils
# the settings desktop entry runs xdg-open
Requires:       xdg-utils
# wpctl (preferred for system volume; pactl is the fallback)
Recommends:     wireplumber

%description
TuxThing turns a Spotify Car Thing into a now-playing screen for a Linux PC:
it reads MPRIS players over D-Bus, controls PipeWire volume, and serves a web
UI that the Car Thing displays over adb. Includes a systemd user service, a
udev rule for the device and a settings desktop entry.

After installing, run `tuxthing setup` as your normal user.


%prep
%autosetup -n TuxThing-%{version}
%if 0%{?fedora} && 0%{?fedora} < 43
# setuptools < 77 (Fedora <= 42) rejects the PEP 639 SPDX license string.
sed -i -e 's/^license = "MIT"$/license = {text = "MIT"}/' -e '/^license-files = /d' pyproject.toml
%endif


%generate_buildrequires
%pyproject_buildrequires %{?with_check:-x test}


%build
%pyproject_wheel


%install
%pyproject_install
%pyproject_save_files tuxthing

# Data files: config.data_dir() falls back to /usr/share/tuxthing.
install -d %{buildroot}%{_datadir}/%{name}
cp -r --no-preserve=ownership web device %{buildroot}%{_datadir}/%{name}/
rm -rf %{buildroot}%{_datadir}/%{name}/web/test
find %{buildroot}%{_datadir}/%{name} -type d -exec chmod 755 {} +
find %{buildroot}%{_datadir}/%{name} -type f -exec chmod 644 {} +

# Build version for `tuxthing --version`; the running service watches this file
# and restarts itself when an upgrade changes it.
printf '%s\n' '%{version}-%{release}' > %{buildroot}%{_datadir}/%{name}/VERSION
chmod 644 %{buildroot}%{_datadir}/%{name}/VERSION

install -Dpm644 packaging/arch/tuxthing.service %{buildroot}%{_userunitdir}/tuxthing.service
install -Dpm644 packaging/arch/60-tuxthing.rules %{buildroot}%{_udevrulesdir}/60-tuxthing.rules
install -Dpm644 packaging/tuxthing-settings.desktop \
    %{buildroot}%{_datadir}/applications/tuxthing-settings.desktop


%check
desktop-file-validate %{buildroot}%{_datadir}/applications/tuxthing-settings.desktop
%if %{with check}
# Test the source tree: the suite expects web/ and device/ next to the package
# (dev-checkout layout), which the buildroot's site-packages copy doesn't have.
export PYTHONPATH=$PWD
%pytest -q
%else
%pyproject_check_import
%endif


%post
%systemd_user_post tuxthing.service
udevadm control --reload >/dev/null 2>&1 || :
if [ "$1" -eq 1 ]; then
cat <<'MSG'
==> TuxThing is installed. Finish the setup as your normal user (not root):
      tuxthing setup
    It enables the user service (tuxthing.service), waits for the Car Thing
    and installs the screen loader + sleep daemon on it.
==> The udev rule for the Car Thing was installed: replug it if it's connected.
MSG
else
cat <<'MSG'
==> A running tuxthing.service restarts itself within ~10 s to load this version.
    If the Car Thing parts changed, also run as your user: tuxthing setup --device-only
MSG
fi

%preun
%systemd_user_preun tuxthing.service
if [ "$1" -eq 0 ]; then
cat <<'MSG'
==> To put the Car Thing back to stock daemons before removing, run as your user:
      tuxthing uninstall-device
MSG
fi

%postun
udevadm control --reload >/dev/null 2>&1 || :


%files -f %{pyproject_files}
%license LICENSE
%doc README.md
%{_bindir}/tuxthing
%{_datadir}/%{name}/
%{_userunitdir}/tuxthing.service
%{_udevrulesdir}/60-tuxthing.rules
%{_datadir}/applications/tuxthing-settings.desktop


%changelog
* Thu Dec 17 2026 Henry <github@henrythephan.com> - 0.3.3-1
- Release 0.3.3

* Thu Dec 17 2026 Henry <github@henrythephan.com> - 0.3.2-1
- Auto-repair after the Car Thing falls back to stock firmware; distro-aware hints;
  declare yarl; Fedora packaging

* Thu Dec 17 2026 Henry <github@henrythephan.com> - 0.3.1-1
- Initial Fedora/COPR package
