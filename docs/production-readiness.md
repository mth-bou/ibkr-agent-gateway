# Production Readiness

The current repository provides local implementations and automated tests.
It is not a certification of an authenticated IBKR account, deployed OAuth
server, external provider integration or production operation. Validate those
layers independently before enabling broker writes.

## Current Capability and Evidence

| Area | Implemented locally | Still requires independent evidence |
|------|---------------------|-------------------------------------|
| Rust SDK | `Gateway` session status, keepalive, accounts, contract search; lower-level facade modules | Application integration and durable coordination for direct service embedding |
| CLI/MCP | Broader reads, previews, approvals, order services and scope-filtered schemas | Actual broker entitlements and client/transport interoperability |
| Broker reads | Documented CPAPI request/response adapters and fake fixtures | Authenticated gateway reads using the exact deployed IBKR version |
| Order writers | Local-candidate simulation, refusing writers and Client Portal adapters | Successful paper submit/status/modify/cancel and failure/restart scenarios |
| Live gates | Explicit config, scopes, allowlist, approval, idempotency, limits and audit | Operator qualification, current broker state and emergency procedure |
| Sidecar | Authenticated read-only relay/daemon, renewal/reconnect, durable revocation; local network and CLI process tests with mock CPAPI | Target-host TLS/proxy, deployment/restart/restore/load and authenticated IBKR qualification |
| Providers | Local schemas/scenarios/snapshots and sample client configs | Actual OpenAI/Anthropic/Cursor/Continue sessions |
| Operations | Durable SQLite workflow state, authenticated full-state backups, quarantined restore, audit verification/export and runbooks | Target-host storage, export/restore, deployment/load and incident drills |

A tool schema or fake fixture does not establish a real broker capability.
A green mock HTTP contract verifies our adapter expectations, not the availability
of an endpoint or entitlement on a user's gateway.

## Local Acceptance Before Deployment

Package durability, full-state backup/restore and standalone installation
checks are described in [package operations](package-operations.md).
Installation qualification is separate and applies only to selected modes;
SDK/local use requires no hosted OAuth service.

Run the checks in [testing.md](testing.md), inspect the package inventory and
record the exact Git revision and artifact used. Keep default tests, internal
feature tests, dependency audit and docs checks distinct. Verify remote CI and
the installed artifact separately; local results do not substitute for them.

Configure a persistent SQLite database and stable deployment HMAC keys. Verify
writes, tail/export and `ibkr-agent audit verify` against that database. Retain
backups and practice restore. A configured retention floor does not create an
external archive or an export schedule.

| Secret | Purpose |
|--------|---------|
| `IBKR_AUDIT_HMAC_SECRET` | Stable HMAC key for account and audit correlation |
| `IBKR_REMOTE_TOKEN_HMAC_SECRET` | HMAC key for remote token-id correlation |

Use deployment-specific secrets of at least 32 random bytes. Rotation changes
correlation and needs an explicit retention/migration plan. Broker cookies,
credentials and tokens stay in the broker environment. MCP OAuth tokens never
authenticate to IBKR and must never be forwarded there.

`ibkr-agent health` reports process liveness only. A successful install or
health response does not prove broker login, account visibility or an order
round trip.

## Broker Read Qualification

Use the [broker and paper procedure](broker-qualification.md) to record reads,
paper lifecycle and failure/restart evidence separately.

Run Client Portal Gateway within the intended private/local boundary and log
in manually outside this project. Use explicit CLI YAML configuration for the
real backend. HTTPS always requires certificate verification. Confirm
session required, expired and unavailable failures before treating any read as
reliable. Broker endpoints expecting trading-session initialization must be
qualified with the intended account and entitlements.

