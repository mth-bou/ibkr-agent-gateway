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
cargo doc --workspace --no-deps
mdbook build
cargo audit --deny warnings
```

The default suite covers the supported public facade and CLI. Most internal
integration tests require `unstable-internal-test-support`; running only
`cargo test` omits them. The feature exposes unstable implementation modules for
testing and is not a stable downstream API. CI configuration lives in
`.github/workflows/`; a local pass does not prove the remote workflow ran.

## Contracts and Regressions

- CPAPI wiremock and mapper tests check documented request methods, paths,
  account scoping, query fields, payloads and response normalization. They
  cover real wire formats for session/portfolio/contracts/market/orders/trades
  and supported contextual reads. A served stdio paper test verifies the selected
  real adapter sends a single mock DELETE, and real paper bracket refusal is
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
- `tests/contract_active_documentation.rs` checks local links in active guides
  and roadmap artifacts.

Run targeted security regressions with:

```bash
cargo test --workspace --features unstable-internal-test-support secret
cargo test --features unstable-internal-test-support --test integration_financial_validation
cargo test --features unstable-internal-test-support --test integration_live_quote_integrity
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
Sidecar tests exercise pairing/heartbeat/relay safety primitives, not a running
remote tunnel. Performance tests bound local fake backend/audit/auth/risk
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
