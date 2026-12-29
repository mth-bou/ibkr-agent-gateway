# CLI reference

Run `ibkr-agent --help` or append `--help` to a subcommand. Use `--json`
for structured output. For MCP tool names and backend availability, see
the [tool registry](mcp-local.md#tool-registry).

## Select a profile

The read examples without `--config` use embedded data and the
per-user demo database at `~/.ibkr-agent-demo/audit.sqlite3`.
For an [installed profile](getting-started-local.md), pass
`--config` on every broker command. Only `doctor` searches for the default
profile automatically.

```bash
ibkr-agent --config "$HOME/.ibkr-agent/gateway.json" accounts list --json
```

## Health, session and accounts

`health` checks the process. Use `backend status` for the broker session
and `accounts list` to verify access before selecting an account.

```bash
ibkr-agent health --json
ibkr-agent backend status --json
ibkr-agent session requirements --json
ibkr-agent accounts list --json
```

## Portfolio, positions, contracts and market data

```bash
ibkr-agent account summary --account DU1234567 --json
ibkr-agent portfolio snapshot --account DU1234567 --json
ibkr-agent positions list --account DU1234567 --json
ibkr-agent contracts search AAPL --asset-class stock --currency USD --exchange SMART --json
ibkr-agent contracts resolve AAPL --asset-class stock --currency USD --exchange SMART --json
ibkr-agent market snapshot --contract-id 265598 --json
ibkr-agent market bars --contract-id 265598 --duration "1 D" --bar-size "5 mins" --json
```

Substitute an account ID from the selected profile. Resolve a unique contract
before requesting quotes. Check currency, timestamps and market data status.
The embedded prices are historical.

## Read-only orders and executions

```bash
ibkr-agent orders list --account DU1234567 --json
ibkr-agent orders status --account DU1234567 --broker-order-id 123 --json
ibkr-agent executions list --account DU1234567 --json
```

## Order workflows

| Task | Commands and prerequisites |
|---|---|
| Estimate cost | [`orders preview`](order-preview.md#cli) saves a non-executable candidate. |
| Try a simulation | [Offline MCP simulation](mcp-local.md#offline-paper-simulation) uses the saved preview without submitting it. |
| Send a paper order | [`approvals create`, `orders submit`, `orders cancel`](paper-orders.md#cli) use the same profile and workflow database. |
| Modify an order | Use the [paper](paper-orders.md#client-portal-modification) or [live](live-runbook.md#approval-scope) MCP tool. |
| Group an entry and exits | [Bracket tools](bracket-orders.md) are MCP-only. The bundled broker adapter cannot submit linked brackets. |

## Live-gated candidates

These examples simulate the writer. They still consume approvals, update
the configured database and can read live broker data. Use a dedicated test
configuration and fresh keys. Complete the [live checks](paper-to-live.md)
and [live approval](live-runbook.md#approval-scope) first. Use the same
`LIVE_CONFIG`, `LIVE_ACCOUNT` and `LIVE_APPROVAL_ID` throughout.

```bash
ibkr-agent --config "${LIVE_CONFIG:?}" orders live-submit \
  --account "${LIVE_ACCOUNT:?}" --approval-id "${LIVE_APPROVAL_ID:?}" \
  --idempotency-key "${SUBMIT_KEY:?set a unique key}" --enable-live --live-scope \
  --acknowledge-paper-to-live --live-broker local-candidate --json
```

For a simulated cancellation, set `CANDIDATE_ID` to the receipt's `broker_order_id`.
Use a different key for this operation.

```bash
ibkr-agent --config "${LIVE_CONFIG:?}" orders live-cancel \
  --account "${LIVE_ACCOUNT:?}" --broker-order-id "${CANDIDATE_ID:?}" \
  --idempotency-key "${CANCEL_KEY:?set a unique key}" --enable-live --live-scope \
  --acknowledge-paper-to-live --live-broker local-candidate --json
```

The receipt shows `simulation: true` and `broker_submitted: false` even if
the simulated cancellation echoes a real order ID. Replaying a completed
request preserves these values after a writer change. A `null` value means
the original writer is unknown. Verify the order with the broker.
The [live runbook](live-runbook.md) covers writer selection, the kill switch,
limits and recovery.

## Services and maintenance

| Commands | Guide |
|---|---|
| `mcp serve --transport stdio` or `http` | [Inspect and start the configured transport](mcp-local.md) |
| `compat-probe` | [Check remote OAuth and MCP](provider-compatibility.md#deployment-diagnostic) |
| `sidecar serve`, `run`, `revoke` | [Configure the read-only relay](sidecar-relay.md) |
| `audit tail`, `export`, `verify` | [Select and inspect the audit database](audit-log.md) |
| `state backup`, `restore` | [Back up or restore workflow state offline](package-operations.md) |
| `kill-switch status`, `close`, `open` | [Control live writes](live-runbook.md#durable-kill-switch) |
