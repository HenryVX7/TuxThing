# AUR package: tuxthing

`PKGBUILD` here builds from the public GitHub release tarball
(`https://github.com/HenryVX7/TuxThing/archive/refs/tags/vX.Y.Z.tar.gz`). It is separate from
`packaging/arch/PKGBUILD`, which `make package` uses to build the local working tree. The
install layout and `tuxthing.install` hooks are the same in both. `package()` reads
`packaging/arch/*` and `packaging/tuxthing-settings.desktop` from inside the release tarball.

## First publish

Your SSH key must be registered on your AUR account.

```sh
git clone ssh://aur@aur.archlinux.org/tuxthing.git aur-tuxthing
cp packaging/aur/{PKGBUILD,.SRCINFO,tuxthing.install} aur-tuxthing/
cd aur-tuxthing
makepkg -sf            # optional: build, run check() and test locally first
git add PKGBUILD .SRCINFO tuxthing.install
git commit -m "tuxthing 0.3.1-1"
git push origin master
```

## Bump for a new release

Do this after the `vX.Y.Z` tag is on GitHub:

```sh
cd packaging/aur
sed -i 's/^pkgver=.*/pkgver=X.Y.Z/; s/^pkgrel=.*/pkgrel=1/' PKGBUILD
updpkgsums                          # from pacman-contrib: downloads the tarball and rewrites sha256sums
makepkg --printsrcinfo > .SRCINFO
makepkg -sf && namcap PKGBUILD *.pkg.tar.zst   # optional check
```

Then copy the three files into the AUR clone, commit `tuxthing X.Y.Z-1` and push. If you only
change packaging (same upstream version), bump `pkgrel` instead and regenerate `.SRCINFO`.

Always commit `.SRCINFO` together with every `PKGBUILD` change, because the AUR reads it.

## Known namcap warnings (expected)

- `Referenced library 'python'/'sh'` and `tuxthing.__main__.main`: namcap misreads the
  shebangs. `sh` belongs to the device script, which runs on the Car Thing, not the host.
- `Dependency included, but may not be needed` for `android-tools`, `pipewire-pulse` and
  `wireplumber`: tuxthing calls these at runtime as `adb`, `pactl` and `wpctl`, so they are
  needed.
