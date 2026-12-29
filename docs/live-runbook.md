# Live Trading Runbook

Live trading is an operator-controlled mode. It is not enabled by default and
must be reversible at runtime through the kill switch.

## Enablement

`ibkr-agent init --backend client-portal --profile live` generates a disabled
template. Its MCP client entry explicitly uses `--live-broker refusing`.
Keep it until the enablement checks and broker qualification are complete.
Selecting `--live-broker client-portal` is a separate operator action.
The `local-candidate` writer returns simulated receipts, including cancellations.

1. Complete `docs/paper-to-live.md`.
2. Configure `live_trading.enabled: true`.
3. Add only intended live accounts to `live_trading.allowed_accounts`.
4. Configure a complete `live_trading.limit_policy` and set
   `live_trading.risk_policy_id` to exactly its `policy_id`. The CLI does not
   invent a policy from an id. Supply explicit allowed symbols/asset classes,
   positive quantity/frequency/session bounds, quote age and price collar.
   Keep order/session notional caps in the same currency as traded instruments.
   See the commented schema in `config/local.example.yaml`.
5. Set `live_trading.paper_to_live_checklist_acknowledged: true`.
6. Set `safety.live_trading_enabled: true`.
7. Confirm audit retention keeps immutable live write events for at least 2555
   days and requires export before purge.

## Session budgets

The default session covers retained receipts across restarts. An operator can
set `live_trading.limit_policy.session_limit.reset_daily_utc: true` to count
reservations from midnight UTC. The rolling frequency window continues across
midnight. A cancellation consumes no submission budget. A modification counts
as another order. Unknown or incompatible historical exposure blocks bounded
trading for the affected session.

## Approval scope

Local `approvals create` defaults to paper. A live decision requires the enabled,
allowlisted account and exactly one explicit option. Use `--live-submit` for a new
order or `--live-bracket` for a leg of a persisted group, both with
`ibkr:orders:live:submit`. Use `--live-modify <broker-order-id>` with
`ibkr:orders:live:modify` for an exact replacement preview. The CLI records
the shared `local-user` identity. Restrict CLI and database access accordingly. MCP-created and legacy approvals are paper only.
No broker warning is confirmed automatically. Reconcile uncertain outcomes
before any new submission.

## Durable Kill Switch

Use the same config/database and audit HMAC key as the running server:

```bash
ibkr-agent --config <live-config.yaml> kill-switch status --json
ibkr-agent --config <live-config.yaml> kill-switch close --reason "operator incident" --json
ibkr-agent --config <live-config.yaml> kill-switch open --reason "review complete" --json
```

Status requires `ibkr:health:read`, opening requires
`ibkr:orders:live:submit`, and closing requires `ibkr:orders:live:cancel`.
Opening also requires live configuration to be enabled. Each live CLI/MCP call
reads the shared SQLite state, so a close is observed by subsequent calls
without restarting the server. A new database defaults closed. MCP startup
preserves the gate. The deprecated `--open-live-kill-switch` flag is refused
outside describe-only mode. Control commands skip order recovery and broker
polling. Preserve the database across restarts. A close cannot recall a write
already in flight.

The former order-command `--open-kill-switch` flag is deprecated and refused
with `CONFIG_INVALID`. Open the durable gate through `kill-switch open`
explicitly after review; passing a submit/cancel flag cannot override a prior
operator close.

## Emergency Disable

Close the live kill switch immediately when an unexpected order, policy gap,
broker session issue, audit failure, or operator uncertainty appears. A closed
kill switch refuses live submit, cancel, modify, and bracket submit before
broker execution. This blocks future gateway writes; it does not recall an
in-flight request or cancel broker orders already accepted. Check open orders
and resolve urgent broker actions directly through the IBKR operator interface
when gateway writes are blocked.

After emergency disable:

- keep audit storage intact
- record the operator, timestamp, reason, request ids, account id hash, and
  affected broker order ids
- stop provider or MCP clients that initiated the flow
- review the last successful preview, approval, submit, cancel, modify, bracket,
  and audit events
- reopen live trading only after limits, scopes, approvals, and audit have been
  verified again

## Broker Outcomes

Live submit/modify preserve terminal `Filled`, `Cancelled` and `Refused`
broker outcomes instead of presenting every receipt as submitted/open. Rejected,
refused or inactive receipts do not consume a positive execution-notional
budget. Inspect the persisted lifecycle status and broker order id; a returned
MCP/CLI result is not by itself evidence of an accepted working order.

## Live Modify

`ibkr_live_order_modify` is a bounded adjustment path for existing broker
orders. It avoids cancel-and-resubmit races, but it is still a live write: the
handler requires the live modify scope, enabled live config, allowlisted
account, open kill switch, audit availability, and acknowledged paper-to-live
checklist. The MCP payload carries only `account_id`, `broker_order_id`,
`approval_id`, `preview_id`, `idempotency_key`, and bounded changes. The
approval must reference the replacement preview loaded by the server; modify
requests without that approval path fail before the writer boundary. Empty
modify requests are also rejected before pending idempotency state is written.

## Live Bracket

`ibkr_live_bracket_order_submit` is an MCP-only grouped write for parent,
take-profit, and stop-loss legs. It requires approved server-persisted previews
for all three legs and rejects approvals mixed from different bracket preview
groups. It evaluates live limits per leg, inserts durable pending idempotency
state before the writer boundary, and reserves all three approvals exclusively.
Successful completion records the result and consumes approvals atomically.
The bundled Client Portal writer does not implement broker-native linked
brackets, so real bracket submission is refused before any independent leg is
sent. Local-candidate group writers remain useful for simulated workflow tests.
A stop-loss leg without a limit price also refuses a configured notional cap;
do not remove a real policy cap simply to make that workflow pass.

## Incident Review Template

- Incident timestamp:
- Operator:
- Account id hash:
- Tool name:
- Request id:
- Approval id:
- Idempotency key:
- Broker order id:
- Kill switch state before incident:
- Kill switch state after incident:
- Live limit policy id:
- Refusal or execution status:
- Audit event ids:
- Root cause:
- Follow-up changes:
