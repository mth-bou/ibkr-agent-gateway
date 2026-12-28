# Feature Specification: Correctness and Readiness Reconciliation

**Created**: 2026-10-22
**Status**: Locally implemented and source-verified; operational qualification remains separate
**Branch**: `fix/gateway-correctness-and-readiness`

## Problem

The 0.5.2 checkout accumulated features beyond the original MVP, while roadmap
status and several guides still described an older layout or stronger readiness
than the code demonstrated. An October review reproduced duplicate broker-write
paths, concurrent approval reuse, output redaction gaps, incompatible CPAPI
contracts, invalid MCP schemas, unsafe financial values/arithmetic, stale quote
acceptance, runtime gaps and vulnerable locked dependencies despite green tests.

## Required Behavior

1. One gateway approval authorizes at most one in-flight broker submission,
   including concurrent requests with different idempotency keys. Successful
   completion persists the receipt and consumes approvals atomically. Uncertain
   broker outcomes remain pending for explicit reconciliation.
2. Replaying an identical SDK or transport request returns the prior receipt
   without calling the writer again; a conflicting request is refused.
3. CLI/MCP result and audit boundaries redact sensitive structured values and
   preserve attributable authorization/request correlation without logging
   credentials or raw tokens.
4. CPAPI requests and mappers use documented broker wire formats and normalize
   them into domain DTOs. Unsupported operations refuse before networking;
   fake fixtures never establish real broker capability.
5. Every advertised MCP input schema accepts valid documented arguments and
   rejects malformed or unknown fields according to the declared schema.
6. Price, quantity, currency and trailing-offset validation fails closed.
   Decimal overflow returns a structured refusal. Configured notional limits
   cannot be skipped for orders whose exposure is unknown. Preview-only
   controls without context are explicitly reported as unevaluated.
7. Live quote guards verify source/receive timestamps against current time,
   data status, contract identity, positive coherent prices and currencies.
   Delayed, stale, future, crossed or mismatched quotes cannot pass a strict
   live price guard.
8. HTTP connections are bounded and isolated; malformed or stalled clients do
   not terminate the server. Reconciliation runs for supported server
   transports, and emergency live shutdown can be exercised operationally.
9. Runtime configuration selects the intended broker writer and an explicit
   live risk policy. Bundled real broker brackets remain unavailable without
   broker-native parent/child linkage. Safety status must describe actual
   behavior.
10. Dependency security checks, tests and docs agree with the committed state.
    Current guides identify the single-package layout, narrow SDK, simulated
    paths, unsupported broker reads, sidecar primitives and unverified provider
    integrations.

## Automated Acceptance

Each behavior fix has a regression test reproduced against the prior behavior.
Use the per-task test references in [tasks.md](tasks.md), then run the complete
quality, security and documentation checks from [plan.md](plan.md).

Tests use local fixtures and mock broker HTTP servers. This phase does not send
real orders, publish a package, deploy a service, certify provider integration,
or mark production readiness complete.

## Remaining Product Boundaries

Authenticated IBKR paper qualification, deployment/load evidence, persistent
sidecar networking, actual provider sessions, unsupported contextual CPAPI
operations and real linked bracket support remain separate work in the
[global roadmap](../000-project-roadmap/tasks.md).
