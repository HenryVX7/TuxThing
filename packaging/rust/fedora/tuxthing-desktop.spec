%global tag 1.0.0

Name:           tuxthing-desktop
Version:        %{lua: print((rpm.expand("%{tag}"):gsub("-", "~")))}
Release:        1%{?dist}
Summary:        Status window and tray icon for the TuxThing Car Thing service

License:        MIT
URL:            https://github.com/HenryVX7/TuxThing
Source0:        %{url}/archive/refs/tags/v%{tag}.tar.gz#/tuxthing-%{tag}.tar.gz

ExclusiveArch:  %{rust_arches}

BuildRequires:  cargo-rpm-macros >= 26
BuildRequires:  nodejs
BuildRequires:  npm
BuildRequires:  desktop-file-utils
BuildRequires:  systemd-rpm-macros
BuildRequires:  pkgconfig(gtk+-3.0)
BuildRequires:  pkgconfig(webkit2gtk-4.1)
BuildRequires:  pkgconfig(javascriptcoregtk-4.1)
BuildRequires:  pkgconfig(libsoup-3.0)
BuildRequires:  pkgconfig(dbus-1)

Provides:       tuxthing-rs-desktop = %{version}-%{release}
Obsoletes:      tuxthing-rs-desktop < %{version}-%{release}

Requires:       tuxthing
Requires:       webkit2gtk4.1
Requires:       gtk3
Requires:       hicolor-icon-theme
Requires:       xdg-utils
Recommends:     gtk-layer-shell

%description
A small window and tray icon for the TuxThing service: what is playing, which
Car Thing is connected, and the service's settings. It talks to the running
tuxthing service over its admin socket and never starts the service itself.
On niri, sway, Hyprland and KDE it shows its flyout as a layer surface when
gtk-layer-shell is installed. The tray icon uses StatusNotifierItem over D-Bus.


%prep
%autosetup -n TuxThing-%{tag}
cd desktop
npm ci --no-audit --no-fund
cd src-tauri
%cargo_prep -N
CARGO_HOME=.cargo CARGO_NET_OFFLINE=false cargo fetch --locked
find .cargo/registry/src -type f -name '*.rs' -perm /111 -exec chmod a-x {} +


%build
cd desktop
npm run build
cp node_modules/@fontsource-variable/roboto/LICENSE LICENSE.roboto
cp node_modules/@mdi/js/LICENSE LICENSE.mdi
cd src-tauri
%cargo_build -f tauri/custom-protocol
%cargo_license_summary -f tauri/custom-protocol
%{cargo_license -f tauri/custom-protocol} > LICENSE.dependencies


%install
install -Dpm755 desktop/src-tauri/target/rpm/tuxthing-desktop %{buildroot}%{_bindir}/tuxthing-desktop
desktop-file-install --dir=%{buildroot}%{_datadir}/applications packaging/rust/app.hphan.tuxthing.desktop
install -Dpm644 desktop/src-tauri/icons/icon.png %{buildroot}%{_datadir}/icons/hicolor/128x128/apps/app.hphan.tuxthing.png
echo %{_bindir}/tuxthing-desktop > files.list
if [ -f packaging/rust/tuxthing-desktop.service ]; then
  install -Dpm644 packaging/rust/tuxthing-desktop.service %{buildroot}%{_userunitdir}/tuxthing-desktop.service
  echo %{_userunitdir}/tuxthing-desktop.service >> files.list
fi


%check
desktop-file-validate %{buildroot}%{_datadir}/applications/app.hphan.tuxthing.desktop


%post
if [ -f %{_userunitdir}/tuxthing-desktop.service ]; then
%systemd_user_post tuxthing-desktop.service
fi

%preun
if [ -f %{_userunitdir}/tuxthing-desktop.service ]; then
%systemd_user_preun tuxthing-desktop.service
fi


%files -f files.list
%license LICENSE desktop/src-tauri/LICENSE.dependencies desktop/LICENSE.roboto desktop/LICENSE.mdi
%{_datadir}/applications/app.hphan.tuxthing.desktop
%{_datadir}/icons/hicolor/128x128/apps/app.hphan.tuxthing.png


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

* Sun Dec 20 2026 Henry <github@henrythephan.com> - 1.0.0~alpha.1-1
- Desktop app package
