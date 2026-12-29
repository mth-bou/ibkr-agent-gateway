# Order Preview

A preview resolves the instrument, checks the order and saves an expiring
candidate. It grants no approval and sends no order to the broker.

## CLI

Try a day limit order with the embedded demo account.

```bash
ibkr-agent orders preview --account DU1234567 --enable-preview \
  --symbol AAPL --side buy --quantity 1 --limit-price 100 --currency USD --json
```

Expect `account_mode: paper`, a `preview_id` and an estimated cost of USD 100.
The response omits the full ticket. Keep the original request with its
preview ID for review. Omitting `--enable-preview` returns
`ORDER_PREVIEW_DISABLED`. With an installed profile, pass the same `--config`
at every step, including [approval and submission](paper-orders.md#cli).

Use `--time-in-force gtc` to prepare a good-till-cancelled order. The
default is `day`. Both values apply to the broker order after submission.
Preview and approval expiry still apply.

Choose `--order-type limit` (default), `stop`, `stop-limit` or `trailing-stop`.
Use the [price fields](#mcp) below with hyphens in CLI flags. For example,
the following preview uses a 2.5% trail.

```bash
ibkr-agent orders preview --account DU1234567 --enable-preview \
  --symbol AAPL --side sell --quantity 1 --order-type trailing-stop \
  --trailing-percent 2.5 --time-in-force gtc --json
```

## Account mode

Exactly one visible account must match the requested ID. Its reported mode
must agree with any configured declaration. If the broker omits the mode,
declare the account in exactly one of `paper_trading.allowed_accounts` or
`live_trading.allowed_accounts`. Neither the profile nor an ID prefix establishes
the mode. Missing or conflicting evidence stops the preview.

A research profile can preview a live order while trading remains disabled.
Replace the example ID with the intended account.

```yaml
live_trading:
  enabled: false
  allowed_accounts: ["U1234567"]
```

The saved `account_mode` (`paper` or `live`) applies to all legs of a
[bracket](bracket-orders.md). Approvals and new submissions must match it.
Recreate older previews that lack a mode before requesting an estimate,
approval or new submission. Existing receipts remain available for replay.

## MCP

`ibkr_order_preview` requires `ibkr:orders:preview`. For example, use the
[offline paper simulation](mcp-local.md#offline-paper-simulation) to try a
limit order and inspect its receipt. Set `time_in_force` to `day` or `gtc`.
A live change to GTC requires a new GTC preview approved for modification
of the target order.

| Order type | Required price fields |
|---|---|
| `limit` | `limit_price` |
| `stop` | `stop_price` |
| `stop_limit` | Both `limit_price` and `stop_price` |
| `trailing_stop` | One positive `trailing_amount` or a `trailing_percent` strictly between 0 and 100 |

Trailing previews return `estimated_cost: null` with a warning because an
offset alone cannot determine execution cost. A stop or trailing stop cannot
include `limit_price`. Use `stop_limit` to specify a limit.

### Estimate order impact

Call [`ibkr_order_impact`](agent-analytics.md#order-estimates-and-recovery)
with the same account and an unexpired preview ID. This also requires
`ibkr:marketdata:read`. The gateway rechecks the account mode. Direct Client
Portal can estimate commission and margin. The demo returns local cost only.

## Risk policy

The CLI and MCP check the resolved instrument, account mode, quantity, order
type, prices and currency. Market orders, fractional quantities and arithmetic
overflow are refused. Configured notional limits require a limit price.

The standalone SDK risk policy defaults to disabled. The preview evaluator
lacks order history, current quotes and approval context. A warning ending in
`_NOT_EVALUATED` means the corresponding check remains outstanding.

## Audit

Filter the [audit log](audit-log.md) by tool name `ibkr_order_preview`.
CLI success records `order_preview_created`. MCP uses `tool_completed` for
success. Check `tool_denied_scope`, `tool_refused` and `tool_failed` for
unsuccessful calls and inspect their error codes.
