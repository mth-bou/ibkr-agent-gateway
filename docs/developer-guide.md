# Developer guide

For client setup, start with the [local demo](getting-started-local.md).
For embedding, use the [Rust SDK](public-api.md).

## Codebase and current scope

One Cargo package builds the `ibkr-agent` binary and `ibkr_agent_gateway`
library. The implementation is organized by domain.

| Area | Responsibility |
|------|----------------|
| `src/lib.rs`, `src/public/` | Public Rust types and service exports |
| `src/bin/ibkr-agent.rs`, `src/cli/` | CLI parsing, profile selection, runtime construction and commands |
| `src/internal/mcp/` | Tool schemas, discovery, handlers and transports |
| `src/internal/auth/`, `src/internal/oauth/` | Scopes, identities and remote token validation |
| `src/internal/domain/`, `src/internal/config/` | Shared types, policies and configuration validation |
| `src/internal/backend/`, `src/internal/cpapi/`, `src/internal/sidecar/` | Read adapters, Client Portal API and remote read relay |
| `src/internal/risk/`, `src/internal/approval/`, `src/internal/orders/` | Preview checks, decisions, execution gates and recovery |
| `src/internal/audit/` | Redacted events, SQLite workflow state, migrations and backup |
| `tests/`, `examples/` | Integration contracts, fixtures and runnable examples |

## Install and run

The checkout pins Rust and includes the SQLite driver. With Cargo and a
native build toolchain available, check local reads without installing a
binary or connecting to IBKR.

```bash
cargo run --locked --bin ibkr-agent -- accounts list --json
cargo run --locked --bin ibkr-agent -- mcp serve --transport stdio --describe --json
```

## Backend modes

`IbkrBackend` provides session and account reads. CLI and MCP share the
backend selected by the runtime. Order services use separate
`PaperOrderWriter` and `LiveOrderWriter` interfaces.

- `fake` uses embedded CLI samples. The SDK reads [fixture files](public-api.md#gateway).
- `client_portal_gateway` connects to a [signed-in local gateway](ibkr-client-portal-gateway.md).
  Broker writes require explicit writer selection and policy checks.
- `sidecar_relay` routes reads through a [private relay and daemon](sidecar-relay.md).
  Only the daemon connects to the local broker.

## CLI surface

The runtime loads permissions, audit storage and broker configuration.
Use [CLI commands](tools.md) for examples and `ibkr-agent help` for current
arguments. Keep command handling separate from domain rules shared with MCP.

## MCP

Local stdio uses a [permission profile](scopes.md#local-profiles) or explicit
scopes. [Remote HTTP](remote-mcp-oauth.md) intersects token grants with the
configured allowlist. Discovery filters schemas by capabilities and scopes.
Handlers enforce access independently for each request.

When adding a tool, update the schema, capability checks, handler, audit
metadata and [registry](mcp-local.md#tool-registry). Test both discovery and
direct calls, including denied requests and unsupported backends.

## Validation

Run the [testing and packaging checks](testing.md). The default suite covers
public consumers. Internal integration tests and global line coverage use
`unstable-internal-test-support`. Keep local, CI, broker, provider and
[deployment evidence](production-readiness.md) separate.

## Safety rules for contributors

Preserve redaction at every output boundary. Keep provider-specific behavior
in examples and compatibility tests. Require explicit permission before
writes and preserve one-use approvals, idempotency, durable audit and
[recovery controls](package-operations.md).

## Contributing

Include a regression test for each behavior fix. Keep commits focused and
update affected guides, examples and release notes. The [contribution guide](https://github.com/mth-bou/ibkr-agent-gateway/blob/master/CONTRIBUTING.md)
covers pull requests and releases. Disclose vulnerabilities privately through
the [security policy](https://github.com/mth-bou/ibkr-agent-gateway/blob/master/SECURITY.md).
