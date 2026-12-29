# Developer Guide

This guide is the shortest path for developers who want to use or extend
`ibkr-agent-gateway`.

## Codebase and Current Scope

The package is a single Cargo crate. `src/public/` defines the supported Rust
facade, `src/cli/` constructs command/server runtimes, and `src/internal/`
contains domain, broker, risk, approval, orders, audit, MCP/OAuth, sidecar and
provider modules. Historical specs mentioning `crates/ibkr-*/` predate this
consolidation.

The high-level `Gateway` SDK supports session status, keepalive, account listing
and contract search. CLI/MCP have a wider surface. Tool discovery declares an
interface; fake fixture availability does not guarantee a real CPAPI adapter.
See [production readiness](production-readiness.md) for supported broker reads
and remaining qualification work. The network sidecar is locally tested with
running relay/daemon processes and mock CPAPI; target-host and actual broker
qualification remain open. Provider tests are local snapshots.

## Install and Run

From this checkout:

```bash
cargo run --bin ibkr-agent -- health --json
cargo run --bin ibkr-agent -- accounts list --json
```

Install the CLI locally:

```bash
cargo install --path .
ibkr-agent health --json
```

`health` is a process-liveness check. Verify broker status, session requirements
and authenticated reads separately before concluding that the integration
works. An installed binary does not imply an authenticated IBKR session.

Embed the library from another local Rust project:

```bash
cargo add ibkr-agent-gateway --path /path/to/ibkr-agent-gateway
```

```rust
use ibkr_agent_gateway::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GatewayError> {
    let gateway = Gateway::new(GatewayConfig::fake_local())?;

    // Keep session and account data out of logs.
    let _session = gateway.session_status().await?;
    let _accounts = gateway.list_accounts().await?;
    Ok(())
}
```

`GatewayConfig::fake_local()` resolves `tests/fixtures/cpapi/` relative to the
process working directory. When embedding outside this checkout, use
`GatewayConfig::fake_with_fixture_root(...)` with a fixture directory or use an
explicit Client Portal configuration. Installing the binary does not install a
fixture directory into every caller's working directory.

## Backend Modes

Use `GatewayConfig::fake_local()` while developing. It reads deterministic
fixtures from `tests/fixtures/cpapi/` and needs no broker session.

Use `GatewayConfig::client_portal(url)` only when the Interactive Brokers
Client Portal Gateway is already running and manually authenticated outside this
project. HTTPS requires certificate verification. For a private loopback CA,
see [Client Portal Gateway](ibkr-client-portal-gateway.md).

For production-like deployments, read
[production-readiness.md](production-readiness.md). The CLI runner defaults to
fake fixtures only when `--config` is omitted. A real broker CLI run should pass
an explicit YAML config, such as `config/local.example.yaml`, and supply the
configured audit HMAC secret through the environment. Offline fixture timestamps
are historical; do not disable live freshness guards to make a fake quote look
current.

Use `GatewayConfig::sidecar_relay(url)` to read through the authenticated remote
relay, with `IBKR_RELAY_GATEWAY_TOKEN` in the gateway environment. In CLI YAML,
select `broker.backend: sidecar_relay`, set `broker.base_url` to the relay URL and
keep `allow_insecure_tls_for_localhost: false`. Relay clients verify TLS; HTTP
is allowed only with a literal loopback IP for local tests. The local daemon
uses separate standalone settings and a separate role token. Follow
[sidecar-relay.md](sidecar-relay.md) for `sidecar serve`, `run`, durable `revoke`
and the shipped configuration examples. This transport carries only typed reads;
it does not provide a remote order writer or replace MCP OAuth.

## CLI Surface

Read and session inspection:

```bash
ibkr-agent backend status --json
ibkr-agent session requirements --json
ibkr-agent account summary --account DU1234567 --json
ibkr-agent portfolio snapshot --account DU1234567 --json
ibkr-agent positions list --account DU1234567 --json
ibkr-agent market snapshot --contract-id 265598 --json
ibkr-agent executions list --account DU1234567 --json
```

CLI contract search/resolve apply the requested asset class, currency and
exchange before unique resolution. Unsupported or mismatched filters refuse
instead of silently selecting another instrument.

Order preview is non-executable and must be explicitly enabled:

```bash
ibkr-agent orders preview \
  --account DU1234567 \
  --symbol AAPL \
  --side buy \
  --quantity 1 \
  --limit-price 100 \
  --currency USD \
  --enable-preview \
  --json
```

Paper submit/cancel commands require explicit paper enablement and an
idempotency key. Submit also requires the approval id returned by
`approvals create`:

