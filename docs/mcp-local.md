# MCP

The package exposes provider-neutral MCP tooling for local stdio clients and
remote HTTP clients.

Broker authentication remains separate from MCP authorization. MCP bearer
tokens must never be forwarded to IBKR.

## Local Stdio

Stdio needs no MCP OAuth service. Without `--config`, the server uses embedded
sample data and the `read-only` profile. Pass a configuration file explicitly
to use another [permission profile](scopes.md#local-profiles) or a broker.

```bash
ibkr-agent init --non-interactive --profile read-only --backend fake
ibkr-agent --config "$HOME/.ibkr-agent/gateway.json" mcp serve --transport stdio --describe --json
ibkr-agent --config "$HOME/.ibkr-agent/gateway.json" mcp serve --transport stdio
```

`init` requires a new directory and writes client configuration fragments.
Merge the selected entry into the client settings. The command with
`--describe` prints `transport`, `status`, `tool_count` and the ordered list of
tool names in `tools`, then exits. Omit `--describe` in the client to start
the line-oriented JSON-RPC server.

## Remote HTTP

HTTP requires explicit [OAuth configuration](remote-mcp-oauth.md) and remote
enablement. Use the same configuration for inspection and serving.

```bash
ibkr-agent --config config/remote.example.yaml mcp serve --transport http --enable-remote-mcp --describe --json
ibkr-agent --config config/remote.example.yaml mcp serve --transport http --enable-remote-mcp --bind 127.0.0.1:8080
```

The HTTP description reports the maximum set allowed by
`remote_mcp.allowed_scopes`. Each authenticated client sees the intersection
with its validated bearer token scopes. The listener serves protected-resource
metadata and accepts JSON-RPC requests on `POST /mcp`.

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

## Result Contract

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

## Tool Registry

### Account, market, session and audit tools

| Tool | Scope |
|------|-------|
| `ibkr_health` | `ibkr:health:read` |
| `ibkr_backend_status` | `ibkr:health:read` |
| `ibkr_session_requirements` | `ibkr:health:read` |
| `ibkr_session_renew` | `ibkr:health:read` |
| `ibkr_kill_switch_status` | `ibkr:health:read` |
| `ibkr_accounts_list` | `ibkr:accounts:read` |
| `ibkr_account_metadata` | `ibkr:accounts:read` |
| `ibkr_account_summary` | `ibkr:portfolio:read` |
| `ibkr_pnl_daily` | `ibkr:portfolio:read` |
| `ibkr_pnl_realtime` | `ibkr:portfolio:read` |
| `ibkr_positions_list` | `ibkr:positions:read` |
| `ibkr_portfolio_snapshot` | `ibkr:portfolio:read` |
| `ibkr_contracts_search` | `ibkr:marketdata:read` |
| `ibkr_contract_resolve` | `ibkr:marketdata:read` |
| `ibkr_market_snapshot` | `ibkr:marketdata:read` |
| `ibkr_historical_bars` | `ibkr:marketdata:read` |
| `ibkr_options_chain` | `ibkr:options:read` |
| `ibkr_option_greeks` | `ibkr:options:read` |
| `ibkr_market_depth` | `ibkr:marketdata:depth:read` |
| `ibkr_scanner_run` | `ibkr:scanner:read` |
| `ibkr_news_list` | `ibkr:news:read` |
| `ibkr_news_article` | `ibkr:news:read` |
| `ibkr_fundamentals_get` | `ibkr:fundamentals:read` |
| `ibkr_market_session` | `ibkr:calendar:read` |
| `ibkr_market_holidays` | `ibkr:calendar:read` |
| `ibkr_currency_rate` | `ibkr:currency:read` |
| `ibkr_transfer_history` | `ibkr:transfers:read` |
| `ibkr_orders_list` | `ibkr:orders:read` |
| `ibkr_orders_history` | `ibkr:orders:read` |
| `ibkr_order_status` | `ibkr:orders:read` |
| `ibkr_executions_list` | `ibkr:orders:read` |
| `ibkr_limits_status` | `ibkr:risk:read` |
| `ibkr_audit_tail` | `ibkr:audit:read` |
| `ibkr_audit_export` | `ibkr:audit:export` |

### Agent analytics

See the [examples and data requirements](agent-analytics.md). The research
profile includes all 17 analytical tools on the demo and direct Client Portal
backends. These calls cannot place, modify, cancel or approve orders.

| Tool | Scope |
|------|-------|
| `ibkr_portfolio_performance` | `ibkr:portfolio:read`, plus `ibkr:marketdata:read` for a benchmark |
| `ibkr_portfolio_risk` | `ibkr:portfolio:read` |
| `ibkr_cash_balances` | `ibkr:portfolio:read` |
| `ibkr_portfolio_exposure` | `ibkr:positions:read` |
| `ibkr_portfolio_changes` | `ibkr:positions:read` |
| `ibkr_portfolio_stress_test` | `ibkr:positions:read` |
| `ibkr_portfolio_rebalance` | `ibkr:positions:read` |
| `ibkr_transactions_history` | `ibkr:transactions:read` |
| `ibkr_dividends` | `ibkr:transactions:read` |
| `ibkr_market_snapshots` | `ibkr:marketdata:read` |
| `ibkr_instrument_details` | `ibkr:marketdata:read` |
| `ibkr_watchlist` | `ibkr:marketdata:read` |
| `ibkr_market_correlation` | `ibkr:marketdata:read` |
| `ibkr_event_calendar` | `ibkr:marketdata:read` |
| `ibkr_portfolio_greeks` | `ibkr:options:read` |
| `ibkr_order_reconciliation` | `ibkr:orders:read` |
| `ibkr_order_impact` | `ibkr:orders:preview` and `ibkr:marketdata:read` |

### Preview and paper tools

| Tool | Scope |
|------|-------|
| `ibkr_order_preview` | `ibkr:orders:preview` |
| `ibkr_bracket_order_preview` | `ibkr:orders:preview` |
| `ibkr_paper_order_simulate` (offline opt-in) | `ibkr:orders:preview` and `ibkr:orders:paper:submit` |
| `ibkr_paper_order_submit` | `ibkr:orders:paper:submit` |
| `ibkr_paper_order_cancel` | `ibkr:orders:paper:cancel` |
| `ibkr_paper_order_modify` | `ibkr:orders:paper:modify` |
| `ibkr_paper_bracket_order_submit` (local candidate only) | `ibkr:orders:paper:submit` |
| `ibkr_approvals_create` | `ibkr:approvals:create` |

### Live tools

| Tool | Scope |
|------|-------|
| `ibkr_live_order_submit` | `ibkr:orders:live:submit` |
| `ibkr_live_order_cancel` | `ibkr:orders:live:cancel` |
| `ibkr_live_order_modify` | `ibkr:orders:live:modify` |
| `ibkr_live_bracket_order_submit` | `ibkr:orders:live:submit` |

MCP approval creation authorizes paper only. Obtain live decisions through
the [local approval command](live-runbook.md#approval-scope). A modification
decision names one broker order and covers the complete resulting ticket.

Live submit arguments are `account_id`, `approval_id`, `preview_id`, and
`idempotency_key`. Live modify arguments are `account_id`, `broker_order_id`,
`approval_id`, `preview_id`, `idempotency_key`, and at least one bounded
change. The handlers load approval, preview, live policy, writer, market
snapshot and audit state from the server runtime. Successful submits enter
the live reconciliation backlog. Cancel and modify results preserve the
broker status. Only terminal states leave pending reconciliation.

Bracket submit tools require three approvals for the same stored bracket
preview. Paper bracket submission is a simulation available only with
`--paper-broker local-candidate`. It records the idempotency key and consumes
the approvals. With `client-portal` or `refusing`, both transports omit this
tool from `--describe` and `tools/list` and reject direct calls.

Contextual reads such as news, fundamentals, calendars, FX rates and transfer
history depend on the backend. The fake backend includes fixtures. Unsupported
Client Portal operations return an explicit refusal.
See [production readiness](production-readiness.md).

## Forbidden Generic Write Tools

The gateway rejects these names before execution.

- `ibkr_order_intent_validate`
- `ibkr_order_preview_explain`
- `ibkr_order_submit`
- `ibkr_order_cancel`
- `ibkr_order_modify`
- `ibkr_order_approve`

Use explicit preview, paper or live tools. The gateway audits forbidden calls
and returns JSON-RPC `-32602`.

## Safety Boundary

Tool outputs must not include broker cookies, tokens, credentials, sensitive
headers, local secret paths, or raw Client Portal Gateway session material.
Missing scopes prevent broker access. The gateway records the denial as
`AUTH_MISSING_SCOPE`.
