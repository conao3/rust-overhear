PRETTIER_FILES := "src/**/*.{ts,tsx,css}" "scripts/**/*.mjs" "package.json" "biome.json" "tsconfig*.json" "vite.config.ts" "index.html" "caption.html" "README.md" "AGENTS.md" "scripts/README.md" ".github/workflows/*.yml"

.PHONY: install
install:
	pnpm install

.PHONY: dev
dev: install
	pnpm tauri dev

.PHONY: dev-server
dev-server:
	cargo run -p overhear-server -- server start-server --port 4747 --no-auth --graphiql

.PHONY: dev-web
dev-web: install
	pnpm dev

.PHONY: build
build: install
	pnpm build
	cargo build --workspace

.PHONY: test
test:
	cargo test --workspace
	pnpm exec tsc --noEmit
	pnpm test

.PHONY: lint
lint:
	pnpm lint

.PHONY: deny
deny:
	cargo deny check advisories licenses

.PHONY: fmt
fmt:
	nix fmt

.PHONY: clean
clean:
	cargo clean
	rm -rf node_modules dist

.PHONY: ci
ci:
	prettier --check $(PRETTIER_FILES)
	pnpm lint
	pnpm test
	pnpm build
	cargo fmt --all --check
	@if [ -n "$${APRIL_LIB_DIR:-}" ] && [ -f "$$APRIL_LIB_DIR/libaprilasr.so" ]; then \
		CARGO_BUILD_JOBS=2 cargo clippy --locked --workspace --all-targets --features overhear/custom-protocol -- -D warnings; \
	else \
		stub_dir="$$(mktemp -d)"; \
		trap 'rm -rf "$$stub_dir"' EXIT; \
		sh scripts/build-april-stub.sh "$$stub_dir"; \
		APRIL_LIB_DIR="$$stub_dir" CARGO_BUILD_JOBS=2 cargo clippy --locked --workspace --all-targets --features overhear/custom-protocol -- -D warnings; \
	fi
	CARGO_BUILD_JOBS=2 cargo clippy --locked --workspace --all-targets --no-default-features --features overhear/custom-protocol -- -D warnings
	CARGO_BUILD_JOBS=2 cargo test --locked --workspace --all-targets --no-default-features --features overhear/custom-protocol -- --test-threads=2
	CARGO_BUILD_JOBS=2 cargo build --locked --workspace --no-default-features --features overhear/custom-protocol
