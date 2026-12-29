# IBKR Agent Gateway

[![crates.io](https://img.shields.io/crates/v/ibkr-agent-gateway.svg)](https://crates.io/crates/ibkr-agent-gateway)
[![docs.rs](https://img.shields.io/docsrs/ibkr-agent-gateway)](https://docs.rs/ibkr-agent-gateway)
[![CI](https://github.com/mth-bou/ibkr-agent-gateway/actions/workflows/ci.yml/badge.svg)](https://github.com/mth-bou/ibkr-agent-gateway/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

`ibkr-agent-gateway` is an unofficial Rust CLI, SDK, and MCP gateway for
Interactive Brokers workflows.

It gives agents and operator tools a controlled way to inspect IBKR accounts,
stage order workflows, and keep every sensitive boundary explicit: typed
requests, scoped access, deterministic risk gates, idempotency, and redacted
audit records.

This project is not affiliated with, endorsed by, or supported by Interactive
Brokers.

[Connect an MCP client](docs/getting-started-local.md) · [Quick start](#quick-start) · [Rust SDK](docs/public-api.md)

## Why This Exists

Use it when you want an agent, internal tool, or operator workflow to inspect an
IBKR account through CLI or MCP without exposing broker session material.

The gateway keeps broker access behind explicit scopes, typed requests, safe
output shapes, and append-only audit evidence. Order workflows are staged on
purpose: preview first, paper trading behind approval and idempotency, then live
trading only when an operator explicitly enables the full gate stack.

It is not a trading strategy engine, autonomous bot, or shortcut around IBKR
authentication. It is an audited control plane for broker operations.

## At a Glance

| Area | What you get |
|------|--------------|
| 🧰 CLI | `ibkr-agent` for local operator and developer workflows |
| 🦀 Rust SDK | `ibkr_agent_gateway` facade for embedding the gateway in Rust apps |
| 🔌 MCP | Provider-neutral MCP tools for local and remote agent clients |
| 🧪 Offline mode | Fake backend fixtures and local-candidate writers for CI and smoke tests |
| 🧾 Audit | Redacted, append-only evidence with account hashing and verification |
| 🛡️ Trading gates | Preview, approval, idempotency, risk checks, kill switch, and live limits |

## What Works Today

The package is a single Cargo crate with two supported entrypoints:

| Entrypoint | Purpose |
|------------|---------|
| `ibkr-agent` | Operator/developer CLI |
| `ibkr_agent_gateway` | Embeddable Rust library facade |

Implemented surfaces include:

- ✅ offline fake backend fixtures for fast development and CI;
- ✅ local Client Portal Gateway read adapters for session, accounts, portfolio,
  positions, contracts, market data, orders/status and trades; mock HTTP
  contracts validate wire normalization, while actual IBKR qualification is
  a separate operational task;
- ✅ local MCP stdio serving, scope-filtered tool discovery, consultative and
  contextual read tools, preview/paper/live-gated order tools, bracket tools,
  MCP approval creation, and tool-call audit;
- ✅ remote MCP HTTP serving for `POST /mcp` with OAuth/OIDC, RS256 JWKS
  validation, protected-resource metadata, generic auth denials, and JSON-RPC
  tool routing;
- ✅ order preview and deterministic risk checks;
- ✅ paper submit/cancel/modify lifecycle gates with approval and idempotency;
- ✅ live submit/cancel/modify and MCP bracket safety gates, kill switch,
  limits, server-side rate counters, lifecycle reconciliation, and
  paper-to-live checklist checks;
- ✅ pluggable paper/live writers with bundled Client Portal adapters and
  refusal of automatic IBKR warning confirmations, plus simulated and refusing writers;
- ✅ an authenticated read-only network sidecar with outbound long polling,
  renewal/reconnect and durable revocation, exercised locally with running
  services and mock CPAPI.

The high-level SDK `Gateway` exposes session status, keepalive, accounts and
contract search; CLI/MCP have a wider surface. Some contextual tools are
fake-only: the real CPAPI backend explicitly refuses unsupported operations.
The sidecar network daemon is locally exercised; target-host and real broker
qualification remain open. Provider snapshots are local contract tests, not authenticated sessions
with the external clients. Real linked broker brackets remain unavailable.
See [production readiness](docs/production-readiness.md) for exact boundaries.

The current phase is [014 package operations](specs/014-package-operations/tasks.md),
following [013 broker and paper qualification preparation](specs/013-broker-paper-qualification/tasks.md),
following [012 provider qualification preparation](specs/012-provider-qualification/tasks.md),
building on [011 sidecar network daemon](specs/011-sidecar-network-daemon/tasks.md)
and [010 correctness and readiness](specs/010-correctness-readiness/tasks.md).
Supported integration modes are embedded Rust SDK, local CLI/MCP stdio and
explicitly enabled remote MCP HTTP/OAuth, with an optional sidecar read backend.
Local discovery tests and SDK contracts cover part of the client workflow.
External provider sessions remain unqualified.
See [provider compatibility](docs/provider-compatibility.md) for local clients
and the optional `compat-probe` deployment diagnostic.
[Roadmap status](specs/000-project-roadmap/tasks.md) distinguishes completed
local implementations from remaining broker, provider and deployment work.

The live CLI commands default to a local-candidate writer, whose receipts are
simulated. They still require explicit enabled live configuration, a matching
`live_trading.limit_policy`, an approved preview, current valid market data and
an explicitly opened durable kill switch (`kill-switch open --reason ...`).
The live-submit command below shows the invocation after that setup; invoking
it without a policy deliberately refuses.
Use `--live-broker client-portal` with a Client Portal Gateway config to call
the bundled broker adapter — see
[docs/production-readiness.md](docs/production-readiness.md).

The registry has 62 standard tools and one optional offline simulation tool.
Try the [agent analytics examples](docs/agent-analytics.md) with the research
profile to compare returns, check exposure, monitor prices or estimate order
impact. Discovery depends on permissions, backend support and enabled policies.
The full tool and scope matrix is documented in
[docs/mcp-local.md](docs/mcp-local.md) and [docs/scopes.md](docs/scopes.md).

## Safety Model 🛡️

Defaults are deliberately conservative:

- 🔒 broker credentials, cookies, bearer tokens, raw headers, and local session
  material must never be returned to agents, CLI output, logs, fixtures, or
  audit payloads;
- 🧪 fake backend is available for offline development;
- 🚪 remote MCP and broker-connected paper/live writes require explicit
  configuration; the default fake paper workflow is a simulation;
- 👀 order preview is non-executable;
- 🧾 paper workflows require approval and idempotency;
- 🚨 live workflows require scope, config, approval, risk, kill switch, audit,
  durable idempotency, and paper-to-live migration gates.

## Quick Start

For the onboarding commands in this checkout, install the current source.
The published crate can be installed with `cargo install --locked ibkr-agent-gateway`.
Available commands depend on the installed version.

```bash
cargo install --locked --path .
ibkr-agent init
ibkr-agent doctor
```

Accept the defaults for an offline demo. Merge the generated server entry
from `~/.ibkr-agent/` into the selected MCP client and reload it. Ask the
client to list the sample accounts and summarize their positions. The client
manages LLM access. Local stdio needs no provider key in the gateway and no
OAuth service.

See [first connection](docs/getting-started-local.md) for Claude Desktop,
Cursor, Continue, VS Code, Codex and generic stdio settings. The default
profile grants portfolio reads. Use a new directory to switch to
[Client Portal](docs/ibkr-client-portal-gateway.md) or
[paper simulation](docs/mcp-local.md#offline-paper-simulation).

Without setup, these commands use embedded sample data from any directory.

```bash
ibkr-agent accounts list --json
ibkr-agent mcp serve --transport stdio --describe --json
```

`health` checks process liveness. `doctor` checks local audit, session and
permitted account access. Only `doctor` automatically selects the installed
gateway configuration. Other broker commands use an explicit `--config`.

Use the SDK from another Rust project:

```bash
cargo add ibkr-agent-gateway
```

Or, while developing from this checkout:

```bash
cargo add ibkr-agent-gateway --path /path/to/ibkr-agent-gateway
```

Minimal embedded usage:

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

The SDK fake example assumes the checkout as working directory. Outside it,
point `GatewayConfig::fake_with_fixture_root(...)` at a fixture directory or
configure Client Portal explicitly.

## Common CLI Commands

| Workflow | Command |
|----------|---------|
| Backend status | `ibkr-agent backend status --json` |
| Session requirements | `ibkr-agent session requirements --json` |
| Account summary | `ibkr-agent account summary --account DU1234567 --json` |
| Portfolio snapshot | `ibkr-agent portfolio snapshot --account DU1234567 --json` |
| Positions | `ibkr-agent positions list --account DU1234567 --json` |
| Contract resolution | `ibkr-agent contracts resolve AAPL --asset-class stock --currency USD --exchange SMART --json` |
| Market snapshot | `ibkr-agent market snapshot --contract-id 265598 --json` |
| Order preview | `ibkr-agent orders preview --account DU1234567 --symbol AAPL --side buy --quantity 1 --limit-price 100 --enable-preview --json` |
| Approval | `ibkr-agent approvals create --account DU1234567 --preview-id <preview_id> --ttl-seconds 300 --json` |
| Paper submit | `ibkr-agent orders submit --account DU1234567 --approval-id <approval_id> --idempotency-key paper-submit-001 --enable-paper --json` |
| Live-gated submit | `ibkr-agent --config <live-config.yaml> orders live-submit --account DU1234567 --approval-id <approval_id> --idempotency-key live-submit-001 --enable-live --live-scope --acknowledge-paper-to-live --live-broker local-candidate --json` |
| Executions list | `ibkr-agent executions list --account DU1234567 --json` |
| MCP stdio | `ibkr-agent mcp serve --transport stdio --json` |
| MCP HTTP | `ibkr-agent --config config/remote.example.yaml mcp serve --transport http --enable-remote-mcp --bind 127.0.0.1:8080` |
| Private sidecar relay | `ibkr-agent sidecar serve --settings /private/relay-server.yaml` |
| Local outbound daemon | `ibkr-agent sidecar run --settings /private/sidecar-daemon.yaml` |
| Revoke sidecar binding | `ibkr-agent sidecar revoke --settings /private/relay-server.yaml` |
| Live gate status | `ibkr-agent --config <live-config.yaml> kill-switch status --json` |
| Emergency close | `ibkr-agent --config <live-config.yaml> kill-switch close --reason "operator incident" --json` |
| Audit tail | `ibkr-agent audit tail --limit 20 --json` |
| Audit verification | `ibkr-agent audit verify --json` |

Configure the standalone relay/daemon settings, separate environment role tokens
and HTTPS proxy before running the sidecar commands. See
[the sidecar guide](docs/sidecar-relay.md) for shipped examples and the gateway
`broker.backend: sidecar_relay` configuration. MCP OAuth stays independent.

## Developer Checks ✅

Use the repo-native gates before changing public behavior:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --workspace
cargo test --workspace --features unstable-internal-test-support
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --lcov --output-path target/coverage/lcov.info --fail-under-lines 90
cargo doc --workspace --no-deps
mdbook build
cargo audit --deny warnings
# Focused replay of secret-scan and redaction tests by name filter:
cargo test --workspace --features unstable-internal-test-support secret
```

Useful packaging checks:

```bash
cargo package --allow-dirty --no-verify --list
cargo publish --dry-run --locked
```

## Documentation

Start with [docs/README.md](docs/README.md). The main developer path is:

- [Developer Guide](docs/developer-guide.md)
- [Production Readiness](docs/production-readiness.md)
- [Public API](docs/public-api.md)
- [MCP](docs/mcp-local.md)
- [Scopes](docs/scopes.md)
- [Audit Log](docs/audit-log.md)
- [Testing](docs/testing.md)
- [Changelog](CHANGELOG.md)

The linked docs above are the developer-facing source of truth for current
behavior; this README is a high-level entry point.

## Contributing 🤝

- [Contribution Guide](CONTRIBUTING.md): workflow, branching, versioning, and
  safety areas requiring code-owner review.
- [Security Policy](SECURITY.md): report vulnerabilities through GitHub
  Security Advisories — do not file public issues for credential exposure,
  live-gate bypasses, audit-redaction flaws, or OAuth validation issues.
- Code owners are listed in [.github/CODEOWNERS](.github/CODEOWNERS); changes
  in `src/internal/orders/`, `src/internal/audit/`, `src/internal/cpapi/`, and
  `src/internal/oauth/` require explicit review.
