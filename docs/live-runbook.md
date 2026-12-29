# Live Trading Runbook

For an unexpected order or operational fault, go directly to
[Emergency disable](#emergency-disable).

## Enablement

Prepare a separate Client Portal profile. Add `--base-url` or `--ca-file`
to `init` if required. The generated profile starts disabled and its MCP
entry selects `--live-broker refusing`.

```bash
LIVE_CONFIG="$HOME/.ibkr-live/gateway.json"
ibkr-agent init --directory "$HOME/.ibkr-live" --non-interactive \
  --backend client-portal --profile live
ibkr-agent --config "$LIVE_CONFIG" doctor
ibkr-agent --config "$LIVE_CONFIG" accounts list --json
ibkr-agent --config "$LIVE_CONFIG" kill-switch status --json
```

1. Confirm the selected account in IBKR. Add only intended account IDs to
   `live_trading.allowed_accounts`. Preserve the profile's SQLite database
   and audit key for all operations.
2. Configure an enabled `live_trading.limit_policy`. Set `risk_policy_id` under
   `live_trading` to its exact `policy_id`. Review the schema in
   `config/local.example.yaml`. Set allowed symbols and asset classes, quantity,
   frequency, session limits, quote age and price collar. Match order and
   session notional currencies to the instruments.
3. Complete the [pre-activation checklist](paper-to-live.md#before-enabling-live-trading).
   Keep the switch closed. Set `live_trading.paper_to_live_checklist_acknowledged`,
   `live_trading.enabled` and `safety.live_trading_enabled` to `true` together.
   Restart services to reload configuration and verify the switch again.
4. Follow [controlled activation](paper-to-live.md#controlled-activation).
   Selecting `--live-broker client-portal` permits broker calls once all checks
   pass. Outside the fake backend, omitting this option selects `refusing`.
   Explicit `local-candidate` calls simulate writes, including cancellations.

Check `simulation` and `broker_submitted` on each receipt. A simulated
`cancelled` status has no effect at IBKR. Replays retain the original writer
information. A null value means the origin could not be established.

## Session budgets

The default session covers retained receipts across restarts. Set
`live_trading.limit_policy.session_limit.reset_daily_utc` to `true` to count
reservations from midnight UTC. The rolling frequency window continues across
midnight. A modification counts as another order. Cancellation consumes no
submission budget. Unknown historical exposure blocks bounded trading.

## Approval scope

Use the same enabled profile for the preview and decision. The following
Bash example prepares a day limit order without submitting it.

```bash
read -r -p "Verified live account ID " LIVE_ACCOUNT
read -r -p "Stock symbol " SYMBOL
read -r -p "Limit price in USD " LIMIT_PRICE
ibkr-agent --config "$LIVE_CONFIG" orders preview --enable-preview \
  --account "$LIVE_ACCOUNT" --symbol "$SYMBOL" --side buy \
  --quantity 1 --currency USD --limit-price "$LIMIT_PRICE" --json
```

Verify the account, instrument and terms in the original request. Check
`account_mode: live`, estimated cost, warnings and expiry in the response.
Only an authorized operator should approve the returned ID. Create a fresh
preview if the original request cannot be verified.

```bash
read -r -p "Reviewed live preview ID " LIVE_PREVIEW_ID
ibkr-agent --config "$LIVE_CONFIG" approvals create --live-submit \
  --account "$LIVE_ACCOUNT" --preview-id "$LIVE_PREVIEW_ID" --json
```

Use the returned `approval_id` as `LIVE_APPROVAL_ID` for one
[new submission](tools.md#live-gated-candidates).
A replacement requires `--live-modify` with the exact broker order ID and
`ibkr:orders:live:modify`. Each simulated bracket leg requires `--live-bracket`.
New orders and bracket legs require `ibkr:orders:live:submit`.
MCP-created approvals and CLI approvals without a live option are paper only.
Restrict local CLI and database access because the CLI records `local-user`.

## Durable kill switch

New databases start closed. Every live write reads the shared switch. Changes
persist across restarts. Use the same configuration as the running server.

| Operation | Scope | Requirement |
|---|---|---|
| `kill-switch status` | `ibkr:health:read` | Read current state |
| `kill-switch close` | `ibkr:orders:live:cancel` | Operator reason |
| `kill-switch open` | `ibkr:orders:live:submit` | Enabled live configuration and operator reason |

Only after explicit authorization, run
`ibkr-agent --config "$LIVE_CONFIG" kill-switch open --reason "$REASON"`
with a recorded reason. Verify the resulting state. Startup and order flags
cannot override a previous close.

## Emergency disable

Set `LIVE_CONFIG` to the affected service's configuration.

```bash
ibkr-agent --config "${LIVE_CONFIG:?Set LIVE_CONFIG}" kill-switch close --reason "Operator incident"
ibkr-agent --config "$LIVE_CONFIG" kill-switch status --json
```

Closing blocks subsequent gateway writes **including cancellations**.
Requests already in flight and orders accepted by IBKR can still execute.
Inspect and manage urgent orders directly at IBKR. Stop affected clients,
preserve storage and complete an [incident review](incident-review.md).
Reopen only after verifying limits, permissions, approvals and audit state.

## Broker outcomes

Check the persisted status and broker order ID against IBKR. A successful
call can report a filled, cancelled or refused order. The gateway never
confirms broker warnings automatically. Reconcile ambiguous outcomes before
a new submission.

## Live modify

`ibkr_live_order_modify` requires a replacement preview and approval covering
the resulting ticket, a fresh idempotency key and compatible changes. The
[stored ticket requirements](paper-orders.md#client-portal-modification)
also apply to Client Portal live modifications.

## Live bracket

The bundled Client Portal writer cannot submit linked brackets.
See [bracket orders](bracket-orders.md) for simulation limits.
