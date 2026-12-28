# Testing

Automated checks exercise the single Rust package, local fake fixtures, mock
broker HTTP servers, SQLite workflows, MCP transports and provider snapshots.
They do not log into IBKR, send real orders or authenticate external providers.

## Required Local Gates

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --workspace
cargo test --workspace --features unstable-internal-test-support
mkdir -p target/coverage
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --lcov --output-path target/coverage/lcov.info --fail-under-lines 90
cargo doc --workspace --no-deps
mdbook build
cargo audit --deny warnings
```

The default suite covers the supported public facade and CLI. Most internal
integration tests require `unstable-internal-test-support`; running only
`cargo test` omits them. The feature exposes unstable implementation modules for
testing and is not a stable downstream API. CI configuration lives in
`.github/workflows/`; a local pass does not prove the remote workflow ran.

## Global Line Coverage

Install `cargo-llvm-cov` 0.9.1 and the pinned toolchain's `llvm-tools-preview`
component before running the coverage command above. CI has a dedicated coverage
job that enforces at least 90% line coverage and uploads LCOV and HTML reports.
Install the tools with:

```bash
rustup component add llvm-tools-preview --toolchain 1.94.1
cargo install cargo-llvm-cov --version 0.9.1 --locked
```

The command measures workspace source with `unstable-internal-test-support`; do
not improve the percentage by excluding source paths or shrinking the measured
surface. Run networking tests in an environment that permits loopback listeners.

To inspect the same completed instrumentation run without rerunning tests:

```bash
cargo llvm-cov report --html --output-dir target/coverage/html
cargo llvm-cov report --json --output-path target/coverage/coverage.json
```

The 2026-10-23 (Europe/Paris) local refresh measured 19,641 of 21,361 source lines
covered (**91.95%**), with 522 instrumented tests and none ignored. The commands,
toolchain and evidence limits are recorded in
the source checkout's `specs/014-package-operations/validation.md`.
A local measured threshold is separate from a remotely executed CI job and
from broker or deployment qualification.

## Contracts and Regressions

- CPAPI wiremock and mapper tests check documented request methods, paths,
  account scoping, query fields, payloads and response normalization. They
  cover real wire formats for session/portfolio/contracts/market/orders/trades
  and supported contextual reads. CLI/stdio process tests exercise a full paper
  cycle with stateful mock CPAPI, durable replay and uncertain-outcome recovery.
  A served stdio test also verifies real paper bracket refusal is
  checked before any network request. Unsupported contextual operations are tested
  for refusal before any network call.
- MCP schemas are validated with a JSON Schema validator against accepted and
  refused arguments. Schema snapshots alone cannot prove validity.
- Workflow tests check completed receipt replay, conflicting keys, pending
  outcomes, approval consumption, atomic reservation under concurrent calls,
  and durable SQLite completion/recovery behavior. Live account reservations
  refresh durable counters before risk evaluation and keep paper history
  separate from live budgets.
- Financial regressions check positive prices, trailing bounds, currency
  agreement, exposure availability and decimal overflow.
- Live quote regressions compare timestamps against current time and check
  contract, status, currency and coherent positive bid/ask/last prices.
- CLI/MCP output and audit tests check structured secret redaction and scope
  denials. Audit provenance and transport runtime behavior have dedicated
  tests at their responsible boundaries.
- Sidecar server unit tests cover role binding, monotonic expiry/renewal, stale
  replies, replacement/revocation, HTTP admission and bounded queues.
  `tests/integration_sidecar_network.rs` exercises all 28 typed reads over real
  local HTTP, served MCP stdio, missing manual login, renewal/reconnect and
  persisted revocation. It launches real `sidecar serve` / `sidecar run`
  processes against mock CPAPI, restarts the relay and checks SIGTERM shutdown.
- Audit failure tests inject SQLite corruption and write faults to verify
  fail-closed decoding and transactional rollback. Order tests cover CLI/MCP
  refusals, paper replay and independent live modify/cancel gates. Account
  binding and foreign broker-status regressions protect submit/reconciliation.
- `tests/contract_official_mcp_client.rs` and the private HTTP SDK contract run
  the official Rust MCP client against real stdio/TCP transports. They check
  initialization, scope discovery/denial, RS256 and schema-conformant results.
  `contract_client_profiles` executes the actual shipped config arguments with
  mock CPAPI. Neither launches an external provider or IDE application.
- `compat-probe` tests check trusted discovery before credentials, invalid
  signatures, health-only access, size bounds and safe failure/reporting. The
  optional deployment command requires HTTPS; mocks never qualify deployment.
- Complete-state backup contracts check authenticated payloads, wrong keys,
  tampering, private files, no overwrite, offline CLI use and quarantined restore.
  `integration_state_restore` exercises retained reservations/tickets, 600-event
  audit verification and eight independent CLI processes sharing one approval.
- `tests/contract_active_documentation.rs` checks local links in active guides
  and roadmap artifacts.

Run targeted security regressions with:

```bash
cargo test --workspace --features unstable-internal-test-support secret
cargo test --features unstable-internal-test-support --test integration_financial_validation
cargo test --features unstable-internal-test-support --test integration_live_quote_integrity
cargo test --features unstable-internal-test-support --test integration_sidecar_network
cargo test --features unstable-internal-test-support --test coverage_audit --test coverage_orders
```

## Fixtures and Timing

Fixtures under `tests/fixtures/cpapi/` exercise both accepted and refused domain
scenarios. Fixture support is broader than the real CPAPI adapter; it is not an
endpoint availability claim. Never copy broker credentials, cookies, tokens,
raw authorization headers or local secret paths into fixtures.

Static quote fixtures have historical timestamps. A live workflow test needing
a current quote must create an isolated fixture with fresh source/receive
timestamps, as `tests/common/live.rs::fresh_live_fixtures` does. Stale/future
quote regressions deliberately alter timestamps with generous margins. Do not
disable or weaken freshness guards to keep an old fixture passing.

## Evidence Limits

Provider snapshots test generated local contracts, not live provider clients.
Sidecar network tests run real local relay/daemon processes with mock or fake
broker data; they do not qualify a deployed tunnel or authenticated IBKR. Performance tests bound local fake backend/audit/auth/risk
operations; they exclude real broker latency and production traffic.

Authenticated IBKR paper qualification, external OAuth/provider sessions,
restart/incident drills and deployed concurrency/load remain separate acceptance
work in [production readiness](production-readiness.md). Dependency audit
results depend on the advisory database at execution time; rerun before release.

## Packaging

```bash
cargo package --allow-dirty --no-verify --list
cargo publish --dry-run --locked
```

Inspect the package inventory for private configs, agent directories, secret
material or unintended artifacts. A successful local package build does not
publish a crate or verify an installed production artifact.
