# Paper Orders

Paper orders are the paper-only write workflow. They do not enable live
trading.

## Required Gates

Paper submit, cancel, and modify require:

- explicit paper trading enablement
- a paper account in the allowlist
- paper submit, cancel, or modify scope
- a persisted approval record for submit
- an idempotency key
- audit events for approval, submit, cancel, modify, and lifecycle transitions
- a configured paper writer for broker-side submit/cancel/modify when validating
  against Client Portal Gateway

Paper workflows do not enable live trading. Live submit/cancel/modify use the
separate live-gated commands and MCP tools, with independent config, scope,
approval, risk, kill switch, audit, and paper-to-live gates.

## Writer Selection and Configuration

`--paper-broker` selects `local-candidate` (default simulation), `client-portal`
or `refusing` on CLI submit/cancel and MCP server startup. The default offline
runtime only simulates the fixture account `DU1234567`. An explicit YAML config
keeps paper trading disabled unless enabled and allowlisted there; request
arguments and `--enable-paper` cannot add an account to that allowlist.

To qualify the real paper adapter, merge the following into a config using
`broker.backend: client_portal_gateway`, the intended audit database/key, and
the required paper/approval scopes:

```yaml
paper_trading:
  enabled: true
  allowed_accounts: [DU1234567]
```

Submit through that adapter after creating the matching preview/approval:

```bash
ibkr-agent --config <paper-config.yaml> orders submit \
  --account DU1234567 \
  --approval-id <approval_id> \
  --idempotency-key paper-broker-submit-001 \
  --enable-paper \
  --paper-broker client-portal \
  --json
```

A served MCP runtime uses the same selected writer and deployment-owned policy:

```bash
ibkr-agent --config <paper-config.yaml> mcp serve --transport stdio --paper-broker client-portal
```

Individual MCP submit/cancel/modify use that selection. Real paper brackets are
refused before networking because a broker-native linked group adapter has not
been delivered. Local-candidate grouped simulation remains available. A writer
contract test with a mock server is not authenticated IBKR paper qualification.

## CLI

Create a local approval record:

```bash
ibkr-agent approvals create \
  --account DU1234567 \
  --preview-id <preview_id> \
  --ttl-seconds 300 \
  --json
```

Submit a paper order candidate:

```bash
ibkr-agent orders submit \
  --account DU1234567 \
  --approval-id <approval_id> \
  --idempotency-key paper-submit-001 \
  --enable-paper \
  --json
```

Cancel a paper order candidate:

```bash
ibkr-agent orders cancel \
  --account DU1234567 \
  --broker-order-id paper-order-local \
  --idempotency-key paper-cancel-001 \
  --enable-paper \
  --json
```

Without `--approval-id`, paper submit returns `PAPER_APPROVAL_REQUIRED`.
Approvals are bound to one persisted preview and are reserved exclusively
before the writer is called, including concurrent requests with different keys.
The receipt and approval consumption are committed atomically after a
successful submit; reuse with a fresh idempotency key returns
`APPROVAL_CONSUMED`.
Without `--enable-paper`, paper submit and cancel return a typed disabled
refusal. Approval and idempotency records are persisted in the configured audit
SQLite database so replays remain stable across CLI invocations.

The CLI defaults to `LocalCandidatePaperWriter` for offline smoke tests.
Select `--paper-broker client-portal` with the explicit enabled config above to
use `ClientPortalPaperWriter`. Selecting it against a fake backend refuses.
`--paper-broker refusing` refuses writes for negative checks. Local-candidate
identifiers do not prove IBKR accepted an order.

## MCP

The MCP registry advertises explicit paper tools when their scopes are present
in the active local scope set or remote bearer token grant:

| Tool | Scope |
|------|-------|
| `ibkr_paper_order_submit` | `ibkr:orders:paper:submit` |
| `ibkr_paper_order_cancel` | `ibkr:orders:paper:cancel` |
| `ibkr_paper_order_modify` | `ibkr:orders:paper:modify` |

Paper submit still requires a persisted approval for a preview, an idempotency
key, and paper trading enablement. Paper cancel requires an idempotency key and
paper cancel scope. Paper modify requires `account_id`, `broker_order_id`,
`idempotency_key`, and at least one bounded change (`quantity`, `limit_price`,
`stop_price`, `time_in_force`, `trailing_amount`, or `trailing_percent`).
Generic `ibkr_order_submit`, `ibkr_order_cancel`, `ibkr_order_modify`, and
`ibkr_order_approve` remain forbidden.

### Client Portal Modification

CLI/MCP Client Portal writers persist complete successfully submitted tickets
in the workflow SQLite database, bound to the gateway URL and account. A
modification sends a flat complete ticket, preserves the original `cOID`,
contract, side, order type and currency, and applies only compatible positive
bounded changes. The operation idempotency key remains local to the workflow.

Only recorded, confirmed tickets can be modified. Orders submitted outside the
gateway, historical orders without a ticket and uncertain recovered submits
refuse modification. Use one gateway workflow database and avoid editing the
same order externally: the stored ticket does not detect external changes.
Keep the gateway URL and audit HMAC key stable across restarts.

A durable per-ticket reservation prevents concurrent modifications. Confirmed
`Submitted`, `PreSubmitted` or `Modified` responses update the stored ticket.
Pending modifications, warnings requiring confirmation, malformed responses,
broker refusals and transport failures keep it reserved. Modification warnings
are not automatically confirmed. Cancellation blocks further modification,
including when its response is lost. Reconcile these cases at IBKR; no automatic
unlock or blind retry is performed. Status reads remain available.

## Idempotency

Paper submit/cancel/modify requests must include idempotency keys. Replaying the same
key with the same canonical request is treated as replay. Reusing the same key
with a different request is refused with `PAPER_IDEMPOTENCY_CONFLICT`.
Before the broker writer is called, the gateway stores a pending idempotency
record. If the process crashes before the final receipt is recorded, the same
key refuses retry until recovery resolves the pending broker-side state.
At startup, recovery looks for broker evidence matching both the exact account
and the original idempotency key sent to IBKR as `cOID`. A missing order in a
bounded broker view does not prove absence: the pending key and reserved
approval remain blocked. Cancel/modify outcomes cannot be inferred solely from
the current order state and remain unresolved when acceptance is uncertain.
Never delete pending state just to retry an ambiguous broker write.

## Broker Response Mapping

Paper writer receipts drive the persisted lifecycle status rather than fixed
values. Paper submit maps `Rejected`/`Refused`/`Inactive` broker statuses to
`Refused`; paper cancel and modify refuse with `BROKER_RESPONSE_INVALID` when
the broker did not accept the request and the broker-reported status is not
terminal. Successful order workflow completion (idempotency record, live
reconciliation backlog when applicable, and approval consumption) is committed
in a single SQLite transaction, so a crash window cannot leave an approval in
`Approved` state after a successful submit.

A cancellation acknowledgement without terminal broker status returns
`pending_cancel`. Check the broker status separately. A replay returns the
original receipt, including its original pending status.
