# Changelog

All notable changes to `ibkr-agent-gateway` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.0] - 2026-12-29

Before upgrading from v0.6.0, [back up the database and review the new defaults](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/getting-started-local.md#upgrading-from-v060).
Rust callers reading stored previews must handle an optional cost estimate.

### Added

- Retire an independently verified unapplied live operation with
  [`state resolve-live`](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/live-runbook.md#resolve-an-uncertain-write).
  Monitor [recent audit links](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/audit-log.md#review-and-export) with
  `audit tail --recent-only`. Default verification still covers the full log.
- Preview trailing percentages and GTC orders from the CLI and MCP.
  Trailing previews report an unknown cost. SDK callers can use
  `create_order_preview_with_optional_cost`.
- Add 17 [MCP analytics tools](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/agent-analytics.md) for portfolio
  performance and risk, positions and scenarios, cash and transactions,
  market observations, preview impact and order reconciliation.
- Generate private gateway configurations and MCP client entries with
  `ibkr-agent init`. Diagnose the active profile with `ibkr-agent doctor`.
  Local CLI and stdio demos include sample data in the executable.
- Select read-only, research, paper or live presets. Local fake paper profiles
  offer explicit preview simulation without broker submission.
- Support private key files for audit, state maintenance and OAuth token
  correlation. Configure a trusted loopback CA with `broker.local_ca_file`.

### Changed

- Store unconfigured demo state in `~/.ibkr-agent-demo/audit.sqlite3`.
  Earlier shared temporary databases are left untouched. Configured profiles
  keep their existing storage paths and keys.
- Reorganize the [guides](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/README.md) around installation, MCP tool
  availability, trading, operations and [troubleshooting](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.7.0/docs/troubleshooting.md).
- Research, paper and live presets now include option reads and the new
  `ibkr:transactions:read` scope. Explicit scope lists retain their grants.
  Discovery filters unsupported backend capabilities and inactive policies.
- Stdio without `--config` now grants portfolio reads only. Pass a profile or
  an explicit scope list for additional capabilities. Existing explicit scope
  lists remain supported.
- MCP discovery describes effects, filters unavailable simulated paper
  brackets and reports visible tool names. Invalid arguments and execution
  failures provide redacted recovery guidance.
- MCP transport inspection skips order recovery. Outside the fake backend,
  paper and live writes now default to `refusing`. Receipts record simulation
  and broker dispatch. Older receipts can have unknown provenance.
- Legacy sidecar commands identify simulations. Use `sidecar revoke` for a
  durable revocation. Empty polls and successful renewals skip audit writes.
- SQLite preview reads now return a nullable `estimated_cost`. Update SDK
  callers to handle `None` and recreate older trailing previews.

### Security

- Bind contract resolution to the requested instrument, enforce cumulative
  bracket limits and prevent reuse of an approval under another request key.
- Reject partial HTTP responses from broker, relay, probe and key discovery
  endpoints. Redact credentials embedded in JSON keys and relay diagnostics.
- Enforce analytics scopes at the HTTP boundary and reject malformed OAuth
  scope separators and conflicting key sources.
- Reject nonbinding limits on stop and trailing stop orders. Keep cancelled
  tickets unavailable for modification even after a late broker response.
- Refresh cached signing keys on an unknown key ID with a bounded retry
  interval. Avoid logging broker values in JSON decoding errors.
- Portfolio snapshots omit position reads without `ibkr:positions:read`.
  Benchmarks and order impact require market data permission.
- Check order and approval deadlines after asynchronous preparation. Live
  submissions and modifications require the configured risk policy. Each
  bracket leg must match the complete order stored with its approved preview.
- Reject expired JWTs at the exact cutoff, unsupported critical JOSE headers,
  ambiguous authorization headers and unknown remote scopes. Malformed
  credentials count toward the HTTP authorization quota.
- Apply consistent credential checks to audit exports, replay, diagnostics
  and sidecar requests. Omit raw storage errors, idempotency keys and
  configuration values from error diagnostics.

### Fixed

- Preserve completed receipts and newer reconciliation state on late replies.
  Require three distinct broker IDs for a complete bracket. Keep ambiguous
  groups reserved when only one leg can be matched.
- Reject contradictory order acknowledgements and incomplete execution
  records. Preserve `ApiCancelled` as a terminal status.
- Report CLI output failures without retrying a possibly completed command.
  Require an existing persistent binding for sidecar revocation.
- Keep separately authorized cancellations available during uncertain live
  writes. Distinguish connection failures before dispatch from ambiguous
  outcomes and recover session exposure from matching approved previews.
- Use Web API stop and trailing fields for order estimates, placement and
  modification. Distinguish failed broker reads from missing order matches.
- Drive stdio maintenance during requests to avoid SQLite starvation.
  Include the previous benchmark close, retry incomplete quote preflight
  once and apply the freshness policy to individual option Greeks.
- Resolve paper or live account mode for CLI and MCP previews, including
  bracket orders. Verify the saved mode for estimates, approvals and order
  execution. Recreate older previews that lack an account mode.
- The in-memory SDK idempotency store retains unresolved writes and protects
  receipts from eviction until their lifetime expires. Receipt retention starts
  at completion. New writes fail when all slots are protected.
- Record early CLI command failures after runtime initialization. CLI and MCP
  audit events distinguish policy refusals from execution failures.
- Accept IPv6 loopback addresses in sidecar URL validation.

## [0.6.0] - 2026-12-29

### Breaking changes and upgrade steps

- **SQLite state.** Back up the database before upgrading and stop older
  writers. The schema migration takes a writer lock. Initial recovery imports
  identifiable live receipts and removes paper-only tracking entries. Review
  ambiguous historical orders manually. Allow extra time and disk space for
  the first limits query to index retained receipts.
- **Client Portal HTTPS.** Certificate and hostname verification are mandatory
  even on loopback. Remove TLS bypass flags and calls to
  `with_verify_tls(false)`. Set `IBKR_CPAPI_LOCAL_CA_FILE` to a trusted PEM
  bundle for a private loopback CA.
- **Rust SDK.** Custom `LiveOrderWriter::modify_live` implementations must
  accept the approved `ValidatedOrder` and verify the merged ticket before
  transmission. Update `LiveSessionLimit` literals with `reset_daily_utc`.
  Use `false` to retain the existing session across restarts or `true` for
  a daily reset at midnight UTC.
- **Live orders.** Configure a complete `live_trading.limit_policy` with a
  `policy_id` matching `live_trading.risk_policy_id`. Live approvals require
  an explicit purpose. Legacy and MCP-created approvals remain paper-only.
- **Kill switch.** Replace the order-level `--open-kill-switch` flag with
  `kill-switch open --reason ...` after operator review. The `status`, `open`
  and `close` commands share durable state with running servers. Closing the
  switch leaves in-flight requests and existing broker orders in place.
- **MCP clients.** Read tool results from `structuredContent.data`. The
  response envelope is always an object matching the advertised output schema.

### Added

- Offline `state backup` and `state restore` commands and public Rust audit
  APIs for complete workflow snapshots. Backups authenticate the data without
  encrypting it. Restoring closes the live kill switch and blocks new paper
  and live writes. Restored state remains available for reconciliation.
- A read-only sidecar relay and outbound daemon with 28 typed operations,
  bounded queues, session renewal, reconnect and persistent revocation.
  Use standalone settings for `sidecar serve`, `sidecar run` and
  `sidecar revoke`. Broker login stays local.
- The `sidecar_relay` backend and `GatewayConfig::sidecar_relay(url)` use
  `IBKR_RELAY_GATEWAY_TOKEN`. Relay connections require HTTPS except for
  HTTP tests on literal loopback addresses.
- Continue YAML and JSON profiles, a Cursor OAuth template and an optional
  `compat-probe` command for health-only HTTPS and OAuth checks.

### Changed

- Select the CLI or MCP paper writer with `--paper-broker`. Client Portal
  paper writes require the matching backend, `paper_trading.enabled` and an
  explicit account allowlist.
- CLI and MCP reads apply the configured `market_data` policy to source
  timestamps. Live execution checks quote age, contract, live status and
  price consistency independently.
- Contract lookups have concurrency and time limits. Polling reuses account
  snapshots within each pass. Audit verification reads indexed batches of
  256 events and retains only the requested tail.
- SQLite connections use WAL and FULL synchronization for persistent state.
  Workflow and audit transactions keep their reserved connections. Failed
  order completions wait for rollback before returning.
- Publishing requires successful Rust, security, documentation and packaged
  SDK/CLI checks. CI tests the archive on Linux and Windows and enforces
  at least 90% global workspace line coverage.

### Fixed

- Reserve one-use approvals before broker calls, replay completed receipts
  without duplicate writes and preserve uncertain outcomes across restarts.
  Live execution is serialized per account and rechecks durable limits.
- Bind live submissions to the approved preview and requested account.
  Reject mismatched receipts, contradictory acknowledgements, ambiguous
  single-order targets and unsupported broker-side bracket orders. Broker
  warnings require explicit review.
- Preserve full Client Portal modification tickets, client IDs and terminal
  reconciliation decisions across restarts. Paper cancellations stay pending
  until a terminal status is known. Cancellation receipts consume no live
  submission budget.
- Reject invalid prices and trailing offsets, currency mismatches, decimal
  overflow and unknown exposure. Apply asset-class, currency and exchange
  filters before resolving a unique contract.
- Normalize Client Portal session, portfolio, contract, market, order and
  trade responses. Unsupported contextual reads fail before network access.
- Validate MCP arguments against tool schemas and distinguish tool refusals
  from protocol errors. Both HTTP and stdio negotiate protocol versions,
  bound input sizes and run broker keepalive and reconciliation.
- Cursor and Continue stdio profiles pass `--config` and the audit secret
  explicitly. OAuth discovery advertises issuer identifiers and absolute,
  path-aware metadata URLs. Bearer parsing accepts case-insensitive schemes
  and multiple spaces.

### Security

- Require HTTPS for OAuth key discovery and deployment probes. Reject missing
  or malformed bearer credentials before fetching keys. Client Portal
  refuses redirects and requires HTTPS outside loopback.
- Limit HTTP requests by peer and authenticated principal. Redact credential
  aliases and nested secrets in CLI and MCP output. Token correlation keys
  require at least 32 bytes.
- Record a durable audit event before MCP tool execution and retain principal,
  request, session, scope and input/output fingerprints.
- Update dependencies including SQLx 0.9.1, bundled SQLite, JSON parsing and
  URL handling.

### Validation scope

- Automated checks cover concurrent CLI processes, restart and recovery with
  mock Client Portal servers, and stdio and HTTP contracts with the official
  Rust MCP SDK. Authenticated IBKR sessions, external provider sessions and
  target deployments still require separate qualification.

## [0.5.2] - 2026-05-26

### Fixed

- Enforced localhost-only validation for `verify_tls=false` at the Client Portal HTTP client boundary, including public `GatewayConfig` usage.
- Restricted the CI workflow `GITHUB_TOKEN` permissions to `contents: read`,
  closing CodeQL `actions/missing-workflow-permissions` alerts for the Rust
  checks and package dry-run jobs.

## [0.5.1] - 2026-05-21

### Added

- Added the GitHub release workflow for tag-driven crates.io publishing,
  CHANGELOG-based GitHub Release notes, and tag-on-master verification.
- Added CODEOWNERS, pull request and issue templates, a contribution guide, and
  a security policy for the public repository launch.

### Documentation

- Added public-facing README badges for crates.io, docs.rs, CI, and license.

## [0.5.0] - 2026-05-19

### Added

- Added wiremock CPAPI contracts for contextual read endpoints covering options,
  greeks, market depth, scanners, news, fundamentals, market sessions/holidays,
  FX rates, transfer history, and query-value encoding.
- New atomic audit methods `complete_order_workflow` and
  `complete_live_order_workflow` regroup idempotency record completion, live
  reconciliation backlog updates, and approval consumption in a single SQLite
  transaction held on one connection through `Pool::begin_with("BEGIN IMMEDIATE")`.

### Changed

- `ScopeSet::local_with_preview` and `ScopeSet::local_with_paper` now strictly
  enforce the per-tier scope subset (read + preview, and read + preview + paper
  respectively) instead of accepting any local scope. `local_with_live` remains
  the broad-acceptance constructor and is now the explicit constructor used by
  `remote_auth_context_from_input` to preserve the historical remote OAuth scope
  surface.

### Fixed

- Security CI now runs secret regression tests with the internal test-support
  feature enabled, and all integration tests that depend on hidden
  `testing` exports are declared with matching required features.
- Bracket submits now reload a persisted bracket preview record and reject
  approvals mixed from different bracket groups instead of reconstructing an
  arbitrary group at submit time.
- `ibkr_paper_bracket_order_submit` now uses durable SQLite idempotency,
  persists replay payloads, and consumes all three approvals after a successful
  grouped paper submit.
- Invalid MCP modify requests with no bounded changes are rejected before
  writing pending idempotency state, so a reused idempotency key is not poisoned
  by pre-writer validation failures.
- Remote MCP live-tool discovery now treats `ibkr:orders:live:modify` as a live
  tool-enabling scope, and remote authorization preserves valid `x-request-id`
  and `mcp-session-id` correlation headers.
- Paper submit, cancel, and modify lifecycle records now reflect the broker
  receipt instead of hardcoded `Submitted`/`Cancelled`/`Open` values. Paper
  cancel and modify refuse with `BROKER_RESPONSE_INVALID` when the broker does
  not accept and the response is not terminal, and paper submit maps
  `Rejected`/`Refused`/`Inactive` broker statuses to `Refused`.
- Order workflow completion is now atomic: a crash window between a successful
  writer call and approval consumption could previously leave an approval in
  `Approved` status, allowing the same approval to be replayed with a different
  idempotency key. Live submit, live cancel, live modify, paper submit, and
  paper/live bracket submit all migrate to the transactional audit methods.
- Sequential live bracket writer now reports the broker order ids of every
  already-submitted leg in the error message, `user_action`, and `tracing` log
  when a later leg fails, so operators can clean up orphaned parent or
  take-profit legs before retrying.
- Pre-writer `OrderValidationFailed` errors no longer keep the pending
  idempotency record around as `failed_after_writer`; the recovery backlog only
  receives records that actually reached the broker writer.

### Documentation

- Documented that contextual read CPAPI paths are gateway adapter contracts,
  not proof of endpoint availability or naming in the deployed IBKR Client
  Portal Gateway build.
- Documented that live session-notional gates are deterministic limit-price
  exposure counters, so market, stop, and trailing-stop orders without a
  `limit_price` are bounded by the count, quantity, symbol, asset class,
  price-collar, and quote-freshness gates rather than session-notional
  arithmetic.
- `submit_live_group_order` now carries a `# Safety` doc comment that records
  the caller invariants (approved unexpired bracket, trusted live limit policy,
  per-leg contexts) that the MCP handler enforces today.
- `handle_http_mcp_request` is documented as the one-shot entry point that
  rebuilds runtime state per call; long-lived servers should construct
  `HttpMcpRuntime` once and call `handle_http_mcp_request_with_runtime`.

## [0.4.0] - 2026-05-19

### Added

- Expanded the scope-filtered MCP surface to 45 explicit tools, including PnL,
  order history, account metadata, safety visibility, advanced market reads,
  contextual reads, MCP approval creation, order modify, and bracket workflows.
- Added stop, stop-limit, trailing-stop, and market order representations with
  live policy refusing market execution by default.
- Added live bracket MCP handling with per-leg approval loading, live limit
  checks, durable pending idempotency, replay payload persistence, and approval
  consumption after successful submit.
- Added freshness/source metadata to options, greeks, market depth, and scanner
  response models.

### Changed

- `ibkr_live_order_modify` now requires an approved replacement preview through
  `approval_id` and `preview_id`, applies live limits to the approved order, and
  records broker-derived lifecycle status instead of hardcoding the result.
- MCP approval creation now clamps approval TTLs to the same bounded window as
  CLI approval creation and records the caller identity from the active MCP
  runtime context.
- Compatibility discovery with live enabled now includes
  `ibkr_live_bracket_order_submit` consistently with the local registry.

### Fixed

- Rejected ambiguous modify requests that specify stop and trailing auxiliary
  prices together instead of silently overwriting `auxPrice`.
- Bounded Client Portal order-history limits at the backend request model
  boundary, not only in the MCP parser.
- Removed the unimplemented OCA tools from the Spec 009 MCP contract and
  documented OCA as future scope requiring a dedicated writer and tests.

## [0.3.0] - 2026-05-19

### Added

- MCP stdio transport now routes `ibkr_order_preview`,
  `ibkr_paper_order_submit`, `ibkr_paper_order_cancel`,
  `ibkr_live_order_submit`, and `ibkr_live_order_cancel` through the same
  scope-filtered registry and audit path as the read tools, so an MCP client
  can drive the full preview/paper/live workflow without going through the
  CLI.
- Remote MCP HTTP transport now binds a real listener and serves JSON-RPC
  `POST /mcp` plus `GET /.well-known/oauth-protected-resource` with
  OAuth/OIDC bearer validation, JWKS caching, scope-filtered tool discovery,
  and the same handlers as stdio. The previous CLI path only printed a
  configuration description.
- Remote MCP HTTP listener accepts concurrent connections through a
  cooperative `tokio::select!` poll loop with a shared JWKS cache, instead of
  serving one connection at a time.
- New sidecar relay workflow commands: `ibkr-agent sidecar session create`
  and `ibkr-agent sidecar relay accept` validate relay session creation and
  sanitize forwarded payloads before they reach the local Client Portal
  Gateway.
- CLI YAML config now loads the sidecar relay configuration block
  (`sidecar.enabled`, `sidecar.remote_relay_url`,
  `sidecar.local_client_portal_base_url`,
  `sidecar.heartbeat_interval_seconds`,
  `sidecar.heartbeat_timeout_seconds`) and the matching
  `safety.sidecar_enabled` independent safety flag, and validates them at
  startup with the same fail-closed rules as the SDK
  `GatewayConfiguration`.
- Remote MCP rate limiting is now operator-configurable through
  `remote_mcp.rate_limit_max_requests` and
  `remote_mcp.rate_limit_window_seconds` in CLI YAML and
  `RemoteMcpConfig`.

### Changed

- `ValidatedOrder` now carries the resolved `symbol` and `asset_class` from
  the persisted preview so live policy `allowed_symbols`,
  `allowed_asset_classes`, and session-notional checks evaluate the actual
  previewed instrument instead of hardcoded values.
- `build_validated_order` now accepts a `&ContractCandidate` instead of just
  a `ContractId` so symbol and asset-class metadata stay attached to the
  validated order.
- Live submit session notional is now derived from completed live
  idempotency records in the durable audit store, joined per session
  currency, instead of being seeded to zero by the caller.
- Pending writer cleanup logic (`handle_pending_order_error` and
  `is_writer_boundary_error`) is now centralized in
  `internal::orders::pending` and shared by every CLI and MCP write path.

### Fixed

- MCP live submit and cancel no longer write a second redundant audit event
  on top of the registry-level audit, so each live tool call appends exactly
  one MCP tool event.

### Security

- Remote MCP HTTP serving now enforces a configurable
  `remote_mcp.max_connections` cap and returns `503` when the active
  connection limit is reached.
- Remote MCP limit fields validate fail-closed and keep serde defaults for
  older direct `RemoteMcpConfig` payloads.

## [0.2.0] - 2026-05-18

### Breaking Changes

- `ValidatedOrder` now carries the source `preview_id`; approvals must be
  created for an existing persisted preview with
  `ibkr-agent approvals create --preview-id <preview_id>`.
- Paper and live submit results now include the consumed approval record so
  callers can persist one-time approval consumption after successful submit.
- `submit_paper_order` and `cancel_paper_order` are now async and require a
  `PaperOrderWriter` implementation, matching the live writer boundary.

### Security

- Paper and live submit gates now verify `approval.preview_id` against the
  submitted order's source preview and refuse mismatches with
  `APPROVAL_PREVIEW_MISMATCH`.
- Successful paper and live submits mark approvals as consumed; later submit
  attempts with a fresh idempotency key are refused with `APPROVAL_CONSUMED`.
- CLI live submit/cancel now reuse the validated runtime
  `live_trading.allowed_accounts` and `live_trading.risk_policy_id` instead of
  deriving a live allowlist from the command target account.
- CLI audit commands now require `ibkr:audit:read` and append redacted audit
  events for tail/export/verify actions.
- CLI config loading now enforces the localhost-only TLS bypass rule before
  constructing Client Portal Gateway clients.
- Live cancel now preserves broker lifecycle state instead of forcing every
  accepted cancel response to `cancelled`; pending cancels remain in the live
  reconciliation backlog until a terminal status is observed.
- CLI config loading now validates live audit retention when live trading is
  enabled and rejects unknown YAML fields instead of silently ignoring them.

### Added

- `PaperOrderWriter` with local-candidate, refusing, and Client Portal Gateway
  implementations for end-to-end paper submit/cancel validation.
- Write-ahead idempotency records for order writer calls, including
  `pending_writer` and `failed_after_writer` states so a retry cannot silently
  re-call the broker after a crash window.
- Startup recovery scans pending order idempotency records and completes them
  from broker order status when the IBKR `cOID`/idempotency key can be found.
- Live submit now resolves hard-limit policies from a server-side
  `LivePolicyRegistry` instead of accepting caller-supplied policy objects.
- Live risk policies can enforce a market price collar and maximum quote age,
  refusing missing, stale, or out-of-band market snapshots before submit.
- Explicit live MCP handlers can submit or cancel live orders using only
  server-side approval, preview, policy, writer, and audit state.
- Live submits now enter a SQLite reconciliation backlog, and a one-shot live
  reconciler polls broker order status, records lifecycle transitions, and
  removes terminal orders from the backlog.
- `ibkr-agent audit verify` now scans the full audit HMAC chain and reports the
  first broken sequence for monitoring pipelines.
- The CLI live smoke commands now support
  `--live-broker {local-candidate|client-portal|refusing}`.
- Live submit rate counters for CLI and MCP are derived from durable audit
  workflow state before risk gates run, so caller-supplied counters cannot
  bypass frequency/session limits.
- CLI config loading now accepts complete `remote_mcp` configuration, including
  `token_id_hmac_secret_env`, so the HTTP MCP describe path uses the same
  validated runtime config as the gateway.

### Fixed

- Client Portal live cancel no longer treats active `Submitted` /
  `PreSubmitted` statuses as accepted cancellation states.
- Client Portal reply-chain confirmation now honors the configured
  `max_reply_rounds` exactly instead of allowing one extra confirmation.
- MCP live submit/cancel handlers now rely on durable SQLite order idempotency
  instead of constructing a per-call in-memory idempotency store.
- `LiveTradingGate::risk_policy_pass` now reflects the actual risk decision
  while preserving the specific `LIVE_LIMIT_REFUSED` error for risk refusals.
- Paper and live submit now mark approvals as consumed after the writer call
  succeeds.
- Backend order-status lookup naming now reflects that Client Portal recovery
  accepts either a broker order id or an idempotency/client order id.

## [0.1.0] - 2026-05-17

Initial public release.

### Added

- Single-crate Rust workspace exposing two entrypoints:
  - `ibkr-agent` — operator/developer CLI.
  - `ibkr_agent_gateway` — embeddable Rust library facade.
- Read-only broker integrations against the Interactive Brokers Client Portal
  Gateway: session status, accounts, portfolio, positions, contracts,
  market data snapshots, read-only orders, executions.
- Offline fake backend with fixtures under `tests/fixtures/cpapi` for fast
  development and deterministic CI.
- Local MCP stdio server with read-only tool discovery, scope-filtered tool
  catalog, and per-call audit.
- Remote MCP HTTP authorization primitives: OAuth/OIDC validation with
  RS256 JWKS, protected-resource metadata, generic auth denials, rate
  limiting.
- Order preview with deterministic risk checks and canonical fingerprints.
- Paper submit/cancel lifecycle with persisted approvals and idempotency
  keys.
- Live submit/cancel gates with allowlists, scopes, approval, risk policies,
  kill switch, audit-availability, and paper-to-live migration checklist.
- Live order writer trait with a Client Portal Gateway implementation, so
  live submit and cancel return broker-generated order ids when wired
  against a real Client Portal Gateway.
- Redacted audit storage (SQLite) with tail, export, and replay paths;
  HMAC-based account/audit correlation.
- Provider compatibility helpers for OpenAI, Anthropic, and generic MCP
  clients (read-only).
- Sidecar relay primitives: identity, pairing, heartbeat, and session
  binding.

### Security

- Workspace lints set `unsafe_code = forbid` and treat
  `clippy::unwrap_used`, `clippy::expect_used`, `clippy::panic`,
  `clippy::todo`, and `clippy::dbg_macro` as `deny`.
- Broker credentials, cookies, bearer tokens, raw headers, and local session
  material are never returned to agents, CLI output, logs, fixtures, or
  audit payloads.
- Bundled `cargo audit` run against the released `Cargo.lock`: no known
  advisories across all transitive dependencies.

### Documentation

- Developer guide, production readiness checklist, public API reference,
  MCP local and remote OAuth guides, audit log and retention, order preview,
  paper and live runbooks, sidecar relay, and testing guide all shipped in
  `docs/`.

### Known Limitations

- The bundled live writer talks to the Client Portal Gateway's order
  endpoints. Consumers deploying live trading must validate the writer
  against their own paper environment before enabling live trading in
  production. The kill switch, allowlists, and migration checklist remain
  the operator's primary line of defense.
- The `unstable-internal-test-support` Cargo feature exposes internal
  test helpers. It is explicitly unstable and not part of the SDK's
  public API surface.

[Unreleased]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.5.2...v0.6.0
[0.5.2]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mth-bou/ibkr-agent-gateway/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mth-bou/ibkr-agent-gateway/releases/tag/v0.1.0
