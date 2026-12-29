# Incident Review

## Immediate actions

1. Stop clients repeating unsafe requests. For possible live exposure,
   [close the kill switch](live-runbook.md#durable-kill-switch) using the
   affected gateway's configuration. Check outstanding orders directly with
   IBKR. Closing the switch cannot recall requests in flight or cancel orders.
2. Preserve the workflow database and key. Take a
   [state backup](package-operations.md#complete-state-backup) before recovery.
   Retain [recent audit records](audit-retention.md#backup) and any older
   archived evidence covering the incident.
3. Reconcile uncertain outcomes with broker records before any new submission.
   Keep the original idempotency keys and receipts.

## Review template

| Record | Include |
|---|---|
| Context | Incident ID, UTC interval, gateway version, topology, affected tools and impact |
| Evidence | Request and audit event IDs, account hashes, approval IDs, idempotency keys, stable error codes |
| Decisions | Expected and observed results, kill switch state before and after, broker reconciliation |
| Follow-up | Cause, redacted replay fixture, corrective actions, owner and due date |

## Replay expectations

Replay with synthetic or redacted data and explicit expected decisions.
Exclude secrets, raw account identifiers, local paths and live broker
dependencies. Keep incident records private.