```bash
ibkr-agent approvals create --account DU1234567 --preview-id <preview_id> --ttl-seconds 300 --json
ibkr-agent orders submit --account DU1234567 --approval-id <approval_id> --idempotency-key paper-submit-001 --enable-paper --json
ibkr-agent orders cancel --account DU1234567 --broker-order-id paper-order-local --idempotency-key paper-cancel-001 --enable-paper --json
```

The examples above use the default simulated paper writer. A real paper run
requires explicit `paper_trading.enabled`, an account allowlist, the Client
Portal backend and `--paper-broker client-portal` on submit/cancel or MCP server
startup. See [paper-orders.md](paper-orders.md) for setup and qualification.

CLI live submit and cancel run the full gate stack and then call a
`LiveOrderWriter`. The CLI defaults to `LocalCandidateLiveWriter`, so the
broker order id is a deterministic `local-candidate-*` value. Use
`--live-broker client-portal` with a Client Portal Gateway config to call
`ClientPortalLiveWriter` from the CLI; `--live-broker refusing` is available
for fail-closed checks. Every live invocation also requires a complete enabled
`live_trading.limit_policy` matching `live_trading.risk_policy_id`; no AAPL,
quantity or dollar limit is silently created. The command below assumes that
configuration, an approved preview and current valid quotes. SDK applications
can inject their own writer and trusted policy registry (see
[production readiness](production-readiness.md)):

```bash
ibkr-agent --config <live-config.yaml> kill-switch open --reason "review complete" --json
ibkr-agent --config <live-config.yaml> orders live-submit \
  --account DU1234567 \
  --approval-id <approval_id> \
  --idempotency-key live-submit-001 \
  --enable-live \
  --live-scope \
  --acknowledge-paper-to-live \
  --live-broker local-candidate \
  --json
```

Live incident control uses the persistent database shared with the server:

```bash
ibkr-agent --config <live-config.yaml> kill-switch status --json
ibkr-agent --config <live-config.yaml> kill-switch close --reason "operator incident" --json
```

See [live-runbook.md](live-runbook.md) for reopening, scopes and existing-order
handling. A local development database is not the deployed server's control.

Audit review:

```bash
ibkr-agent audit tail --limit 20 --json
ibkr-agent audit export --limit 500 --json
ibkr-agent audit verify --json
```

## MCP

Local stdio MCP:

```bash
ibkr-agent mcp serve --transport stdio --describe --json
ibkr-agent mcp serve --transport stdio --json
```

`--describe` exits after a smoke-check description. Without it, the command
runs the stdio JSON-RPC loop, advertises only tools enabled by local scopes, and
audits every tool call.

Remote HTTP MCP is disabled by default. Enabling it requires complete
remote MCP runtime config, an OAuth/OIDC issuer, RS256/RSA JWKS validation, a
token-id HMAC secret, accepted audiences, allowed scopes, and the independent
safety flag. In CLI YAML, that safety flag is `safety.remote_mcp_enabled`; the
SDK-facing `GatewayConfiguration` field is `safety.remote_public_mcp_enabled`.

```bash
ibkr-agent --config config/remote.example.yaml mcp serve --transport http --enable-remote-mcp --bind 127.0.0.1:8080
```

The HTTP listener serves protected-resource metadata and routes authorized
JSON-RPC requests on `POST /mcp`. See
[remote-mcp-oauth.md](remote-mcp-oauth.md).

Example client configs live under `examples/mcp-clients/`.

## Validation

Run these after behavior changes and before committing:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --workspace
cargo test --workspace --features unstable-internal-test-support
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --lcov --output-path target/coverage/lcov.info --fail-under-lines 90
cargo doc --workspace --no-deps
mdbook build
cargo audit --deny warnings
```

Global line coverage is enforced at 90% over workspace source, including the
internal-feature runtime paths. See [testing.md](testing.md) for reports,
toolchain requirements and the distinction between local and CI evidence.

Run packaging checks before release work:

```bash
cargo package --allow-dirty --no-verify --list
cargo publish --dry-run --locked
```

## Safety Rules for Contributors

- Do not return broker cookies, bearer tokens, credentials, raw headers, local
  paths, or raw session material from any CLI, MCP, log, fixture, or audit path.
- Keep broker logic provider-neutral; provider-specific behavior belongs in
  compatibility examples and tests.
- Keep write-capable flows fail-closed unless explicit config, scope, approval,
  idempotency, audit, and risk gates are satisfied.
- Preserve the public facade boundary in `src/public/*` and `src/lib.rs`; keep
  implementation details under `src/internal/*`.
