# Scopes

Scopes are explicit gateway permissions. Local scopes are loaded from
configuration or test harnesses; remote MCP scopes are granted only after OAuth
token validation and intersection with `remote_mcp.allowed_scopes`.

IBKR broker authentication is separate from gateway scopes. Scope grant and
tool discovery authorize an interface; they do not establish broker entitlement
or adapter support. CPAPI tools without a verified adapter refuse even when the
scope is granted, while fake backends can still return fixtures for tests.

## Read Scopes

| Scope | Purpose |
|-------|---------|
| `ibkr:health:read` | health, backend status, session requirements |
| `ibkr:accounts:read` | account discovery |
| `ibkr:portfolio:read` | account summary and portfolio snapshot |
| `ibkr:positions:read` | positions |
| `ibkr:marketdata:read` | contract search/resolve, snapshots, bars |
| `ibkr:orders:read` | read-only orders and executions |
| `ibkr:audit:read` | redacted audit tail |
| `ibkr:audit:export` | redacted audit export |
| `ibkr:risk:read` | risk policy, risk result, and live limit inspection |
| `ibkr:options:read` | options chain and greeks |
| `ibkr:marketdata:depth:read` | bounded Level II/depth reads |
| `ibkr:scanner:read` | allowlisted market scanners |
| `ibkr:news:read` | bounded broker news metadata and articles |
| `ibkr:fundamentals:read` | bounded fundamentals reports |
| `ibkr:calendar:read` | holidays and market session status |
| `ibkr:currency:read` | read-only FX rates |
| `ibkr:transfers:read` | redacted transfer history |

## Preview, Paper, Approval, and Live Scopes

| Scope | Purpose |
|-------|---------|
| `ibkr:orders:preview` | non-executable order preview |
| `ibkr:orders:paper:submit` | paper submit lifecycle |
| `ibkr:orders:paper:cancel` | paper cancel lifecycle |
| `ibkr:orders:paper:modify` | paper order modification lifecycle |
| `ibkr:approvals:create` | MCP-created gateway approval records for existing previews |
| `ibkr:orders:live:submit` | live submit through the live order writer |
| `ibkr:orders:live:cancel` | live cancel through the live order writer |
| `ibkr:orders:live:modify` | live-gated order modification lifecycle |

Preview, paper, and live scopes do not bypass feature flags, approvals,
idempotency, risk limits, kill switch, audit availability, or migration
checklists.

The local scope-set constructors enforce a tier hierarchy:

- `ScopeSet::local_with_preview` accepts only read and preview scopes.
- `ScopeSet::local_with_paper` accepts read, preview, paper, and approval
  scopes, but refuses live scopes with `AUTH_SCOPE_NOT_ALLOWED_IN_MVP`.
- `ScopeSet::local_with_live` accepts every local scope, including live ones.
  Remote OAuth contexts use this constructor to preserve the historical wide
  remote scope surface.

## Local Operator Kill-Switch Commands

`kill-switch status` requires `ibkr:health:read`; `kill-switch open --reason ...`
requires `ibkr:orders:live:submit`; `kill-switch close --reason ...` requires
`ibkr:orders:live:cancel`. Opening also requires enabled live configuration.
These are local CLI operator commands, not a new MCP control tool. MCP's
`ibkr_kill_switch_status` reads the same durable state.

## MCP Tool Mapping

The MCP registry is scope-filtered. Local stdio discovery uses the local scope
set; remote HTTP discovery uses the validated bearer-token scopes after
intersection with `remote_mcp.allowed_scopes`. Preview, paper, and live tools
are visible only when their explicit scopes are granted, and the runtime gates
still run before any broker write boundary.

| Tool | Minimum scope |
|------|---------------|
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
| `ibkr_order_preview` | `ibkr:orders:preview` |
| `ibkr_bracket_order_preview` | `ibkr:orders:preview` |
| `ibkr_paper_order_submit` | `ibkr:orders:paper:submit` |
| `ibkr_paper_order_cancel` | `ibkr:orders:paper:cancel` |
| `ibkr_paper_order_modify` | `ibkr:orders:paper:modify` |
| `ibkr_paper_bracket_order_submit` | `ibkr:orders:paper:submit` |
| `ibkr_approvals_create` | `ibkr:approvals:create` |
| `ibkr_live_order_submit` | `ibkr:orders:live:submit` |
| `ibkr_live_order_cancel` | `ibkr:orders:live:cancel` |
| `ibkr_live_order_modify` | `ibkr:orders:live:modify` |
| `ibkr_live_bracket_order_submit` | `ibkr:orders:live:submit` |

## Denials

Missing scope returns `AUTH_MISSING_SCOPE` and emits a denied-scope audit event.
Unknown local or remote scopes fail configuration validation.
