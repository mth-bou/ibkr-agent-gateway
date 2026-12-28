# Implementation Plan: IBKR Agent Gateway Roadmap

**Updated**: 2026-10-23 | **Spec**: [spec.md](spec.md)
**Latest local delivery**: [014 package operations](../014-package-operations/tasks.md),
following [013 broker and paper qualification preparation](../013-broker-paper-qualification/tasks.md),
following [012 provider qualification preparation](../012-provider-qualification/tasks.md) and [011 sidecar network daemon](../011-sidecar-network-daemon/tasks.md),
building on [010 correctness and readiness](../010-correctness-readiness/tasks.md).
Operational qualification remains open in [tasks.md](tasks.md).

## Current State

The repository is a single Rust package, `ibkr-agent-gateway`, version 0.5.2,
inside a single-member Cargo workspace. The CLI binary is `ibkr-agent`; the
stable library facade is `src/public/` re-exported by `src/lib.rs`.

Specs 001–009 contain completed historical implementation task lists. Those
checks record the delivered local code and tests at that phase. They do not
prove a real IBKR connection, successful broker trading, deployed OAuth, a
deployed sidecar topology, or interoperability with an external provider today.
Spec 010 tracks corrections found during the October 2026 codebase review.
Spec 012 corrects client/OAuth interoperability and adds independent MCP SDK
tests and an optional HTTPS diagnostic. Actual client sessions still need
qualification per client/transport. Local stdio does not require OAuth;
remote HTTP requires explicit authorization configuration.
Spec 011 delivers and locally exercises the authenticated read-only network
sidecar, including actual CLI processes against mock CPAPI.

Spec 013 corrects paper receipt and financial validation, CPAPI full-ticket
modifications, reply limits and single-order cancellation targets. Complete
tickets persist across restarts; uncertain operations remain blocked. Actual
CLI/stdio process tests use mock CPAPI, not an authenticated broker.

Spec 014 separates package guarantees from installation qualification. It
provides durable isolated SQLite transactions, authenticated complete-state
backup, quarantined restoration, offline maintenance, process contention tests
and packaged SDK/CLI checks. External installations remain qualified per mode.

## Technical Context

- Rust 2024; the compiler version is pinned in `rust-toolchain.toml` and the
  package minimum is declared in `Cargo.toml`.
- Tokio for async execution; Reqwest for HTTP; Serde and Schemars for DTOs and
  schemas; Clap for CLI; `rust_decimal` for financial arithmetic; `time` for
  timestamps; SQLite through SQLx for audit and durable workflow state.
- OAuth RS256 verification uses Ring and the repository's JWT/JWKS logic. MCP
  stdio and HTTP are implemented locally; production code does not depend on an
  MCP framework or provider SDK. The official Rust MCP SDK is a test dependency.
- Linux is the locally exercised target. Other platforms and deployment
  topologies need their own validation evidence.
- Fake fixtures, unit/integration tests, wiremock HTTP contracts, schema
  validation, redaction replay, and local performance budgets are automated.
  Fake performance budgets exclude broker/network latency and production load.

## Repository Structure

```text
Cargo.toml / Cargo.lock / rust-toolchain.toml
src/
├── lib.rs                 # stable exports; optional internal test facade
├── bin/ibkr-agent.rs      # CLI entrypoint
├── public/               # SDK facade: Gateway, config, audit, mcp, orders
├── cli/                  # commands, runtime construction, config loading
└── internal/
    ├── domain/           # typed accounts, contracts, money, market, orders
    ├── backend/          # IbkrBackend, fake and Client Portal reads
    ├── cpapi/            # wire contracts, HTTP client, mappers, writers
    ├── config/           # feature flags, limits, OAuth and storage config
    ├── auth/ / oauth/    # scopes, identities, JWT/JWKS authorization
    ├── mcp/              # registry, schemas, handlers, stdio/HTTP transport
    ├── risk/             # deterministic preview and live risk checks
    ├── orders/           # preview, submit/cancel/modify, recovery, writers
    ├── approval/         # approval models and lifecycle
    ├── audit/            # HMAC log, SQLite migrations, workflow persistence
    ├── sidecar/          # primitives + authenticated read-only network relay/daemon
    ├── provider_compat/  # local provider scenarios and compatibility data
    └── observability/    # local metrics primitives
tests/                    # Cargo integration tests, shared helpers, fixtures
docs/                     # operator and developer guides; mdBook source
specs/                    # historical phases and current correctness work
```

The original multi-crate layout was consolidated. Old `crates/ibkr-*/` paths in
historical feature artifacts describe the original plan, not current files.
New code belongs under the existing modules; avoid recreating that layout.

## Boundaries

