# tuxthing — dev / test / packaging shortcuts.
SHELL := /bin/bash
PY ?= .venv/bin/python
# Package version from git (0.1.0 on a release tag, 0.1.0.r3.g1a2b3c4 after it); see scripts/pkgver.sh
VERSION := $(shell scripts/pkgver.sh)
BUILD_DIR ?= $(or $(TMPDIR),/tmp)/tuxthing-pkg-build
# -d: runtime depends (python-aiohttp, ...) aren't needed to build an `any`
# package; pacman resolves them at install time. Override to e.g. "-f -s".
MAKEPKG_FLAGS ?= -f -d

.PHONY: test package dev clean release

test:
	$(PY) -m pytest -q
	@if command -v node >/dev/null 2>&1; then node --test web/test/; \
	 else echo "node not found: skipping web tests"; fi

dev:
	$(PY) -m tuxthing serve --port 8781 --no-device

# Source tarball = the working tree (tracked + untracked, minus .gitignore'd
# files), so uncommitted changes are packaged too. Offline.
package:
	rm -rf "$(BUILD_DIR)"
	mkdir -p "$(BUILD_DIR)"
	git ls-files -z --cached --others --exclude-standard \
	  | while IFS= read -r -d '' f; do [ -f "$$f" ] && printf '%s\0' "$$f"; done \
	  | tar --null -T - --transform 's,^,tuxthing-$(VERSION)/,' -czf "$(BUILD_DIR)/tuxthing-$(VERSION).tar.gz"
	cp packaging/arch/PKGBUILD packaging/arch/tuxthing.install "$(BUILD_DIR)/"
	sed -i 's/^pkgver=.*/pkgver=$(VERSION)/' "$(BUILD_DIR)/PKGBUILD"
	cd "$(BUILD_DIR)" && makepkg $(MAKEPKG_FLAGS)
	@echo; echo "Built:"; ls -1 "$(BUILD_DIR)"/*.pkg.tar.zst
	@echo "Install with: sudo pacman -U <that file>"

clean:
	rm -rf "$(BUILD_DIR)" build dist tuxthing.egg-info
	find . -path ./.venv -prune -o -name __pycache__ -type d -prune -exec rm -rf {} +

# make release RELEASE=0.2.0  -> bump, tag + push GitLab (origin), mirror to the public
# branch, scrub check, tag + push GitHub. See scripts/release.sh.
release:
	@test -n "$(RELEASE)" || { echo "usage: make release RELEASE=x.y.z"; exit 2; }
	scripts/release.sh "$(RELEASE)"
