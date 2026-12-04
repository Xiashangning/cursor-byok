# Keep local test threads on the same stack budget as CI.
export RUST_MIN_STACK ?= 16777216

EXTRACTOR_DIR := support/cursor-protocol-extractor
LOCAL_LOOP_DIR := support/cursor-local-loop
DESKTOP_DIR := apps/desktop
PRODUCT_NODE := $(CURDIR)/apps/desktop/src-tauri/resources/node/cursor-byok-node
PRODUCT_NODE_BIN := $(CURDIR)/target/product-node
NODE_MAJOR := 26
# Any Node 26.x is accepted. A matching staged product runtime wins; otherwise
# the matching system runtime is used so `make check` never downloads the
# 100MB archive. Packaging still stages the exact pinned release.
NODE_BIN := $(shell if [ -x "$(PRODUCT_NODE)" ] && "$(PRODUCT_NODE)" --version 2>/dev/null | grep -q '^v$(NODE_MAJOR)\.'; then echo "$(PRODUCT_NODE)"; elif command -v node >/dev/null 2>&1 && node --version 2>/dev/null | grep -q '^v$(NODE_MAJOR)\.'; then command -v node; fi)
ifneq ($(NODE_BIN),)
export BYOK_NODE := $(NODE_BIN)
endif
CURSOR_APP ?= $(if $(filter Darwin,$(shell uname -s)),/Applications/Cursor.app,/usr/share/cursor)
export CURSOR_APP
PACKAGING_TESTS := \
	$(DESKTOP_DIR)/scripts/fetch-node.test.mjs \
	$(DESKTOP_DIR)/scripts/fetch-local-loop-assets.test.mjs \
	$(DESKTOP_DIR)/scripts/verify-release-artifacts.test.mjs \
	$(DESKTOP_DIR)/scripts/package-desktop.test.mjs \
	$(DESKTOP_DIR)/scripts/packaging-contract.test.mjs
# The local-loop integration target drives real Node lifecycles with short
# timing windows and resource waits, so it only runs serially under
# check-local-loop-rust. Keep it out of the parallel workspace test run.
SERVER_TEST_TARGETS := \
	--test build_wire \
	--test provider \
	--test application \
	--test remote_request_map

check-node-runtime check-rust check-extractor check-protocol check-local-loop check-local-loop-rust check-assets check-desktop: export PATH := $(PRODUCT_NODE_BIN):$(PATH)

.PHONY: check check-node-runtime check-rust check-extractor check-protocol check-local-loop check-local-loop-rust check-assets check-desktop \
	dev-web dev-server dev-desktop build-web build-server build-desktop build-local-loop clean

check: check-rust check-extractor check-protocol check-local-loop check-local-loop-rust check-assets check-desktop

check-node-runtime:
	@test -n "$(NODE_BIN)" || { echo "missing Node $(NODE_MAJOR).x: install it on PATH or run make build-local-loop" >&2; exit 1; }
	@mkdir -p "$(PRODUCT_NODE_BIN)"
	@ln -sfn "$(NODE_BIN)" "$(PRODUCT_NODE_BIN)/node"
	@version=$$("$(NODE_BIN)" --version); echo "$$version" | grep -q '^v$(NODE_MAJOR)\.' || { echo "Node must be $(NODE_MAJOR).x, got $$version" >&2; exit 1; }
	@version=$$(node --version); test "$$version" = "$$("$(NODE_BIN)" --version)" || { echo "test PATH resolved Node $$version instead of $(NODE_BIN)" >&2; exit 1; }

check-rust: check-node-runtime
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo test --workspace --all-targets --all-features --exclude cursor-server
	cargo test -p cursor-server --all-features --lib --bins $(SERVER_TEST_TARGETS)

# A missing tool aborts the target instead of silently skipping a gate.
check-extractor:
	@for tool in go bash jq; do command -v $$tool >/dev/null || { echo "missing required tool: $$tool" >&2; exit 1; }; done
	cd $(EXTRACTOR_DIR) && go vet ./extractor/
	cd $(EXTRACTOR_DIR) && go test ./...
	bash $(EXTRACTOR_DIR)/scripts/extract_test.sh
	bash $(EXTRACTOR_DIR)/scripts/verify_snapshot_test.sh

check-protocol:
	cargo test -p cursor-server --all-features --test build_wire -- --test-threads=1

check-local-loop: check-node-runtime
	@test -d "$(CURSOR_APP)" || { echo "missing Cursor 3.27.22 app: $(CURSOR_APP) (override with CURSOR_APP=...)" >&2; exit 1; }
	CURSOR_APP="$(CURSOR_APP)" npm --prefix $(LOCAL_LOOP_DIR) test
	@for test in $(LOCAL_LOOP_DIR)/bridge/tests/*.test.mjs; do $(NODE_BIN) --test "$$test" || exit $$?; done

check-local-loop-rust: check-node-runtime
	RUST_MIN_STACK=16777216 cargo test -p cursor-server --test local_loop --features test-support -- --test-threads=1

check-assets: check-node-runtime
	$(NODE_BIN) --test $(PACKAGING_TESTS)

check-desktop: check-node-runtime
	npm --prefix $(DESKTOP_DIR) run check

dev-web:
	npm --prefix $(DESKTOP_DIR) run dev:web

dev-server:
	CURSOR_BYOK_DATA_DIR="$(CURDIR)/target/cursor-byok-dev/server" CURSOR_CONSOLE_DIR=$(DESKTOP_DIR)/dist cargo run --package cursor-server --bin cursor-server

dev-desktop:
	CURSOR_BYOK_DATA_DIR="$(CURDIR)/target/cursor-byok-dev/desktop" npm --prefix $(DESKTOP_DIR) run tauri:dev

build-web:
	npm --prefix $(DESKTOP_DIR) run build

build-server:
	cargo build --release --package cursor-server --bin cursor-server

# Extracts the installed Cursor local loop (override with CURSOR_APP=...),
# stages the pinned Deno/Node runtimes, then re-verifies every manifest/file hash.
build-local-loop:
	node support/cursor-local-loop/extract.mjs
	node $(DESKTOP_DIR)/scripts/fetch-deno.mjs
	node $(DESKTOP_DIR)/scripts/fetch-node.mjs
	node $(DESKTOP_DIR)/scripts/fetch-local-loop-assets.mjs
	node $(DESKTOP_DIR)/scripts/fetch-local-loop-assets.mjs --verify

build-desktop:
	node $(DESKTOP_DIR)/scripts/package-desktop.mjs

# Removes the Cargo target tree and every cached runtime archive. Staged
# resources under src-tauri stay in place for the next build.
clean:
	cargo clean
