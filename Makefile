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

.PHONY: fmt
fmt:
	nix fmt

.PHONY: clean
clean:
	cargo clean
	rm -rf node_modules dist

.PHONY: ci
ci:
	cargo fmt --all --check
	cargo clippy --locked --workspace --all-targets --no-default-features --features overhear/custom-protocol -- -D warnings
	CARGO_BUILD_JOBS=2 cargo test --locked --workspace --all-targets --no-default-features --features overhear/custom-protocol -- --test-threads=2
	pnpm exec tsc --noEmit
	pnpm test
