# Tasks: Correctness and Readiness

**Updated**: 2026-10-22
**Scope**: [spec.md](spec.md) | **Verification**: [plan.md](plan.md)

Checkmarks identify committed local fixes with automated regression coverage.
They are not broker/deployment qualification. Keep one commit per problem.

## Committed Corrections

- [X] C001 Replay SDK writer receipts without repeating submit/cancel/modify calls in `src/internal/orders/`; regression tests in `tests/integration_live_idempotency.rs` and `tests/replay_paper_idempotency.rs`. Commit `6823131`.
- [X] C002 Reserve one-use approvals before broker execution in `src/internal/audit/sqlite.rs` and MCP handlers; concurrent submission coverage in `tests/integration_mcp_live_submit.rs` and SQLite tests. Commit `97fdce4`.
- [X] C003 Normalize real session, accounts, portfolio and positions wire contracts in `src/internal/cpapi/` and backend adapters; wiremock/unit regressions. Commit `ac715cd`.
- [X] C004 Normalize real contract and market responses, timestamps and historical bars in `src/internal/cpapi/`; request/mapper regressions. Commit `bfbf4cc`.
- [X] C005 Scope and normalize order/trade reads and order status in `src/internal/cpapi/`; cross-account and wire-format regressions. Commit `c459141`.
- [X] C006 Publish valid MCP argument schemas in `src/internal/mcp/`; validator acceptance/refusal regressions in `tests/contract_mcp_schemas.rs`. Commit `5f3b4cc`.
- [X] C007 Redact sensitive values at CLI/MCP output boundaries and test nested data in `tests/integration_mcp_redaction.rs`. Commit `6cce3d2`.
- [X] C008 Refuse invalid prices, trailing percentages, currency mismatches, unknown capped exposure and decimal overflow; expose unevaluated preview controls in `src/internal/risk/` and `src/internal/orders/preview.rs`. Nine regressions in `tests/integration_financial_validation.rs`. Commit `ca7c594`.
- [X] C009 Check actual quote timestamp age, contract, status, currencies and bid/ask integrity in `src/internal/risk/live_limits.rs`; nine regressions in `tests/integration_live_quote_integrity.rs`; fresh bracket fixtures and capped-stop refusal. Commit `2f7a580`.
- [X] C010 Replace invented contextual CPAPI endpoints with supported mappings or explicit pre-network refusals in `src/internal/cpapi/client.rs`; contracts in `tests/contract_cpapi_contextual_reads.rs`. Commit `bd61c5f`.
- [X] C011 Refresh dependencies in `Cargo.lock` and resolve the reviewed RustSec findings; `cargo audit --deny warnings` is the security acceptance check. Commit `120fd44`.

## Runtime Corrections and Final Acceptance

