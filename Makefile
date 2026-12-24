SHELL := /bin/bash
NODE ?= node

.PHONY: test dev

test:
	cd rust && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked && cargo build --locked
	$(NODE) --test rust/tests/pilot.mjs rust/tests/mpris.mjs
	npm ci --prefix scripts --no-audit --no-fund
	$(NODE) --test web/test/*.test.js
	$(NODE) scripts/check-es2018.js
	cd desktop && npm ci --no-audit --no-fund && npm run check && npm run build

dev:
	cargo run --locked --manifest-path rust/Cargo.toml -- --demo
