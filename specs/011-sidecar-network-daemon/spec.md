# Feature Specification: Authenticated Sidecar Network Daemon

**Date**: 2026-10-22
**Branch**: `feat/sidecar-network-daemon`
**Roadmap**: R053; builds on historical spec 005 primitives and spec 010 fixes.
**Plan**: [plan.md](plan.md) | **Tasks**: [tasks.md](tasks.md) |
**Evidence**: [validation.md](validation.md)

## Objective

Let a remote MCP/CLI/SDK gateway perform typed broker reads through an
outbound-only process on the machine running Client Portal Gateway. Deliver
and exercise the network implementation locally without treating mock broker
responses as authenticated IBKR or target-host deployment qualification.

## Delivered Behavior

The operator starts `sidecar serve --settings ...` on the relay host and
`sidecar run --settings ...` on the local broker host. The gateway selects
`broker.backend: sidecar_relay` or `GatewayConfig::sidecar_relay(url)`. The
local daemon polls through a pooled reverse HTTP transport; it has no inbound
listener. Relay clients require HTTPS except literal-loopback HTTP tests. The
relay listener binds loopback behind operator-managed TLS termination.

Relay and daemon use separate explicit, enabled standalone settings. Stable
sidecar/remote-instance IDs provision a durable SQLite binding. Distinct
sidecar and gateway environment tokens authorize infrastructure roles; MCP
OAuth remains the existing independent client authorization boundary. Tokens
and the audit key never appear in settings values or protocol results.

## Functional Requirements

- **FR-001**: Carry only the 28 closed, typed `IbkrBackend` read operations.
  Refuse unknown operations/fields, raw URLs, arbitrary HTTP requests, secret-like
  input and any order-write operation. Unsupported CPAPI reads remain refused.
- **FR-002**: Execute broker reads only through a local Client Portal backend.
  Keep broker session material local and require manual local login when the
  session is unusable; never automate login or forward remote credentials.
- **FR-003**: Authenticate every relay request with its role credential and
  bind sessions to configured identities. Use distinct 32–256-character
  printable non-space tokens, loaded only from environment variables.
- **FR-004**: Bind each result to the active session and queued request ID.
  Reject expired, replayed, foreign or replaced-session results, including a
  success queued before replacement. Use server monotonic time for leases.
- **FR-005**: Renew sessions and heartbeat independently of pending reads.
  Reconnect transient failures with bounded jittered backoff; stop on permanent
  authentication/revocation failure. Do not retry an already dispatched read.
- **FR-006**: Persist revocation in SQLite and apply it to running calls and
  across relay restarts. `sidecar revoke --settings ...` uses the same database
  as the running service; restarting never reactivates a revoked identity.
- **FR-007**: Bound HTTP admission before authentication/body reads, input/output
  bodies, pending queue, concurrent local reads and all network/read waits.
  Apply backpressure instead of unbounded work accumulation.
- **FR-008**: Record durable redacted audit evidence before forwarding and on
  completion/refusal. Scrub returned values and error text; audit storage failure
  must not allow an unaudited dispatch.
- **FR-009**: Support Ctrl-C/SIGTERM shutdown, bounded disconnect and cancellation
  of active reads. Maintain the local broker keepalive without automating login.
- **FR-010**: Exercise actual local listeners and CLI processes, including mock
  CPAPI, MCP stdio through the relay, reconnect, same-port server restart and
  SIGTERM. Keep this evidence distinct from deployment and actual IBKR access.
- **FR-011**: Measure all workspace source with the internal test-support feature
  and enforce at least 90% line coverage without source exclusions or reducing
  the denominator. Retain reports and distinguish local gates from remote CI.

## Acceptance and Limits

Automated server and integration tests prove the role/session/read/resource
boundaries locally. Record exact commands, counts, toolchain and measured lines
in [validation.md](validation.md). R053 can close with this local network
implementation and evidence. R054–R057 remain open for actual provider sessions,
IBKR reads/paper qualification, target-host deployment/operations and unsupported
CPAPI contextual/bracket capabilities.

The relay is private infrastructure, not an alternative public OAuth server.
It does not add paper/live write forwarding, direct IBKR OAuth2, TWS support,
a broker login service, production load qualification or a provider integration.
See [the operator guide](../../docs/sidecar-relay.md) for configuration and limits.