```text
CLI / MCP clients / SDK callers
    -> scoped transport or public facade
    -> deterministic read, risk, approval and order services
    -> IbkrBackend (reads) / PaperOrderWriter or LiveOrderWriter (writes)
    -> fake implementation or Client Portal Gateway

Audit + SQLite workflow state surround authorization and broker writes.
MCP OAuth authorization and IBKR session authentication remain separate.
```

`Gateway` currently offers session status, keepalive, account listing and
contract search. CLI/MCP expose more operations than this high-level SDK.
Internal test exports require `unstable-internal-test-support` and are not a
stable downstream API.

## Feature Status

| Spec | Implemented locally | Remaining validation or capability |
|------|---------------------|------------------------------------|
| [001](../001-gateway-mvp-spec/tasks.md) | CLI/stdio reads, fake/CPAPI backends, scopes, audit | Real broker session and read contract smoke |
| [002](../002-order-preview-risk/tasks.md) | Non-executable local preview and deterministic risk | Broker commission/margin estimates; contextual preview controls |
| [003](../003-paper-submit-approval/tasks.md) | Approval, paper workflow, writer boundary and idempotency | Authenticated IBKR paper round trip |
| [004](../004-remote-mcp-oauth/tasks.md) | HTTP MCP and OAuth/JWKS front door | Deployment and external identity-provider/client evidence |
| [005](../005-sidecar-relay/tasks.md) | Historical pairing, identity, heartbeat and relay validations | Network extension delivered in 011; deployed qualification separate |
| [006](../006-provider-compatibility/tasks.md) | Local schemas, snapshots and SDK dependency boundaries | Actual OpenAI/Anthropic/Cursor/Continue client sessions |
| [007](../007-live-trading-gated/tasks.md) | Live gates, writer interface, CPAPI adapter, reconciliation | Broker paper qualification and operator live approval |
| [008](../008-operations-hardening/tasks.md) | Audit export/verification, metrics, packaging/runbooks | Target-host deployment, retention export and incident drills |
| [009](../009-mcp-tool-maturity/tasks.md) | Broader MCP registry, contextual fake reads, modify/bracket workflows | Unsupported CPAPI contextual reads and broker-native bracket/OCA support |
| [010](../010-correctness-readiness/tasks.md) | Correctness regressions and documentation reconciliation | See its task list for checked evidence and open deployment gates |
| [011](../011-sidecar-network-daemon/tasks.md) | Authenticated network daemon/relay, pooled reverse HTTP, session renewal/reconnect, durable revocation and local process tests | Target-host TLS, broker/provider sessions, restore/load and operational qualification |
| [012](../012-provider-qualification/tasks.md) | Corrected local client profiles and OAuth discovery, independent MCP SDK contracts, bounded optional deployment diagnostic | Actual client sessions per transport: local stdio applications and remote connectors with HTTPS/OAuth test infrastructure |
| [013](../013-broker-paper-qualification/tasks.md) | Durable complete-ticket CPAPI modification, strict paper receipts/values, bounded replies, single-order targeting and CLI/stdio lifecycle/restart contracts | Authenticated IBKR reads, paper cycle and failure/recovery qualification |
| [014](../014-package-operations/tasks.md) | Durable isolated state, authenticated backup/restore, offline maintenance and process/distribution checks | Application/installation evidence per mode; Windows and remote CI require executed results |

## Supported and Planned Topologies

Supported integration modes are embedded Rust SDK, local CLI/MCP stdio and
remote MCP HTTP, with an optional sidecar read backend. Remote access requires
explicit activation and authorization configuration. The OAuth issuer is
configurable. Qualification is recorded separately for each client/transport.

Local direct access is implemented: CLI/stdio MCP -> gateway -> manually
authenticated local Client Portal Gateway. HTTP MCP can use a gateway with a
reachable Client Portal instance after independent OAuth configuration.

A remote gateway can select the `sidecar_relay` read backend. A dedicated
private relay accepts the gateway role and the local daemon's outbound polls;
only the daemon talks to the local Client Portal Gateway. `sidecar serve/run`
use standalone enabled settings, distinct environment credentials and stable
SQLite-persisted identity/revocation. MCP OAuth remains independent. Relay
clients require HTTPS except literal-loopback HTTP tests. This network path is
locally exercised, including real CLI processes with mock CPAPI, but target-host
and authenticated IBKR qualification remain open. It forwards no order writes.
Direct IBKR OAuth2 and TWS/IB Gateway backends remain future adapters.

## Verification and Completion

Use [docs/testing.md](../../docs/testing.md) for the current commands. Require
format, Clippy, default/feature tests, rustdoc, mdBook, security audit, and
package inventory as appropriate, plus >=90% global workspace source line
coverage with the internal test-support feature and no source exclusions. A
phase is locally complete only when its code, regression tests and current docs agree. Keep local tests, remote CI,
package publication, deployment, real broker behavior and provider sessions as
separate evidence.
