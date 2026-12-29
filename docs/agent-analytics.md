# Agent analytics

Use the [research profile](getting-started-local.md#profiles-and-diagnostics)
for all examples. The default demo also supports the first two sections
without benchmark comparisons. Check [backend availability](mcp-local.md#agent-analytics)
and `tools/list` before calling a tool.

Each JSON line below
is the `params` object for one MCP `tools/call` request. Read successful results
from `structuredContent.data`. Use strings for decimal inputs and contract IDs.

The demo uses fictional values and fixed historical samples. For Client Portal,
select an authorized account and resolve the intended contracts first. Discovery
reflects [configured permissions](scopes.md) and backend capabilities. Actual
data availability depends on the session, instrument and subscriptions.
Check timestamps, warnings and data status before combining observations.
A missing amount or an unavailable report cannot be counted as zero.

## Positions and scenarios

These four tools require `ibkr:positions:read`. They use up to 500 positions,
exclude cash and keep currencies separate. Position freshness is unverified.

```jsonl
{"name":"ibkr_portfolio_exposure","arguments":{"account_id":"DU1234567","alert_above_pct":"25"}}
{"name":"ibkr_portfolio_changes","arguments":{"account_id":"DU1234567","previous":{"account_id":"DU1234567","positions":[{"contract_id":"265598","currency":"USD","quantity":"8","market_value":"1520"}]}}}
{"name":"ibkr_portfolio_stress_test","arguments":{"account_id":"DU1234567","shock_pct":"-10","currency":"USD"}}
{"name":"ibkr_portfolio_rebalance","arguments":{"account_id":"DU1234567","targets":[{"contract_id":"265598","currency":"USD","target_pct":"60"},{"contract_id":"8314","currency":"USD","target_pct":"40"}]}}
```

- Exposure groups absolute market values by asset class, sector and trading
  country. The optional threshold flags individual weights strictly above it
  within each currency. It runs once per call. Check for missing sector or
  country classifications before interpreting a breakdown.
- Save the complete `snapshot` from exposure and pass it as `previous` for the
  same account. Missing holdings count as zero. A market value change may
  reflect trades as well as price movements.
- Stress applies a linear percentage shock from −100 to 100 to signed values.
  The example reduces the sample USD 2,000 position by USD 200.
  Optional `contract_id` and `currency` filters apply together. The calculation
  excludes FX conversion, margin effects and derivative repricing.
- Rebalancing compares gross weights with 1–100 distinct targets totaling
  100% in each selected currency. Omitted holdings in those currencies have
  zero target weight. Results show percentage point differences only.

## Returns, risk and cash

Use `ibkr:portfolio:read` for these reports. A benchmark also requires
`ibkr:marketdata:read`. Client Portal supplies
[account performance](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/portfolio-analyst/account-performance)
and [ledger balances](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/portfolio/portfolio-ledger).
The demo uses a short sample window even for longer requested periods.

```jsonl
{"name":"ibkr_portfolio_performance","arguments":{"account_id":"DU1234567","period":"1M","include_series":true,"benchmark_contract_id":"265598"}}
{"name":"ibkr_portfolio_risk","arguments":{"account_id":"DU1234567","period":"1M"}}
{"name":"ibkr_cash_balances","arguments":{"account_id":"DU1234567"}}
```

Periods are `7D`, `MTD`, `1M` (default), `YTD` and `1Y`. Performance also
accepts `1D`. Check the reported dates and observation count. Cumulative returns may be
time-weighted (TWR) or money-weighted (MWR). A benchmark requires TWR and
matching currency and closing dates. It compares price returns only.
The history request extends beyond the report period to include the starting
close. A missing close makes the comparison unavailable.
Risk requires at least two daily TWR observations and reports daily sample
volatility, worst daily return and maximum drawdown as percentages.
`risk.daily_observations` excludes any initial reference point.
Cash and settled cash are separate. The optional `base_total` summarizes
balances and should never be added to individual currency rows.

## Transactions and dividends

Both tools require `ibkr:transactions:read` and query one account and contract.
The lookback is 1–365 days, default 90. Reports accept up to 500 rows.

```jsonl
{"name":"ibkr_transactions_history","arguments":{"account_id":"DU1234567","contract_id":"265598","currency":"USD","days":30}}
{"name":"ibkr_dividends","arguments":{"account_id":"DU1234567","contract_id":"265598","currency":"USD"}}
```

Client Portal supplies [recorded transactions](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/portfolio-analyst/transaction-history).
Check each amount's currency
and `includes_real_time` when present. Dividends total recognized dividend
entries by currency. The demo covers contract `265598` in USD.

## Market observations

Use `ibkr:marketdata:read` for the following calls. Snapshot and watchlist
requests accept 1–20 distinct contracts. Use instrument details to verify
identity and trading currency before comparing prices.

```jsonl
{"name":"ibkr_instrument_details","arguments":{"contract_id":"265598"}}
{"name":"ibkr_market_snapshots","arguments":{"contract_ids":["265598","8314"]}}
{"name":"ibkr_watchlist","arguments":{"items":[{"contract_id":"265598","above":"210","below":"180"}]}}
{"name":"ibkr_market_correlation","arguments":{"contract_ids":["265598","8314"],"duration":"1m","bar_size":"1d"}}
{"name":"ibkr_event_calendar","arguments":{"contract_id":"265598"}}
```

Watchlist thresholds compare the last price strictly at call time. A missing
last price yields `triggered: null`. The gateway schedules no background
checks or notifications. Quote policy can warn or refuse stale data.

Correlation uses Pearson's coefficient on simple returns for exactly two
contracts, using regular-session closing prices at shared timestamps.
It requires at least three aligned bars, at most 1,000 bars per instrument
and nonconstant returns. Check `aligned_bars` and `currencies` before using
the result. The calculation does no currency conversion.

Choose a supported [historical interval](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/market-data/historical-market-data).

| Duration | Bar sizes |
|----------|-----------|
| `1d` | `1min`, `5min`, `15min`, `30min`, `1h` |
| `1w` | `15min`, `30min`, `1h`, `1d` |
| `1m` | `1h`, `1d` |
| `3m`, `6m`, `1y` | `1d` |

The event calendar returns normalized dates for upcoming company events,
analyst meetings, earnings and other events on one stock. Client Portal
requires [Wall Street Horizon data](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/market-data/market-data-fields).
Missing dates do not establish
that no event is scheduled. The demo supplies fictional dates for contracts
`265598` and `8314`.

### Option sensitivities

Use `ibkr:options:read` and supply 1–20 distinct option positions with signed
nonzero quantities and positive multipliers in one uppercase currency. The
caller supplies the position set. Direct Client Portal reads verify each
multiplier and currency. Each basket must have one verified underlying.
The tool sums delta, gamma, theta and vega weighted by quantity and multiplier.
Check the underlying ID and data status of each observation.

```jsonl
{"name":"ibkr_portfolio_greeks","arguments":{"positions":[{"contract_id":"700001","quantity":"2","multiplier":"100","currency":"USD"}]}}
```

## Order estimates and recovery

Replace the example references with an unexpired [preview](order-preview.md)
ID or the original order request's idempotency key for the same account.

```jsonl
{"name":"ibkr_order_impact","arguments":{"account_id":"DU1234567","preview_id":"0197a413-1142-7f10-8f02-d111ac494103"}}
{"name":"ibkr_order_reconciliation","arguments":{"account_id":"DU1234567","idempotency_key":"paper-submit-001"}}
```

Impact requires `ibkr:orders:preview`, `ibkr:marketdata:read` and the same
[account mode](order-preview.md#account-mode) as the saved preview. Client Portal
checks a quote and the selected account before
[estimating commission and margin changes](https://www.interactivebrokers.com/docs/web-api/v1/endpoints/orders/preview-order-what-if-order).
Currency can be unspecified.
Check `warning_present` when `broker_estimate` is present. The demo returns local cost only.
The tool neither submits an order nor creates an approval.

Reconciliation requires `ibkr:orders:read`. It compares durable local evidence
with an account-scoped order snapshot and, where possible, recent executions.
`orders_read` distinguishes a failed read (`failed`) from a successful lookup
with `no_match`, `ambiguous` or `matched` results. `executions_read` reports
`completed` or `failed`. Both fields use `not_requested` for skipped reads.
Only a completed executions read can return a count, including zero.
`broker_observed` means a corresponding submission was visible. The current
status cannot prove that a particular cancellation or modification succeeded.
Missing or ambiguous evidence leaves the outcome `unknown`. Broker reads
are skipped for the demo, simulated receipts (`local.simulation` is true)
and operations marked `resolved_not_applied`. A null simulation flag means
the record does not establish provenance. This call leaves reservations
unchanged and never authorizes a retry.
