# MCP tools and transports

## Local stdio

Use the [generated client entry](getting-started-local.md#first-connection)
to launch the server. Without `--config`, stdio uses the read-only demo.
Inspect the default installation with the same arguments as the client,
adding `--describe --json` to print the tool names and exit.

```bash
ibkr-agent --config "$HOME/.ibkr-agent/gateway.json" mcp serve --transport stdio --describe --json
```

Preserve any writer or simulation flags from other profiles when inspecting
them. Omit `--describe --json` in the running client.

## Remote HTTP

Follow [OAuth setup](remote-mcp-oauth.md) to generate the configuration,
inspect it with `--describe` and start the listener. HTTP requires both
remote enablement in that configuration and the `--enable-remote-mcp` flag.

The HTTP description shows the maximum tools allowed by
`remote_mcp.allowed_scopes`. Each client receives the intersection with its
validated token scopes on `POST /mcp`. Keep MCP tokens separate from IBKR login.

## Discovery and calls

`tools/list` includes descriptions, input and output schemas, the primary
scope in `annotations.scope` and the MCP hints `readOnlyHint`,
`destructiveHint`, `idempotentHint` and `openWorldHint`. Hints guide the
client UI. The gateway checks permissions and audits calls independently.
Discovery filters tools by scopes, backend support, configured trading gates
and writer capabilities. It does not probe account entitlements or active
subscriptions. A tool can still report unavailable data at call time.

Start with `ibkr_health` to check the gateway, `ibkr_backend_status` to check
the broker session and `ibkr_accounts_list` to obtain account IDs.
`ibkr_session_requirements` reports the same session state for login guidance.
`ibkr_session_renew` sends a keepalive. Manual login may still be required.

## Result contract

On success, `structuredContent.data` holds the returned object or collection.
`content` also carries the redacted data as JSON text. A typical result for an
empty list includes the following fields.

```json
{ "structuredContent": { "data": [] }, "isError": false }
```

Inspect the receipt status after order calls. A completed tool can return
`Refused`, `Cancelled` or `Filled`.

| Failure | Client behavior |
|---------|-----------------|
| Unknown tool or invalid arguments | JSON-RPC `-32602`. Check the field and type against `tools/list`. Validation messages omit input values and unknown field names. |
| Missing scope | JSON-RPC `-32000` on stdio. Check the local profile or remote token grants. |
| Audit or output safety failure | JSON-RPC `-32603` for tool calls. Investigate before continuing. |
| Broker or business refusal | `isError: true` with sanitized text and `_meta.code`, `_meta.retryable` and `_meta.user_action`. The action is null when absent or filtered. |

A retry hint never authorizes an order retry. Reconcile uncertain outcomes
before any further write. See [approval guidance](provider-approval-ux.md).

The default protocol version is `2025-11-25`. The server also negotiates
`2025-06-18`, `2025-03-26` and `2024-11-05`.

## Offline paper simulation

Create a separate fake profile and inspect the same options used by its
generated client entry.

```bash
ibkr-agent init --non-interactive --directory "$HOME/.ibkr-paper-demo" --backend fake --profile paper
ibkr-agent --config "$HOME/.ibkr-paper-demo/gateway.json" mcp serve --transport stdio --enable-paper-simulation --describe --json
```

For a running client, omit `--describe --json`. Call `ibkr_order_preview` with
these arguments for the generated demo account.

```json
{
  "account_id": "DU1234567",
  "symbol": "AAPL",
  "side": "buy",
  "quantity": "1",
  "order_type": "limit",
  "limit_price": "100",
  "time_in_force": "day"
}
```

Pass only the returned `preview_id` to `ibkr_paper_order_simulate` before
expiry. The receipt includes `simulation: true` and `broker_submitted: false`.
Simulation creates no reusable approval or broker order. It requires both
preview and paper-submit scopes, enabled paper trading, an explicit fake stdio
configuration and local candidate writers. HTTP and Client Portal
configurations cannot enable this tool.

## Tool registry

**Backends** shows where a tool can appear in `tools/list` with the required
[scopes](scopes.md) and policies. **All** includes the embedded **Demo**,
direct Client Portal (**Portal**) and the read-only sidecar (**Relay**).
Only the direct Client Portal writer can send individual orders to IBKR.
On Demo and Relay, order tools can operate on local state or simulated
receipts only. A refusing writer rejects submissions even if the tool appears.

The default demo exposes 19 tools. The full catalog contains 62 standard
tools plus the optional simulator. The limits tool requires an enabled
policy matching the configured policy ID. The portfolio snapshot includes
holdings only with `ibkr:positions:read`.

### Account, market, session and audit tools

| Tool | Primary scope | Backends |
|---|---|---|
| `ibkr_health` | `ibkr:health:read` | All |
| `ibkr_backend_status` | `ibkr:health:read` | All |
| `ibkr_session_requirements` | `ibkr:health:read` | All |
| `ibkr_session_renew` | `ibkr:health:read` | All |
| `ibkr_kill_switch_status` | `ibkr:health:read` | All |
| `ibkr_accounts_list` | `ibkr:accounts:read` | All |
| `ibkr_account_metadata` | `ibkr:accounts:read` | All |
| `ibkr_account_summary` | `ibkr:portfolio:read` | All |
| `ibkr_pnl_daily` | `ibkr:portfolio:read` | Demo |
| `ibkr_pnl_realtime` | `ibkr:portfolio:read` | Demo |
| `ibkr_positions_list` | `ibkr:positions:read` | All |
| `ibkr_portfolio_snapshot` | `ibkr:portfolio:read` | All |
| `ibkr_contracts_search` | `ibkr:marketdata:read` | All |
| `ibkr_contract_resolve` | `ibkr:marketdata:read` | All |
| `ibkr_market_snapshot` | `ibkr:marketdata:read` | All |
| `ibkr_historical_bars` | `ibkr:marketdata:read` | All |
| `ibkr_options_chain` | `ibkr:options:read` | Demo |
| `ibkr_option_greeks` | `ibkr:options:read` | All |
| `ibkr_market_depth` | `ibkr:marketdata:depth:read` | Demo |
| `ibkr_scanner_run` | `ibkr:scanner:read` | Demo |
| `ibkr_news_list` | `ibkr:news:read` | Demo |
| `ibkr_news_article` | `ibkr:news:read` | Demo |
| `ibkr_fundamentals_get` | `ibkr:fundamentals:read` | Demo |
| `ibkr_market_session` | `ibkr:calendar:read` | Demo |
| `ibkr_market_holidays` | `ibkr:calendar:read` | Demo |
| `ibkr_currency_rate` | `ibkr:currency:read` | All |
| `ibkr_transfer_history` | `ibkr:transfers:read` | Demo |
| `ibkr_orders_list` | `ibkr:orders:read` | All |
| `ibkr_orders_history` | `ibkr:orders:read` | Demo |
| `ibkr_order_status` | `ibkr:orders:read` | All |
| `ibkr_executions_list` | `ibkr:orders:read` | All |
| `ibkr_limits_status` | `ibkr:risk:read` | All |
| `ibkr_audit_tail` | `ibkr:audit:read` | All |
| `ibkr_audit_export` | `ibkr:audit:export` | All |

### Agent analytics

[Examples and data requirements](agent-analytics.md) cover all 17 tools.
A performance benchmark and an order impact estimate also require
`ibkr:marketdata:read`. Company events on Portal require Wall Street Horizon data.

| Tool | Primary scope | Backends |
|---|---|---|
| `ibkr_portfolio_performance` | `ibkr:portfolio:read` | Demo, Portal |
| `ibkr_portfolio_risk` | `ibkr:portfolio:read` | Demo, Portal |
| `ibkr_cash_balances` | `ibkr:portfolio:read` | Demo, Portal |
| `ibkr_portfolio_exposure` | `ibkr:positions:read` | All |
| `ibkr_portfolio_changes` | `ibkr:positions:read` | All |
| `ibkr_portfolio_stress_test` | `ibkr:positions:read` | All |
| `ibkr_portfolio_rebalance` | `ibkr:positions:read` | All |
| `ibkr_transactions_history` | `ibkr:transactions:read` | Demo, Portal |
| `ibkr_dividends` | `ibkr:transactions:read` | Demo, Portal |
| `ibkr_market_snapshots` | `ibkr:marketdata:read` | All |
| `ibkr_instrument_details` | `ibkr:marketdata:read` | Demo, Portal |
| `ibkr_watchlist` | `ibkr:marketdata:read` | All |
| `ibkr_market_correlation` | `ibkr:marketdata:read` | All |
| `ibkr_event_calendar` | `ibkr:marketdata:read` | Demo, Portal |
| `ibkr_portfolio_greeks` | `ibkr:options:read` | Demo, Portal |
| `ibkr_order_reconciliation` | `ibkr:orders:read` | Demo, Portal |
| `ibkr_order_impact` | `ibkr:orders:preview` | Demo, Portal |

### Preview and paper tools

The simulator also requires `ibkr:orders:preview` and [explicit stdio opt-in](#offline-paper-simulation).
Paper submission, modification, cancellation and approvals require enabled paper trading.
Paper bracket submission is available only with `--paper-broker local-candidate`.

| Tool | Primary scope | Backends |
|---|---|---|
| `ibkr_order_preview` | `ibkr:orders:preview` | All |
| `ibkr_bracket_order_preview` | `ibkr:orders:preview` | All |
| `ibkr_paper_order_simulate` | `ibkr:orders:paper:submit` | Demo |
| `ibkr_paper_order_submit` | `ibkr:orders:paper:submit` | All |
| `ibkr_paper_order_cancel` | `ibkr:orders:paper:cancel` | All |
| `ibkr_paper_order_modify` | `ibkr:orders:paper:modify` | All |
| `ibkr_paper_bracket_order_submit` | `ibkr:orders:paper:submit` | All |
| `ibkr_approvals_create` | `ibkr:approvals:create` | All |

### Live tools

Live tools require enabled live trading and a matching limit policy. The
live bracket tool is restricted to the demo. No bundled broker writer
transmits [linked brackets](bracket-orders.md).

| Tool | Primary scope | Backends |
|---|---|---|
| `ibkr_live_order_submit` | `ibkr:orders:live:submit` | All |
| `ibkr_live_order_cancel` | `ibkr:orders:live:cancel` | All |
| `ibkr_live_order_modify` | `ibkr:orders:live:modify` | All |
| `ibkr_live_bracket_order_submit` | `ibkr:orders:live:submit` | Demo |

MCP can create paper approvals. Obtain [live approvals](live-runbook.md#approval-scope)
locally. A submission needs `account_id`, `approval_id`, `preview_id` and
`idempotency_key`. A modification also identifies the broker order and
specifies at least one change matching the approved replacement.
Successful live submissions enter the reconciliation backlog until terminal.

## Forbidden generic write tools

The gateway rejects these names before execution.

- `ibkr_order_intent_validate`
- `ibkr_order_preview_explain`
- `ibkr_order_submit`
- `ibkr_order_cancel`
- `ibkr_order_modify`
- `ibkr_order_approve`

Use explicit preview, paper or live tools. The gateway audits forbidden calls
and returns JSON-RPC `-32602`.

## Safety boundary

Tool outputs must not include broker cookies, tokens, credentials, sensitive
headers, local secret paths, or raw Client Portal Gateway session material.
Missing scopes prevent broker access. The gateway records the denial as
`AUTH_MISSING_SCOPE`.
