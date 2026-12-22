set shell := ["bash", "-cu"]

# List the available recipes.
[private]
default:
    @just --list

alias sync := install

# Install cubrid-ci (linked into ~/.local/bin) and bundled skills from this checkout.
install:
    cargo install --path . --locked
    ./scripts/link-binary.sh
    ./scripts/install-skills.sh

# Install bundled skills (copy to ~/.agents/skills and link for Claude, Codex, and Antigravity).
install-skills:
    ./scripts/install-skills.sh

# Run cubrid-ci, passing any remaining arguments to the CLI.
run *args:
    cargo run -- {{args}}

# Check the project without producing a runnable binary.
check:
    cargo check --all-targets

# Run all tests.
test:
    cargo test --all-targets

# Run Clippy with warnings treated as errors.
lint:
    cargo clippy --all-targets --all-features -- -D warnings

# Format Rust source files.
fmt:
    cargo fmt --all

# Check Rust formatting without rewriting files.
fmt-check:
    cargo fmt --all -- --check

# Run the full local verification suite (fmt-check, check, test, lint).
verify: fmt-check check test lint

# Build the debug binary.
build:
    cargo build

# Build the optimized release binary.
release:
    ./scripts/build-release.sh

# Build the release twice in independent clones and compare binary hashes.
verify-release-reproducible:
    ./scripts/verify-release-reproducibility.sh

# Regenerate README and architecture diagrams from Archify sources.
readme-diagrams:
    ./scripts/build-readme-diagrams.sh

# Remove Cargo build artifacts.
clean:
    cargo clean