- [X] C012 Propagate authenticated principal, request/session correlation, scopes and input/output fingerprints to MCP audit, and persist a start event before execution in `src/cli/commands/mcp.rs`; identity/audit failure regressions. Commit `8983e0f`.
- [X] C013 Bound and isolate HTTP connection errors/timeouts, reject ambiguous framing, and run keepalive/reconciliation on both MCP transports in `src/cli/commands/mcp.rs`; parser/runtime regression tests. Commits `9845a55` and `d45de8a`.
- [X] C014 Load explicit matching live policy from `live_trading.limit_policy`, refuse missing/invalid policies and stop synthesizing symbol/quantity/notional limits in `src/cli/`; configuration regressions. Commit `6231f8b`.
- [X] C015 Persist the operator kill switch, expose scoped `kill-switch status|open|close` CLI commands and read shared state on live CLI/MCP calls; SQLite/CLI tests. Commit `5e08e33`.
- [X] C018 Validate MCP arguments against the advertised schema before execution, including nested/unknown properties in `src/internal/mcp/` and CLI transport tests. Commit `44ce369`.
- [X] C019 Retain ambiguous writes and approval reservations during recovery unless exact account and client-order-id evidence proves completion in `src/internal/orders/recovery.rs`; positive/missing/mismatched evidence tests. Commit `7ac8919`.
- [X] C020 Configure the real paper writer through `--paper-broker` and explicit `paper_trading.enabled/allowed_accounts` deployment gates in `src/cli/`; writer/gate regressions in `tests/contract_cpapi_paper_writer.rs` and `tests/integration_cli_workflow_state.rs`. Commit `d96a20d`. Served transport wiring is tracked separately below.
- [X] C021 Require broker-linked bracket capability before sequential group submission in `src/internal/orders/group_writer.rs`; real CPAPI grouped calls refuse, local-candidate simulation remains. Commit `1b6c49c`.
- [X] C022 Apply configured `market_data` policy through the common CLI/MCP backend wrapper, recompute source age, label/warn or refuse stale results, and preserve stricter live guards; policy/CLI regressions in `tests/contract_market_data_policy.rs`. Commit `a649416`.
- [X] C023 Bound stdio frames and negotiate supported MCP protocol versions in `src/internal/mcp/` and `src/cli/commands/mcp.rs`; framing/handshake regressions. Commit `e561c5b`.
- [X] C024 Reserve live account execution before refreshing durable risk counters, keep paper/live budgets separate and refuse historical notional overflow in `src/internal/audit/sqlite.rs`; concurrent budget and SQLite regressions. Commit `c35170f`.
- [X] C025 Wire selected paper writer/policy through the served MCP runtime; verify a single mock DELETE from real stdio dispatch and pre-network real paper bracket refusal in `tests/integration_cli_workflow_state.rs`. Commit `f8cad7c`.
- [X] C026 Return object-shaped MCP `structuredContent: {data: value}` matching advertised output schemas for objects and collections; validator/transport regressions in `tests/contract_mcp_schemas.rs`. Commit `7e07dbb`.
- [X] C027 Refuse the deprecated order-command `--open-kill-switch` flag with a migration action and keep describe-only startup from opening the durable gate; CLI/parser/startup tests. Commits `ac1a2d4` and `5e08e33`.
- [X] C028 Return valid business/broker execution failures as MCP error results while keeping malformed arguments, scope denials and audit failures distinct; served regression tests in `src/cli/commands/mcp.rs`. Commit `9d114fd`.
- [X] C029 Preserve terminal broker outcomes for live submit/modify instead of forcing submitted/open lifecycle states in `src/internal/orders/`; regression receipts in `tests/integration_live_idempotency.rs`. Commit `4236851`.
- [X] C030 Redact credential-name aliases such as `X-Api-Key`, `privateKey` and `clientSecret` through real output boundaries; unit and CLI/stdio regressions. Commit `89bb2d4`.
- [X] C031 Apply CLI asset-class, currency and exchange filters before unique contract resolution, refuse mismatches and validate filter values; regressions in `tests/integration_cli_contract_filters.rs`. Commit `2a6df6e`.
- [X] C032 Refuse capped live sessions when recovered/historical exposure is unknown, negative, mismatched or cannot be summed safely; missing-evidence/recovery budget tests in `tests/integration_audit_sqlite.rs`. Commit `0d7eae3`.
- [X] C016 Reconcile active roadmap, `AGENTS.md`, changelog, SDK/developer/operator guides, example configuration and docs links with the committed implementation. Two automated link tests, targeted Clippy and mdBook build pass; full-check evidence is tracked in C017.
- [X] C017 Run the full checks in `plan.md` and inspect package contents: 360 internal-feature tests and 143 default tests pass, zero ignored; format, all-target Clippy, rustdoc, mdBook and dependency audit pass; 339 package entries inspected. Exact environment and evidence boundaries are in [validation.md](validation.md). Archive compilation, publication, deployment and real broker qualification are separate steps.

## Operational Follow-up

The remaining broker, provider, sidecar and target-deployment gates are in
[the global roadmap](../000-project-roadmap/tasks.md). Leave those tasks open
until their actual runtime evidence exists.
