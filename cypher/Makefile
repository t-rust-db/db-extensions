.PHONY: help build test lint format check doc clean

help:  ## Show the targets
	@grep -hE '^[a-z-]+:.*##' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  %-8s %s\n", $$1, $$2}'

build:  ## Compile the crate
	cargo build

test:  ## Run the tests (needs sqlite3 on PATH)
	cargo test

lint:  ## Clippy with warnings as errors, and the format check
	cargo clippy --all-targets -- -D warnings
	cargo fmt -- --check

format:  ## Format the sources
	cargo fmt

check: lint test  ## Everything a change must pass

doc:  ## Build the API docs
	cargo doc --no-deps

clean:  ## Remove build output
	cargo clean
