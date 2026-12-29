# IBKR Agent Gateway

[![crates.io](https://img.shields.io/crates/v/ibkr-agent-gateway.svg)](https://crates.io/crates/ibkr-agent-gateway)
[![docs.rs](https://img.shields.io/docsrs/ibkr-agent-gateway)](https://docs.rs/ibkr-agent-gateway)
[![CI](https://github.com/mth-bou/ibkr-agent-gateway/actions/workflows/ci.yml/badge.svg)](https://github.com/mth-bou/ibkr-agent-gateway/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Connect an AI agent to Interactive Brokers (IBKR) through the Model Context
Protocol (MCP). Inspect positions, test portfolio scenarios and preview orders
from a chat client. The same gateway also provides a CLI and a [Rust SDK](#rust-sdk).

**Try it offline.** The default demo grants read-only access to sample data.
No IBKR account is required.

[Quick start](#quick-start) · [Connect an agent](#connect-an-agent) · [Permission profiles](#permission-profiles) · [Documentation](docs/README.md)

## Quick start

### Offline demo from source

Clone or download this revision. From the repository root, use Rust 1.94.1
and Cargo to install the CLI and create a local profile.

```bash
cargo install --locked --path .
ibkr-agent init --non-interactive
ibkr-agent doctor
```

`init` creates `~/.ibkr-agent/` and refuses to overwrite an existing directory.
`doctor` should report simulated broker data, available accounts and
**19 local MCP tools**. [Connect your client](#connect-an-agent) to try them.

### Published CLI v0.6.0

The [v0.6.0 release](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.6.0/docs/getting-started-local.md)
predates `init`, `doctor` and the embedded demo. To use that version instead,
run `cargo install --locked ibkr-agent-gateway --version 0.6.0` and check the
binary with `ibkr-agent health --json`. See [upgrading from v0.6.0](docs/getting-started-local.md#upgrading-from-v060)
before moving an existing installation to this checkout.

## Connect an agent

The MCP client handles model selection and provider sign-in. Local stdio
requires no LLM key in the gateway and no OAuth service.

1. After running `init`, open the [file for your client](docs/getting-started-local.md#first-connection)
   in `~/.ibkr-agent/`. Formats include Claude Desktop, Cursor, Continue,
   VS Code, Codex and generic stdio.
2. Merge its server entry into your client settings, keeping any other servers.
   Reload the client.
3. Ask **“List the sample accounts and show my positions.”**

The demo holds **10 shares of AAPL** in account `DU1234567`. Check the same
data directly from the CLI with `ibkr-agent positions list --account DU1234567 --json`.

Only `doctor` automatically loads `~/.ibkr-agent/gateway.json`. Generated client
entries pass `--config` explicitly. Other broker commands use the demo unless
given `--config`. See [troubleshooting](docs/troubleshooting.md) for missing tools.

## What can I ask?

| Example request | Minimum profile | Demo result |
|---|---|---|
| “How much cash do I hold in each currency?” | `read-only` | USD 25,000 |
| “Calculate my portfolio return over the available sample period.” | `read-only` | 0% over four observations |
| “How much would I lose if my USD positions fell by 15%?” | `read-only` | USD 300, excluding cash |
| “Show the dividends recorded for AAPL in USD.” | `research` | USD 2.50 |
| “Preview buying one AAPL share at a $100 limit.” | `research` | USD 100 estimated cost, no order sent |

The [MCP registry](docs/mcp-local.md#tool-registry) includes 62 standard tools
and an optional [offline paper simulator](docs/mcp-local.md#offline-paper-simulation).
The client sees the tools available for its permissions, backend and configuration.
The demo uses fixed historical samples. See [analytics examples](docs/agent-analytics.md)
for supported calculations and data requirements.

## Permission profiles

| Profile | Available operations |
|---|---|
| `read-only` (default) | Session checks, accounts, positions, portfolio analysis and cash balances |
| `research` | All read-only tools plus market data, options, transactions, order history and previews |
| `paper` | Research tools plus paper order workflows when enabled |
| `live` | Research tools plus live order workflows when enabled |

Paper and live permissions are independent. To try the research tools,
create a separate demo profile and use the client entry from `~/.ibkr-research/`.

```bash
ibkr-agent init --non-interactive --directory "$HOME/.ibkr-research" --profile research
ibkr-agent --config "$HOME/.ibkr-research/gateway.json" doctor
```

## Connect to IBKR

Start [Client Portal Gateway](docs/ibkr-client-portal-gateway.md), sign in
manually and [create a separate read-only profile](docs/getting-started-local.md#connect-a-local-broker).
Verify the selected account before sharing its data with a model provider.
Market data availability depends on the account and subscriptions.

### Order safety

- A [preview](docs/order-preview.md#account-mode) records the account and its
  paper or live mode without submitting an order. The demo estimates cost
  locally. Direct Client Portal can also estimate commission and margin.
- [Paper](docs/paper-orders.md) and [live](docs/live-runbook.md) submissions
  require matching approvals, idempotency keys and audit records. CLI approvals
  default to paper. A new live submission requires `approvals create --live-submit`.
- Generated live profiles keep trading disabled. CLI and MCP default to
  simulated writes on the fake backend and refuse writes elsewhere.
  Select `--paper-broker client-portal` or `--live-broker client-portal`
  explicitly to send orders, changes or cancellations.
  [Live trading](docs/paper-to-live.md) requires a broker connection, account
  limits, risk checks and an open kill switch.

## Rust SDK

The [`Gateway` API](docs/public-api.md) supports session status, keepalive,
account listing and contract search. Run `cargo run --locked --example embed_gateway`
from this checkout to try the example with local fixtures.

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

In another Rust project, use `cargo add ibkr-agent-gateway` and
`cargo add tokio --features macros,rt-multi-thread`. Point
`GatewayConfig::fake_with_fixture_root(...)` at the checkout’s `tests/fixtures/cpapi/`
directory or configure Client Portal.

## Documentation

- [CLI commands](docs/tools.md) · [MCP tools](docs/mcp-local.md) · [Permissions](docs/scopes.md)
- [Remote MCP with OAuth](docs/remote-mcp-oauth.md) · [Read-only sidecar](docs/sidecar-relay.md)
- [Audit log](docs/audit-log.md) · [Backup and restore](docs/package-operations.md)
- [Client compatibility](docs/provider-compatibility.md) · [Production readiness](docs/production-readiness.md)

Local tests use simulated broker data. Verify each client, broker session and
deployment separately before relying on it. Broker-native linked bracket orders
remain unavailable.

## Contributing

See the [contribution guide](CONTRIBUTING.md), [developer guide](docs/developer-guide.md),
[tests](docs/testing.md) and [changelog](CHANGELOG.md). Report vulnerabilities
privately through the [security policy](SECURITY.md).

## License

[MIT](LICENSE). This unofficial project is independent of Interactive Brokers,
which does not endorse or support it.
