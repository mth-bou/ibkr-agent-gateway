# Broker and Paper Qualification

Record evidence for each gateway version, application revision, account and
transport. This procedure covers reads and individual paper orders. Live
trading and linked brackets require separate evaluation.

## Prerequisites

Complete a manual paper login in [Client Portal Gateway](ibkr-client-portal-gateway.md).
Select the intended account at IBKR. Keep session material outside gateway
configuration. Check local network access from the process running
`ibkr-agent`, especially across Windows and WSL. Keep Client Portal private.

## Reads

A separate `research` profile allows market data and order reads with
submission disabled. Use the same URL and certificate settings planned for
paper testing. Add `--base-url` or `--ca-file` to `init` as required.

```bash
READ_CONFIG="$HOME/.ibkr-broker-check/gateway.json"
ibkr-agent init --non-interactive --directory "$HOME/.ibkr-broker-check" \
  --backend client-portal --profile research
ibkr-agent --config "$READ_CONFIG" doctor
ibkr-agent --config "$READ_CONFIG" accounts list --json
```

Confirm the session and intended paper account before continuing.

```bash
read -r -p "Verified paper account ID " PAPER_ACCOUNT
ibkr-agent --config "$READ_CONFIG" account summary --account "$PAPER_ACCOUNT" --json
ibkr-agent --config "$READ_CONFIG" positions list --account "$PAPER_ACCOUNT" --json
ibkr-agent --config "$READ_CONFIG" orders list --account "$PAPER_ACCOUNT" --json
ibkr-agent --config "$READ_CONFIG" contracts resolve AAPL --asset-class stock --currency USD --json
```

Use the resolved contract ID to check a quote.

```bash
read -r -p "Resolved contract ID " CONTRACT_ID
ibkr-agent --config "$READ_CONFIG" market snapshot --contract-id "$CONTRACT_ID" --json
```

Compare account, holdings, currency, instrument, quote timestamps and data
status with IBKR. Record missing entitlements. Order reads initialize the
trading context and refuse a different selected account.

## Paper cycle

1. Follow [Client Portal setup](paper-orders.md#client-portal-setup) and
   the [CLI sequence](paper-orders.md#cli) through submission. Keep that
   paper database and key across process restarts.
2. Confirm the broker order ID and status at IBKR. For a known completed
   request, restart and replay the identical submission with its original
   key. Check that IBKR shows no additional order.
3. For an open ticket, test [modification](paper-orders.md#client-portal-modification)
   with the generated paper MCP entry and a new key. Check the resulting
   broker ticket. Cancel the open order and verify cancellation or fills.
4. Verify completed receipts after restart. Run `doctor` with the paper
   configuration to check the audit chain. Use a separately authorized
   [audit profile](audit-log.md) on the same database and key for exports.

## Failures and recovery

Exercise failures only in an isolated paper environment.

| Scenario | Expected observation |
|---|---|
| Session expires | Refusal until manual login |
| Wrong account, missing scope or disabled trading | No broker write |
| Rejection or confirmation prompt | No automatic confirmation |
| Submit response lost | Recovery needs matching account and original `cOID` |
| Order absent from a partial snapshot | Pending key and approval stay reserved |
| Uncertain modify or cancel | Further action requires reconciliation at IBKR |

Never issue fresh keys to bypass [pending state](paper-orders.md#idempotency).
For broker request formats see [modification](https://ibkrcampus.eu/docs/web-api/trading/orders/modifying-orders)
and [cancellation](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/orders/cancel-order).

## Evidence

Record UTC timestamps, revisions, gateway version, account hash, transport,
broker IDs and statuses, replay counts and recovery outcomes. Keep credentials,
cookies and raw account responses out of versioned records. Distinguish reads,
paper orders, restarts and failure cases. Only exercised operations qualify.
