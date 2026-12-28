# Broker and Paper Qualification

Qualify the exact gateway version, account, application revision and transport.
Local fixtures and process tests do not establish an authenticated IBKR session.
Live trading and broker-native brackets are outside this procedure.

## Prerequisites

Start Client Portal Gateway and complete its manual paper login. Select the
intended paper account at IBKR. Keep broker credentials and cookies outside
the application config. Windows and WSL have separate network boundaries;
verify reachability from the process running `ibkr-agent`. Do not expose the
broker gateway publicly to obtain connectivity.

Use a private CLI YAML file with an explicit `client_portal_gateway` backend,
the reachable HTTPS base URL, a persistent audit database and stable audit
HMAC key from the configured environment variable. See
[backend modes](developer-guide.md#backend-modes). HTTPS requires certificate verification.
A private [loopback CA](ibkr-client-portal-gateway.md) applies only to local connections.
Initial read qualification requires no paper or live write enablement.

## Reads

Run each command with `--config <paper-config.yaml> --json`:

```text
ibkr-agent backend status
ibkr-agent accounts list
ibkr-agent account summary --account <paper-account>
ibkr-agent positions list --account <paper-account>
ibkr-agent contracts search <symbol> --asset-class stock --currency <currency>
ibkr-agent market snapshot --contract-id <resolved-contract-id>
ibkr-agent orders list --account <paper-account>
```

Require a usable session, the intended account, matching contract/currency,
and explicit market-data freshness/entitlement status. Confirm results against
IBKR. Orders initialize the trading context and refuse a different selected
account; the application does not switch accounts automatically. Missing
entitlements or unsupported capabilities are recorded as limitations.

## Paper Cycle

Enable `paper_trading.enabled`, allowlist only the intended `DU` account, and
grant the preview, approval and individual paper operation scopes. Keep live
trading disabled. Use [paper orders](paper-orders.md) for configuration and
writer selection. Every CLI invocation uses the same config/database/key.

1. Choose a stock contract, quantity and limit price for the paper exercise.
   Create `orders preview --enable-preview` with explicit account, symbol,
   side, quantity, currency and limit price. Inspect the non-executable result.
2. Create `approvals create` for that account and preview. Inspect the approved
   ticket before submitting with `orders submit --enable-paper --paper-broker
   client-portal`, its approval ID and a unique idempotency key.
3. Save the broker-generated ID and verify `orders status --account ...
   --broker-order-id ...` against IBKR. HTTP success alone is insufficient.
4. Restart the CLI or MCP process using the same database/key. Replay the
   original submission key and verify no additional order appears at IBKR.
5. Use `ibkr_paper_order_modify` through MCP started with `--paper-broker
   client-portal`. Provide the same account/broker ID, a new idempotency key
   and one compatible bounded change. Verify its actual ticket/status at IBKR.
6. Cancel using `orders cancel --enable-paper --paper-broker client-portal`
   with the same account/broker ID and a new key. Verify terminal cancellation
   or any partial/full fill directly at IBKR; a pending cancel is not final.
7. Restart and replay completed operations. Verify the audit chain using
   `audit verify` and retain the associated export privately.

Client Portal cancel/modify accept positive numeric single-order IDs only;
bulk selectors are refused. Modification requires a complete confirmed ticket
recorded by this gateway. Its original `cOID` and unchanged fields are retained.
Use one workflow database and avoid external edits to that order. See
[modification limits](paper-orders.md#client-portal-modification).

## Failures and Recovery

| Scenario | Required observation |
|----------|----------------------|
| Session expiry/disconnection | Typed refusal; manual login remains external |
| Wrong account, scope or disabled paper policy | Refusal before an order write |
| Broker rejection or confirmation prompt | Record actual response/status; never infer execution from HTTP 200 |
| Lost submit response or process interruption | No blind resend; recovery requires exact account and original `cOID` evidence |
| Missing order in a bounded snapshot | Pending submission and approval remain reserved |
| Lost modify/cancel response | Idempotency remains blocked; reconcile at IBKR |
| Pending or unconfirmed modification | Complete ticket remains reserved; no automatic warning confirmation or unlock |

Exercise response-loss and interruption scenarios in an isolated paper test
environment. Do not induce competing broker sessions or repeatedly send fresh
keys to bypass an uncertain outcome. Unknown orders and uncertain recovered
submissions cannot be modified using an invented ticket.

## Evidence

Record UTC timestamps, revision/artifact, gateway version, account correlation
hash, transport, requested operations, broker IDs/statuses, replay counts and
failure/recovery outcomes. Keep raw account responses, credentials, tokens and
cookies out of versioned records. Distinguish read, paper-cycle, restart and
failure results; a partial run qualifies only the exercised operations.

The wire contracts follow the IBKR references for
[modification](https://ibkrcampus.eu/docs/web-api/trading/orders/modifying-orders)
and [cancellation](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/orders/cancel-order).
