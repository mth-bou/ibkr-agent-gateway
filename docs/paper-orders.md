# Paper Orders

For an offline exercise, use the [paper simulator](mcp-local.md#offline-paper-simulation).
The following workflow sends orders to **IBKR paper trading**. Keep live
trading disabled. Use one profile, SQLite database and audit key throughout.

## Client Portal setup

Sign in to Client Portal Gateway with the paper account and
[verify broker access](broker-qualification.md#reads). The Bash examples
use a new directory. Add `--base-url` or [`--ca-file`](ibkr-client-portal-gateway.md#troubleshooting)
to `init` if needed.

```bash
read -r -p "Paper account ID (DU…) " PAPER_ACCOUNT
PAPER_CONFIG="$HOME/.ibkr-paper/gateway.json"
ibkr-agent init --directory "$HOME/.ibkr-paper" --non-interactive \
  --backend client-portal --profile paper --paper-account "$PAPER_ACCOUNT"
ibkr-agent --config "$PAPER_CONFIG" doctor
ibkr-agent --config "$PAPER_CONFIG" accounts list --json
```

Stop on any error or account mismatch. This preset enables paper trading
for the selected account. Its generated MCP entry selects the
`client-portal` writer. Import it only when broker paper writes are intended.

## CLI

Verify the chosen USD stock, limit price and quantity before previewing.

```bash
read -r -p "Stock symbol " SYMBOL
read -r -p "Limit price in USD " LIMIT_PRICE
ibkr-agent --config "$PAPER_CONFIG" orders preview --enable-preview \
  --account "$PAPER_ACCOUNT" --symbol "$SYMBOL" --side buy \
  --quantity 1 --currency USD --limit-price "$LIMIT_PRICE" --json
```

Check the estimated cost, warnings and expiry. Require `account_mode: paper`.
If the ticket is correct, approve the returned `preview_id` before it expires.

```bash
read -r -p "Reviewed preview ID " PREVIEW_ID
ibkr-agent --config "$PAPER_CONFIG" approvals create --account "$PAPER_ACCOUNT" \
  --preview-id "$PREVIEW_ID" --ttl-seconds 300 --json
```

Use the returned `approval_id` and record a unique key for this submission.
**This step sends a paper order.**

```bash
read -r -p "Approval ID " APPROVAL_ID
read -r -p "New submission key " SUBMIT_KEY
ibkr-agent --config "$PAPER_CONFIG" orders submit --enable-paper \
  --paper-broker client-portal --account "$PAPER_ACCOUNT" \
  --approval-id "$APPROVAL_ID" --idempotency-key "$SUBMIT_KEY" --json
```

Check the receipt's `status` and `broker_order_id` against IBKR. Cancel only
the intended open order, with a separate key.

```bash
read -r -p "Open broker order ID " ORDER_ID
read -r -p "New cancellation key " CANCEL_KEY
ibkr-agent --config "$PAPER_CONFIG" orders cancel --enable-paper \
  --paper-broker client-portal --account "$PAPER_ACCOUNT" \
  --broker-order-id "$ORDER_ID" --idempotency-key "$CANCEL_KEY" --json
ibkr-agent --config "$PAPER_CONFIG" orders status --account "$PAPER_ACCOUNT" \
  --broker-order-id "$ORDER_ID" --json
```

CLI and MCP default to `refusing` outside the fake backend. Selecting
`--paper-broker local-candidate` simulates writes and returns
`simulation: true` and `broker_submitted: false`, including on replay.
The `--enable-paper` flag cannot grant a missing permission or add an
account to the allowlist.

## MCP

Discovering [paper write tools](mcp-local.md#tool-registry) requires enabled
paper trading and the operation's scope. Use `account_id` and a distinct `idempotency_key`
for each write. Submission takes an `approval_id`. Cancellation and
modification take a single `broker_order_id`. See [approval decisions](provider-approval-ux.md)
and [bracket limitations](bracket-orders.md).

### Client Portal modification

`ibkr_paper_order_modify` requires at least one compatible change to
`quantity`, `limit_price`, `stop_price`, `time_in_force`, `trailing_amount` or
`trailing_percent`. Client Portal cancel and modify require positive numeric
order IDs. Bulk selectors are refused.

Modification uses a complete confirmed ticket stored by the gateway for
the same account and URL. It preserves the original `cOID`, instrument, side,
order type and currency. External edits can make the stored ticket stale.
Orders without a recorded ticket cannot be modified.

A reservation prevents concurrent changes. Confirmed `Submitted`,
`PreSubmitted` or `Modified` responses update the ticket. Pending responses,
warnings, rejections and ambiguous failures keep it reserved. Cancellation
blocks further changes even if the response is lost or a prior submission
or modification is acknowledged later. Only a proven failure before dispatch
releases that particular cancellation attempt. Reconcile uncertain outcomes
at IBKR.

## Idempotency

The gateway reserves the approval and records a pending key before dispatch.
It saves the receipt and consumes the approval in one transaction on
completion. The identical completed request replays the original receipt.
Changing the request under that key returns `PAPER_IDEMPOTENCY_CONFLICT`.
Reusing a consumed approval with a new key returns `APPROVAL_CONSUMED`.

Recovery requires broker evidence matching both the account and original
submit key (`cOID`). Absence from a bounded result proves nothing. An
uncertain submission keeps the key and approval reserved. An order's current
state alone cannot resolve an uncertain cancel or modify. Preserve pending
records and [reconcile before retrying](broker-qualification.md#failures-and-recovery).

## Broker response mapping

Rejected, refused or inactive submissions map to `refused`. A cancellation
acknowledgement can return `pending_cancel`. Use a fresh status read to
check the outcome. Replaying a receipt preserves its original status.
A warning requiring confirmation never triggers automatic acceptance.
