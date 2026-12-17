# tuxthing — dev / test / packaging shortcuts.
SHELL := /bin/bash
PY ?= .venv/bin/python
VERSION := $(shell sed -n 's/^version *= *"\(.*\)"/\1/p' pyproject.toml | head -n1)
BUILD_DIR ?= $(or $(TMPDIR),/tmp)/tuxthing-pkg-build
# -d: runtime depends (python-aiohttp, ...) aren't needed to build an `any`
# package; pacman resolves them at install time. Override to e.g. "-f -s".
MAKEPKG_FLAGS ?= -f -d

.PHONY: test package dev clean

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
