# Troubleshooting

Start with the exact profile the client uses. Inspect the generated client
entry for its executable, `--config` path and any extra writer or simulation
flags. Keep these paths, credentials and account details out of shared logs.

```bash
config="$HOME/.ibkr-agent/gateway.json"
ibkr-agent --config "$config" doctor --json
ibkr-agent --config "$config" mcp serve --transport stdio --describe --json
```

These commands check the default local installation. For another profile,
replace `config` and include the client's extra flags in the second command.
Compare its `tools` with the client's `tools/list` after reloading the client.

## Connection and permissions

| Symptom or code | What to check |
|---|---|
| Unknown `init` or `doctor` | Check the selected executable. [v0.6.0 predates these commands](getting-started-local.md#upgrading-from-v060). |
| `CONFIG_INVALID` during setup | `init` needs a new directory. For an existing profile, check its key file and select either `auth.profile` or `auth.enabled_scopes`. |
| CLI shows demo accounts | Pass `--config` explicitly to broker commands. Confirm the backend and account with `doctor` and `accounts list`. |
| `BROKER_SESSION_REQUIRED` or `BROKER_SESSION_EXPIRED` | Sign in again through Client Portal Gateway, then verify the session. |
| `BROKER_BACKEND_UNAVAILABLE` | Check the endpoint, running gateway and [trusted local CA](ibkr-client-portal-gateway.md#troubleshooting). |
| Missing tool or `AUTH_MISSING_SCOPE` | Compare [backend availability](mcp-local.md#tool-registry), [permissions](scopes.md) and enabled policies. Remote grants also depend on the token. |
| `CONFIG_REMOTE_MCP_FORBIDDEN` | Check both [remote settings](remote-mcp-oauth.md) and the explicit HTTP launch flag. |
| `MARKET_DATA_STALE` | Check quote timestamps and subscriptions. Historical demo prices cannot establish live freshness. |
| `MARKET_DATA_INCOMPLETE` | Check the required fields and timestamps. Even a one-second lead can invalidate a quote. Synchronize the host and guest clocks (including WSL), then request a new quote. |

## Orders and recovery

| Symptom or code | Next step |
|---|---|
| `ORDER_POLICY_REFUSED` | Check the [account mode](order-preview.md#account-mode), resolved contract, prices and policy. |
| `APPROVAL_PREVIEW_MISMATCH` | Verify the profile, database, account, mode and operation. Create a fresh preview for a changed order or a legacy preview without a mode. |
| `APPROVAL_CONSUMED` or uncertain submission | Check the original receipt and reconcile with IBKR before any new request. Preserve the idempotency key. |
| `BROKER_REQUEST_NOT_SENT` | Restore Client Portal connectivity and check the request before retrying. |
| Unresolved live writer | Follow the [offline resolution procedure](live-runbook.md#resolve-an-uncertain-write). A missing order in a snapshot does not prove absence. |
| `LIVE_KILL_SWITCH_CLOSED` | Inspect [operator status](live-runbook.md#durable-kill-switch). A [restored database](package-operations.md#guarded-restoration) stays quarantined. |
| `AUDIT_CHAIN_INVALID` | Suspend writes. Preserve the database and original key for [incident review](incident-review.md). |

See the [MCP result contract](mcp-local.md#result-contract) for error fields.
Avoid automatic write retries, including when a response is marked retryable.
