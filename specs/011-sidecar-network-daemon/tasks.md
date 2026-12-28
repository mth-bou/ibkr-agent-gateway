# Tasks: Authenticated Sidecar Network Daemon

**Date**: 2026-10-22 | **Roadmap**: R053
**Spec**: [spec.md](spec.md) | **Plan**: [plan.md](plan.md) |
**Evidence**: [validation.md](validation.md)

A checked task records local implementation and its automated evidence. It
never substitutes for authenticated IBKR, deployed TLS/OAuth, external provider
sessions or target-host load/operations qualification.

## Network Implementation

- [X] S001 Define separate fail-closed relay/daemon settings and closed typed read protocol in `src/internal/sidecar/network/config.rs` and `protocol.rs`.
- [X] S002 Implement distinct authenticated roles, loopback HTTP admission, bounded queue, server-time leases and request/session result binding in `src/internal/sidecar/network/server.rs`.
- [X] S003 Persist stable identity pairing and durable revocation in `src/internal/sidecar/network/store.rs`.
- [X] S004 Implement pooled reverse HTTP transport, bounded streaming bodies, timeouts and redirect refusal in `src/internal/sidecar/network/http.rs`.
- [X] S005 Implement outbound polling, independent heartbeat/renewal, jittered reconnect, local keepalive and graceful shutdown in `src/internal/sidecar/network/daemon.rs`.
- [X] S006 Expose the read backend through `src/internal/sidecar/network/backend.rs`, backend factory, CLI `broker.backend: sidecar_relay` and public `GatewayConfig::sidecar_relay`.
- [X] S007 Wire `sidecar serve`, `run` and durable `revoke --settings` without inheriting gateway user scopes in `src/cli/commands/sidecar.rs` and `src/cli/mod.rs`.

Implementation commits: `fa4e04d`, `0cbaed7`; final transport hardening includes
`e479dcb` (process restart/cancellation) and `0b1afbe` (non-success HTTP status cannot impersonate a successful typed reply).

## Automated Regressions

- [X] S008 Exercise eight server unit scenarios for configuration, role binding, expiry/renewal, replacement/revocation, stale results, admission and backpressure in `src/internal/sidecar/network/tests.rs`.
- [X] S009 Exercise nine integration scenarios in `tests/integration_sidecar_network.rs`: real local HTTP, all 28 reads, MCP stdio, auth/input boundaries, manual login, renewal/reconnect, durable revocation and process lifecycle.
- [X] S010 Launch actual CLI relay/daemon processes against mock CPAPI; verify same-port relay restart and SIGTERM in `tests/integration_sidecar_network.rs`.
- [X] S011 Add meaningful SQLite corruption/transaction fault tests and order/risk/CLI/MCP coverage in `tests/coverage_audit.rs` and `tests/coverage_orders.rs` (`a3fe2f0`, `9b13eb0`, `a479cb6`).
- [X] S012 Reproduce and fix mismatched CLI live account selection before reservations/writer in `src/cli/commands/orders_live.rs`, with regression `tests/integration_cli_live_account_binding.rs` (`711afa5`).
- [X] S013 Reproduce and fix foreign account/order broker statuses before reconciliation mutation in `src/internal/orders/reconciler.rs` (`b7c8b00`).

## Delivery Gates

- [X] S014 Refresh global instrumented coverage with `--fail-under-lines 90`; record final source totals and test count in `validation.md` without exclusions.
- [X] S015 Record final format, Clippy, default/feature tests, rustdoc, mdBook and dependency-audit gates in `validation.md`.
- [X] S016 Reconcile the operator/developer guides, roadmap, changelog and standalone examples; verify active documentation links and CLI help commands.
- [X] S017 Add the 90% coverage CI gate/report artifacts (`28c010e`) and include both standalone examples in the verified 357-entry Cargo package inventory.

## Remaining Operational Qualification

- [ ] S018 Qualify private HTTPS termination, deployed OAuth/provider clients, service supervision, durable restore and intended concurrency on the target host (R054/R056).
- [ ] S019 Qualify authenticated IBKR reads, login expiry, reconnect and paper write/recovery workflows separately (R055); order writes remain outside this relay.
- [ ] S020 Keep unsupported contextual CPAPI reads and broker-native linked brackets refused until implemented and qualified (R057).
