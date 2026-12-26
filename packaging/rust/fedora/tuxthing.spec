%bcond check 1
%global tag 1.0.0

Name:           tuxthing
Version:        %{lua: print((rpm.expand("%{tag}"):gsub("-", "~")))}
Release:        1%{?dist}
Summary:        Now-playing screen for a Spotify Car Thing driven by a Linux PC

License:        MIT
URL:            https://github.com/HenryVX7/TuxThing
Source0:        %{url}/archive/refs/tags/v%{tag}.tar.gz#/%{name}-%{tag}.tar.gz
Source1:        %{url}/releases/download/v%{tag}/%{name}-%{tag}-vendor.tar.xz

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo-rpm-macros >= 26
BuildRequires:  procps-ng
BuildRequires:  systemd-rpm-macros

Provides:       tuxthing-rs = %{version}-%{release}
Obsoletes:      tuxthing-rs < %{version}-%{release}

Requires:       android-tools
Requires:       pulseaudio-utils
Recommends:     wireplumber
Recommends:     libsecret

%description
TuxThing turns a Spotify Car Thing into a now-playing screen for a Linux PC.
The service reads MPRIS players over D-Bus, controls PipeWire volume and the
microphone, and serves the screen to the Car Thing over adb. It controls
the PC unless started with --read-only and only forwards an enrolled Car
Thing or one given by its serial. Includes a
hardened systemd user unit and a udev rule that gives the logged-in user
access to the Car Thing.


%prep
%autosetup -n TuxThing-%{tag} -a1
cd rust
%cargo_prep -v vendor


%build
cd rust
%cargo_build
%cargo_vendor_manifest
%cargo_license_summary
%{cargo_license} > LICENSE.dependencies


%install
install -Dpm755 rust/target/rpm/tuxthing %{buildroot}%{_bindir}/tuxthing
install -Dpm644 packaging/rust/tuxthing.service %{buildroot}%{_userunitdir}/tuxthing.service
install -Dpm644 packaging/rust/udev/60-tuxthing.rules %{buildroot}%{_udevrulesdir}/60-tuxthing.rules
install -Dpm644 -t %{buildroot}%{_datadir}/%{name}/udev packaging/rust/udev/optional/*.rules


%check
%if %{with check}
cd rust
%cargo_test
%endif


%post
%systemd_user_post tuxthing.service
udevadm control --reload >/dev/null 2>&1 || :
if [ "$1" -eq 1 ]; then
cat <<'MSG'
==> TuxThing is installed. As your normal user, start it with:
      systemctl --user enable --now tuxthing
    The Car Thing's buttons, knob and macros control this PC, and so can any
    local program. Enroll a Car Thing with `tuxthing setup`. To make it
    read-only, run `systemctl --user edit tuxthing` and set
    ExecStart=/usr/bin/tuxthing --read-only
    after an empty ExecStart= line. Replug the Car Thing for the udev rule.
==> Moving over from tuxthing-rs? As your normal user, run
    systemctl --user disable --now tuxthing-rs.service (or remove its link in
    ~/.config/systemd/user/default.target.wants), move a tuxthing-rs.service.d
    override to tuxthing.service.d with /usr/bin/tuxthing in it, then
    systemctl --user daemon-reload and systemctl --user enable --now tuxthing.
    `tuxthing doctor` lists anything left over.
MSG
else
cat <<'MSG'
==> A running tuxthing.service restarts itself within about 10 s to load this version.
MSG
fi

%preun
%systemd_user_preun tuxthing.service

%postun
udevadm control --reload >/dev/null 2>&1 || :


%files
%license LICENSE rust/LICENSE.dependencies rust/cargo-vendor.txt
%doc packaging/rust/README.md
%{_bindir}/tuxthing
%{_userunitdir}/tuxthing.service
%{_udevrulesdir}/60-tuxthing.rules
%{_datadir}/%{name}/


%changelog
* Sat Dec 26 2026 Henry <github@henrythephan.com> - 1.0.0-1
- Release 1.0.0

* Thu Dec 24 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.7-1
- Release 1.0.0-alpha.7

* Thu Dec 24 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.6-1
- Release 1.0.0-alpha.6

* Thu Dec 24 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.5-1
- Release 1.0.0-alpha.5

* Tue Dec 22 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.4-1
- Release 1.0.0-alpha.4

* Tue Dec 22 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.3-1
- Release 1.0.0-alpha.3

* Sun Dec 20 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.2-1
- Rename tuxthing-rs to tuxthing; replaces tuxthing-rs and the Python tuxthing

* Sat Dec 19 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.1-1
- Rust service package
