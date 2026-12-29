# Scopes

Scopes control access to gateway operations. IBKR authentication, account
entitlements and backend support are separate requirements. A permitted tool
can still refuse an operation unsupported by the selected backend.

## Local profiles

Local CLI and stdio configurations accept either `auth.profile` or an explicit
`auth.enabled_scopes` list. Combining them fails validation. For example, a
configuration can select the research preset with this block.

```yaml
auth:
  profile: research
```

| Profile | Local permissions |
|---------|-------------------|
| `read-only` | Health and session checks, accounts, positions and portfolio reads |
| `research` | Read-only permissions plus market, option, transaction and order reads, risk inspection and non-executable previews |
| `paper` | Research permissions plus paper submit, cancel, modify and approval creation when `paper_trading.enabled` is true |
| `live` | Research permissions plus live submit, cancel and modify when live trading is enabled and validated |

The paper and live presets are independent. No preset grants audit read or export.
Use an explicit scope list for those permissions or a narrower selection.
`ibkr-agent init --profile live --backend client-portal` generates a profile
with live trading disabled.

Stdio without `--config` uses the fake backend and `read-only` permissions.
The health scope permits a session keepalive, which can extend an existing
session. No order writes are granted by the read-only preset.

Remote MCP uses the intersection of validated OAuth token grants and
`remote_mcp.allowed_scopes`. The local profile does not grant remote access.

## Read Scopes

| Scope | Purpose |
|-------|---------|
| `ibkr:health:read` | health, session status, keepalive and kill-switch status |
| `ibkr:accounts:read` | account discovery and metadata |
| `ibkr:portfolio:read` | account summary, portfolio snapshot, profit and loss, performance, risk and cash |
| `ibkr:positions:read` | positions, exposure, changes, stress and rebalancing scenarios |
| `ibkr:transactions:read` | transaction history and dividend records by instrument |
| `ibkr:marketdata:read` | contract details, snapshots, bars, watchlists, correlations and company events |
| `ibkr:orders:read` | read-only orders, executions and reconciliation |
| `ibkr:audit:read` | redacted audit tail |
| `ibkr:audit:export` | redacted audit export |
| `ibkr:risk:read` | risk policy, risk result, and live limit inspection |
| `ibkr:options:read` | options chain and individual or aggregated greeks |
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
| `ibkr:orders:preview` | non-executable preview and optional order impact estimate |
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

Rust scope-set constructors validate each tier.

- `ScopeSet::local_with_preview` accepts only read and preview scopes.
- `ScopeSet::local_with_paper` accepts read, preview, paper, and approval
  scopes, but refuses live scopes with `AUTH_SCOPE_NOT_ALLOWED_IN_MVP`.
- `ScopeSet::local_with_live` accepts every local scope, including live ones.
  Remote OAuth contexts use this constructor after filtering token grants.

## Local Operator Kill-Switch Commands

`kill-switch status` requires `ibkr:health:read`. Opening with
`kill-switch open --reason ...` requires `ibkr:orders:live:submit` and enabled
live configuration. Closing with `kill-switch close --reason ...` requires
`ibkr:orders:live:cancel`. MCP exposes only the status of the same durable
switch through `ibkr_kill_switch_status`.

## MCP Tool Mapping

Portfolio snapshots require `ibkr:positions:read` to include holdings. With
portfolio access alone the CLI and MCP return the summary and
`positions_included: false`. Order impact and the optional performance
benchmark each require `ibkr:marketdata:read` in addition to the primary
scope. See [agent analytics](agent-analytics.md) for examples.

The [MCP tool registry](mcp-local.md#tool-registry) lists each tool and its
required scopes. Compare `mcp serve --transport stdio --describe --json` with
`tools/list` using the same configuration and launch flags.
[Offline paper simulation](mcp-local.md#offline-paper-simulation) requires
both `ibkr:orders:preview` and `ibkr:orders:paper:submit` plus an explicit
local opt-in.

## Denials

Missing scope returns `AUTH_MISSING_SCOPE` and emits a denied-scope audit event.
Unknown local or remote scopes fail configuration validation.
