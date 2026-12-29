# Order Preview

Order preview is write-adjacent but still non-executable: the gateway can
validate an intent and produce a preview, but it cannot submit, cancel, approve,
modify, or create a broker-side order.

## CLI

Preview is disabled by default. A local run must opt in explicitly:

```bash
ibkr-agent orders preview \
  --account DU1234567 \
  --symbol AAPL \
  --side buy \
  --quantity 1 \
  --limit-price 100 \
  --currency USD \
  --enable-preview \
  --json
```

Without `--enable-preview`, the command returns `ORDER_PREVIEW_DISABLED`.

## Account mode

CLI and MCP previews require one visible account matching the requested ID.
The gateway uses its reported mode and checks it against any account declaration
in the operator configuration. When the broker omits the mode, declare the
account in exactly one of `paper_trading.allowed_accounts` or
`live_trading.allowed_accounts`. The profile and account ID prefix alone
cannot establish the mode. Missing or conflicting information stops the preview.

For example, a research profile can preview an explicitly selected live account
with trading disabled. Replace the example ID with the intended account.

```yaml
live_trading:
  enabled: false
  allowed_accounts: ["U1234567"]
```

The result includes `account_mode` (`paper` or `live`). The saved mode applies
to every leg of a bracket. Approvals and new submissions require a matching
mode. Recreate previews saved without a mode before requesting an estimate,
approval or new submission. Existing receipts remain available for replay.

## MCP

The MCP registry advertises `ibkr_order_preview` when
`ibkr:orders:preview` is present in the active local scope set or remote bearer
token grant. The tool uses the same validation and risk path as the CLI and
returns a persisted `preview_id` for later approval-bound paper or live flows.
The persisted validated order includes the resolved contract id, symbol, and
asset class so live allowlist checks evaluate the actual previewed instrument.

MCP preview accepts `limit`, `stop`, `stop_limit`, and `trailing_stop`
candidates. Limit candidates require `limit_price`; stop candidates require
`stop_price`; stop-limit candidates require both; trailing-stop candidates
require exactly one positive `trailing_amount` or `trailing_percent` strictly
between 0 and 100. Market candidates remain
refused by the default deterministic policy.

Generic submit, cancel, approve, and modify tool names remain forbidden; use
the explicit preview, paper, and live-gated tools.

### Estimate order impact

Call [`ibkr_order_impact`](agent-analytics.md#order-estimates-and-recovery)
with the same account and an unexpired preview ID. The gateway rechecks the
current account mode before requesting a quote. A direct Client Portal
connection can supply estimated commission and margin changes. The demo
returns the local estimate. The call leaves approval and submission separate.

## Risk Policy

Risk checks are deterministic. The default policy is disabled and therefore
fails closed. Enabled policy checks currently cover account mode, asset class,
positive quantity, fractional quantity, quantity limit, order type, required
price fields for the selected order type, trailing offsets, and estimated
notional. Prices and quantities must be positive, prices must match the
contract trading currency, and policy notional currency must match the order.
Overflow produces a refusal, not a panic or wrapped exposure. Configured
notional limits require an executable limit price; stop/trailing candidates
without one cannot bypass the cap.

The preview is a local estimate; commissions and margin are not broker-provided
in the current normal flow. The standalone preview risk evaluator has no
submission history, quote or approval context. If configured, frequency,
freshness and preview-approval requirements are returned as explicit
`ORDER_*_NOT_EVALUATED` warnings. Treat those controls as unevaluated and perform
the contextual gate separately before any execution.

## Audit

Preview work emits preview-phase audit shapes:

- `order.intent.received`
- `order.risk.checked`
- `order.preview.created`
- `order.preview.refused`

Audit payloads must stay redacted and must not contain broker session material,
tokens, cookies, credentials, sensitive headers, or local secret paths.