| CPAPI area | Adapter behavior |
|------------|------------------|
| Session/tickle, accounts/summary/ledger/positions | Normalizes documented wire fields into domain data |
| Contracts, snapshots and bars | Uses documented broker requests, timestamps and market-data status |
| Orders/status/trades | Normalizes real broker IDs/statuses and scopes results to the requested account |
| Account metadata | Uses documented account discovery information |
| Option greeks | Uses market snapshot fields for a known option contract |
| Grouped quotes, watchlists and option baskets | Uses contract metadata and bounded snapshots. Option baskets require one verified underlying and currency |
| Portfolio reports | Uses PortfolioAnalyst performance and transactions, ledger balances and paged positions |
| Corporate event dates | Requires Wall Street Horizon data |
| Order impact | Estimates broker commission and margin for a stored preview |
| FX rate | Uses the documented exchange-rate endpoint |
| PnL daily/realtime, order history, options-chain discovery, depth, scanner, news, fundamentals, exchange sessions/holidays, transfer history | Explicit unsupported refusal before networking |

The last row is available for demos and hidden from Client Portal discovery.
Verify [analytics](agent-analytics.md) with the intended account, data
subscriptions, date ranges and currencies before relying on broker results.

## Preview and Financial Controls

Previews are local, non-executable estimates. Normal previews do not contain
broker-provided commission or margin estimates. The separate
`ibkr_order_impact` call can request those estimates from Client Portal.
The risk engine refuses
nonpositive prices/quantities, invalid trailing percentages, inconsistent
currencies and unrepresentable decimal arithmetic. Currency mismatch is a
refusal, not permission to compare different currencies numerically.

The standalone preview evaluator has no submission history, quote or approval
context. Configured frequency, freshness and preview-approval fields therefore
produce explicit `ORDER_*_NOT_EVALUATED` warnings. They do not protect execution
on their own. Live services use separate contextual limits.

The optional YAML `market_data` read policy accepts
`max_snapshot_age_seconds`, `allow_delayed`, `stale_policy: warn|refuse` and
`missing_timestamp_policy: refuse`. It is applied through the common CLI/MCP
backend wrapper, recomputes quote age from source timestamps and either labels
stale results with warnings or refuses them. Its permissive read defaults do
not weaken execution guards.

Live quote guards require current live data for the same contract, coherent
positive prices and matching currencies. They evaluate source/receive timestamps
against current time, reject future/inconsistent timestamps and refuse delayed,
stale, crossed or mismatched quotes. A configured price collar retains a
30-second default freshness bound when no separate age value is supplied.

Configured order/session notional caps require a deterministic limit-price
exposure in the policy currency. Stop, market or trailing orders without a
limit price cannot bypass those caps. Missing session exposure also refuses;
it is not treated as zero. A capped session also refuses unknown historical
exposure, including recovery records without a proven notional. Operational session counters must be read from the
trusted durable workflow layer. Live account execution is reserved before
counter refresh and risk evaluation, so concurrent requests cannot both use
the same stale budget. Historical notional summation also refuses overflow;
paper receipts do not count as live execution.

## Paper Qualification

Paper submit requires an enabled paper workflow, an allowlisted paper account,
its explicit scope, an unexpired persisted preview/approval, a unique
idempotency key, audit availability and the intended writer. Cancel/modify have
their own scopes and idempotency checks. See [paper-orders.md](paper-orders.md).

A `local-candidate-*` or `paper-*` simulated receipt is not evidence IBKR
accepted an order. Select `--paper-broker client-portal` on CLI submit/cancel or MCP startup, with
`paper_trading.enabled: true`, an explicit paper account allowlist and the
Client Portal read backend. Then verify
the broker order/status in a real paper session before qualifying live code.
Exercise submit, status, modification, cancellation, rejected replies, auth
expiry, network uncertainty and process restart. The lower-level SDK's
in-memory `IdempotencyStore` alone does not persist across process restarts.

Durable CLI/MCP submission reserves one-use approvals before invoking a writer.
Successful completion records receipt/idempotency and consumes approvals in a
SQLite transaction. Pending or uncertain broker outcomes remain blocked for
reconciliation; a lost HTTP response is not proof that no order was accepted.

## Remote MCP Qualification

HTTP MCP requires both `remote_mcp.enabled` and CLI YAML
`safety.remote_mcp_enabled` (SDK configuration names the latter
`safety.remote_public_mcp_enabled`). Configure an HTTPS issuer/JWKS, accepted
audiences/resource, an explicit allowed scope set, token-id HMAC secret,
rate-limit window/count and connection cap. Validate missing/expired/wrong
issuer/wrong audience/insufficient-scope requests against the actual identity
provider. See [remote-mcp-oauth.md](remote-mcp-oauth.md).

