# Repository-level tasks that don't belong to any one family's own tooling
# (cargo covers the Rust crates; this covers cross-cutting operations on the
# monorepo as a whole).

.PHONY: github-pages ci-minimum-supported-rust-version test-benchmarks test-coverage smoke test-changed ci-fast test-ci-local install-hooks dist-apt

# Fast cheap-first local smoke checks across repo gates and Rust workspaces.
smoke:
	./bin/ci-local --smoke

# Run smoke checks scoped strictly to changed workspaces/docs/site/scripts.
test-changed:
	./bin/ci-local --changed

# Full non-DB local CI suite (fmt, multi-release clippy, full non-DB tests, doctests, rustdoc).
ci-fast:
	./bin/ci-local --fast

# Self-tests for bin/ci-changes, bin/ci-local, and .githooks/pre-push.
test-ci-local:
	./bin/test-ci-local

# Install git hooks from .githooks/ (core.hooksPath=.githooks).
install-hooks:
	./bin/install-hooks

# Publish fhir-rust.github.io/ (a monorepo subtree, spec/monorepo-github-pages/)
# to the standalone, read-only GitHub Pages export repo. See bin/make-github-pages
# for what this actually runs and why.
github-pages:
	bin/make-github-pages

# Check and test every workspace on the MSRV (N-2) and N-1 toolchains.
ci-minimum-supported-rust-version:
	bin/make-ci-minimum-supported-rust-version

# Criterion micro-benchmarks for the audit chain (fhir-store; pure CPU, no database).
test-benchmarks:
	bin/test-benchmarks

# Line coverage with cargo-llvm-cov (cargo install cargo-llvm-cov). Default:
# fhir-store; `make test-coverage WORKSPACE=all` or a workspace name.
test-coverage:
	bin/test-coverage $(WORKSPACE)

GPG_KEY_ID ?= 82BF111F447042D14B08AF68D2724C1A0E3153FD

# Build Linux amd64/arm64 binaries with cargo-dist, package .deb files with
# cargo-deb, and sign/publish the APT repository (set PKG=fhir-cli or
# PKG=fhir-axum for one package, or NO_PUSH=1 to stage without pushing).
dist-apt:
	@if [ -n "$(PKG)" ]; then \
		./bin/cargo-dist-apt --gpg-key-id "$(GPG_KEY_ID)" --pkg-name "$(PKG)"; \
	else \
		./bin/cargo-dist-apt --gpg-key-id "$(GPG_KEY_ID)" --pkg-name fhir-cli && \
		./bin/cargo-dist-apt --gpg-key-id "$(GPG_KEY_ID)" --pkg-name fhir-axum; \
	fi
