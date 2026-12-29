# Testing and packaging

Run from the checkout with the pinned Rust toolchain, a native compiler,
mdBook 0.5.2, Python 3.9 or later and `cargo-audit`. Allow loopback listeners
for the mock broker, OAuth and sidecar tests. The suites use synthetic data.

## Required local gates

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo test --locked --workspace --no-fail-fast --features unstable-internal-test-support
mkdir -p target/coverage
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --lcov --output-path target/coverage/lcov.info --fail-under-lines 90
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --features unstable-internal-test-support
mdbook build
python3 scripts/check_book.py book
cargo audit --deny warnings
```

The default suite checks the public API and CLI. Many integration tests
require `unstable-internal-test-support`. Keep that feature out of downstream
production builds. Dependency audit results depend on the advisory database
at execution time.

## Global line coverage

Install the coverage tools before the first run.

```bash
rustup component add llvm-tools-preview --toolchain 1.94.1
cargo install cargo-llvm-cov --version 0.9.1 --locked
```

Measure the entire workspace with the internal feature. Keep the 90% line
threshold and all source paths. To inspect the last instrumented run, use
`cargo llvm-cov report --html --output-dir target/coverage/html` or
`cargo llvm-cov report --json --output-path target/coverage/coverage.json`.

## Contracts and regressions

| Area | Evidence to check |
|---|---|
| CLI and MCP | Generated profiles, diagnostics, discovery, supported protocol versions, tool schemas, denied scopes and redaction |
| Documentation | SDK examples, source links, registry names, primary scopes and backend discovery. The HTML check verifies generated chapters, local links and anchors. |
| Client Portal | Mock HTTP request and response contracts, account selection, instrument resolution, quote status and unsupported operations |
| Orders | Mode binding, deadlines, decimal arithmetic, quote freshness, limits, exclusive approval reservation and replay after restart |
| Persistence | SQLite contention, write faults, backup integrity, retained tickets, no overwrite and quarantined restoration |
| Remote HTTP | OAuth discovery, origin and token checks, authorization audit, rate limits, admission and response bounds |
| Sidecar | Typed reads, role binding, renewal, expiry, revocation, restart, queues and shutdown with real local processes |

Select a focused suite during development, then rerun the gates above.

```bash
cargo test --locked --test contract_active_documentation
cargo test --locked --lib documented_tool_matrix_matches_discovery
cargo test --locked --workspace --features unstable-internal-test-support secret
cargo test --locked --features unstable-internal-test-support --test integration_financial_validation --test integration_live_quote_integrity
cargo test --locked --features unstable-internal-test-support --test integration_sidecar_network --test integration_state_restore
```

## Fixtures and timing

Use fictional values in `tests/fixtures/cpapi/`. Exclude credentials,
session material, raw headers and private paths. For live quote tests,
`tests/common/live.rs::fresh_live_fixtures` creates isolated fixtures with
current source and receipt times. Test stale or future timestamps with
generous margins and keep freshness checks enabled.

## Evidence limits

Local tests cover simulated broker behavior, client protocols and local
timing. Verify [broker sessions](broker-qualification.md), [client sessions](provider-compatibility.md)
and [installed deployments](production-readiness.md) independently. Record
remote CI results separately from local checks.

## Packaging

```bash
cargo package --locked --list
cargo package --locked
cargo publish --dry-run --locked
```

Inspect the inventory for sensitive material or unintended files. Verify the
archive's public SDK, state commands and installed CLI outside the checkout.
The dry run checks release preparation without publishing.
