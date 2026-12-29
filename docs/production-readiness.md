# Production Readiness

Use this checklist for each installation. Record the version, environment,
test date, result and a reference to redacted evidence. Mark optional
transports as inapplicable when unused. Keep broker writes disabled until
the corresponding workflow has been reviewed.

## Current capability and evidence

Local tests exercise fixtures, mock Client Portal responses, protocol
contracts and processes. Record actual broker access, client sessions and
deployment checks independently. The [tool registry](mcp-local.md#tool-registry)
lists backend support. Permissions, subscriptions and session state determine
what a particular account can use.

## Local acceptance before deployment

- [ ] Run the [local checks](testing.md). Record the commit and artifact.
  Verify remote CI and the installed binary separately.
- [ ] Check file permissions, stable [profile keys](package-operations.md#profile-key-files)
  and SQLite storage. Verify the [audit chain and export](audit-log.md#review-and-export)
  against the correct database. Test restart, retention and storage failures.
- [ ] Practice [backup and quarantined restoration](package-operations.md)
  to a new file. Check available disk space and the recovery procedure.
- [ ] For an [embedded SDK](public-api.md), verify host authorization,
  approval coordination, durable state and shutdown behavior. The in-memory
  idempotency store loses its contents on restart.
- [ ] For each MCP client, record [discovery and tool calls](provider-compatibility.md)
  under the intended permissions. Local stdio requires no OAuth service.

## Broker read qualification

- [ ] Sign in manually to [Client Portal Gateway](ibkr-client-portal-gateway.md)
  and run `doctor` with the intended profile. The `health` command checks only
  process liveness.
- [ ] Verify [authenticated reads](broker-qualification.md) against IBKR.
  Check the selected account, contract, currencies, data subscriptions and
  dates. Test missing, expired and unavailable sessions.

## Preview and financial controls

- [ ] Review the [account mode](order-preview.md#account-mode), resolved
  contract and risk warnings. Use [order impact](agent-analytics.md#order-estimates-and-recovery)
  for separate broker estimates. A local preview cannot authorize submission.
- [ ] Check `market_data.max_snapshot_age_seconds`, `allow_delayed`,
  `stale_policy` and `missing_timestamp_policy` for reads. Live execution
  independently checks the contract, currency, prices and source and receipt
  timestamps. Delayed, stale, future or crossed quotes fail these checks.
- [ ] Check [session limits](live-runbook.md#session-budgets) after restart.
  Notional caps require a limit price and known exposure in the policy
  currency. Unknown historical exposure blocks capped trading.

## Paper qualification

- [ ] Complete the [paper cycle](broker-qualification.md#paper-cycle)
  with the Client Portal paper writer. Match submission, status, modification
  and cancellation against broker records.
- [ ] Exercise rejected replies, session expiry, lost responses and restarts.
  Client Portal warnings requiring confirmation stop the workflow. The
  adapter sends no confirmation. Reconcile uncertain outcomes before retrying.

## Remote MCP qualification

- [ ] Check the actual [HTTPS proxy and OAuth issuer](remote-mcp-oauth.md).
  Verify discovery, token rejection, scope filtering and audit availability.
  Run the [deployment diagnostic](provider-compatibility.md#deployment-diagnostic)
  separately from a client session.
- [ ] Exercise connection limits, slow clients, quotas, disconnected responses
  and shutdown under representative load. Verify broker keepalive and live
  reconciliation on the installed service.

## Sidecar qualification

- [ ] Verify [private relay access](sidecar-relay.md), role separation,
  manual login, reconnect after interruption, durable revocation and
  recovery of the separate pairing database. Check both service hosts.

## Live qualification

- [ ] Complete the [paper-to-live checklist](paper-to-live.md) and review
  [writer selection and limits](live-runbook.md) with the operator.
  Verify account allowlists, live approvals, audit retention and the policy ID.
- [ ] Rehearse [incident response](incident-review.md). Confirm that the
  running server observes the closed kill switch across restarts. Inspect
  existing broker orders independently.
- [ ] Keep [linked brackets](bracket-orders.md) in simulation. The bundled
  Client Portal writer cannot submit broker-native linked legs.

## Publication

Follow the [packaging checks](testing.md#packaging). Inspect the archive for
private configuration, credentials and build artifacts. Distribution of a
release grants no broker permissions.