Use TLS termination and target-host connection/rate controls appropriate to the
deployment. Test malformed requests, slow clients, disconnected responses,
reconciliation and shutdown on the installed server. HTTP and stdio servers
run session keepalive (`POST /tickle`) every 60 seconds and live reconciliation
at `live_trading.reconciler_interval_seconds`. A keepalive failure requires
operator attention; it cannot reauthenticate the IBKR session. Local transport tests are
not proof of internet-facing load capacity or multi-instance coordination.

## Sidecar Qualification

The read-only network topology is implemented and locally exercised: remote
gateway backend -> private relay -> outbound local daemon -> local Client
Portal Gateway. Follow [sidecar-relay.md](sidecar-relay.md) for standalone
settings, stable IDs, distinct environment role credentials, persistent SQLite
revocation and resource bounds. The relay listener binds loopback behind an
operator-managed HTTPS proxy. Relay clients require TLS except literal-loopback
HTTP tests; the backend factory refuses TLS bypass.

Local tests include real `sidecar serve` / `sidecar run` subprocesses, mock
CPAPI reads, reconnect, relay restart on the same port, SIGTERM and missing
manual login. They do not authenticate to IBKR or validate the deployed TLS
proxy. Before target-host acceptance, verify HTTPS exposure and role separation,
server/daemon service supervision, manual IBKR login and expiry, reconnect after
network outages, durable revocation during a read, and paired database/audit-key
backup and restore. Test the intended concurrent workload and inspect redacted
audit evidence from the installed services.

Keep the relay private. Its bearer credentials authenticate infrastructure
roles; the existing remote MCP OAuth/scopes still authorize clients. The closed
relay protocol carries 28 typed read operations and no paper/live order writes.
Unsupported CPAPI contextual reads remain refused. R053 records local network
delivery; R054–R057 remain separate provider, broker and deployment gates.

## Live Qualification

Complete [paper-to-live.md](paper-to-live.md) and [live-runbook.md](live-runbook.md)
first. Live enablement requires both independent feature/safety flags,
allowlisted accounts, a complete `live_trading.limit_policy` whose `policy_id`
exactly matches `live_trading.risk_policy_id`, checklist acknowledgment and
the configured audit retention floor (at least 2555 days for live writes).
The CLI refuses a missing/disabled/mismatched policy and requires positive
quantity, frequency, session and quote guards. No symbol, quantity or currency
limit is synthesized from the policy id. Public SDK consumers supply their
trusted policy registry explicitly.

Submit/modify require an approved unexpired candidate, one-use approval,
request idempotency, current risk/quote context, open kill switch and writable
audit storage. Cancel also requires its explicit authorization/config/account/
kill-switch/audit gates. Cancellation does not create exposure and does not
require a new preview approval. A closed kill switch blocks gateway writes;
existing broker orders remain active until separately resolved at IBKR.
The operator `kill-switch status|open|close` CLI commands use the same SQLite
state as running servers. Use the same config/database and key, supply a reason
for changes, and verify the closed state from a subsequent MCP request. Opening
requires the live-submit scope and enabled live config; closing uses the
live-cancel scope. It does not recall an already in-flight broker request.

The bundled Client Portal writer supports bounded order requests and the IBKR
reply confirmation chain. Its adapter and contract tests do not qualify live
trading. Real linked brackets require broker-native parent/child or OCA
semantics; sequentially sending three independent legs is insufficient. Use
only simulated grouped workflows until the broker-native adapter is delivered.

Before operator approval, verify the exact writer and policy selected, practice
emergency disable, inspect open orders directly at IBKR, test uncertain-outcome
recovery and export/restore the audit database. Provider confirmation UI does
not replace a gateway approval record.

## Publication

After all local release checks, inspect:

```bash
cargo package --allow-dirty --no-verify --list
cargo publish --dry-run --locked
```

`Cargo.toml`'s package include list controls published contents. Exclude private
configs, session material, secrets, agent/editor state and build artifacts.
Tagging, publishing, deployment and broker enablement are separate authorized
actions; this document does not perform them.
