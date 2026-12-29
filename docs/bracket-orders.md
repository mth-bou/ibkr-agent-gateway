# Bracket Orders

A bracket combines a limit entry, a take-profit limit and a stop-loss stop.
The gateway stores the three legs together. The bundled Client Portal writer
cannot establish broker-native parent/child or OCA linkage. **Grouped
submission is simulation only.** Independent orders can execute separately.

## Preview

Try `ibkr_bracket_order_preview` with the following MCP arguments on a demo
profile that grants `ibkr:orders:preview`.

```json
{
  "account_id": "DU1234567",
  "symbol": "AAPL",
  "side": "buy",
  "quantity": "1",
  "entry_limit_price": "100",
  "take_profit_limit_price": "110",
  "stop_loss_stop_price": "95",
  "currency": "USD"
}
```

The result contains the [account mode](order-preview.md#account-mode) and
the `parent`, `take_profit` and `stop_loss` previews. Each has its own ID.

## Simulated submission

In addition to the [required scopes](mcp-local.md#tool-registry), discovery
depends on backend and settings.

- `ibkr_paper_bracket_order_submit` requires enabled paper trading and
  `--paper-broker local-candidate`.
- `ibkr_live_bracket_order_submit` appears only on a fake backend with active
  live settings and matching policy. The generated Client Portal live profile
  excludes it. Each leg contributes to the rate and session limits before
  dispatch. A stop without a limit price fails a configured notional cap.
  Preserve production limits.

Supply `account_id`, a unique `idempotency_key` and three matching approval IDs
(`parent_approval_id`, `take_profit_approval_id`, `stop_loss_approval_id`).
The gateway verifies all three previews belong to the same stored group,
account and mode. It reserves all approvals before dispatch and consumes
them atomically with the completed receipt. An identical completed request
replays that receipt. Completion requires three distinct broker order IDs.
A single matching leg during recovery leaves the group unresolved and its
approvals reserved. Reconcile all legs before taking further action.
