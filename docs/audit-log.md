# Audit Log

The gateway records redacted events in append-only SQLite rows. The HMAC
chain covers the stored payloads in sequence order. Preserve the database and
its original key across restarts. See [key storage](package-operations.md#profile-key-files).

## Review and export

Use an operator configuration pointing to the intended database and key.
All three CLI commands require `ibkr:audit:read` in `auth.enabled_scopes`.
The [local presets](scopes.md#local-profiles) omit this permission. Without
`--config`, the CLI uses `~/.ibkr-agent-demo/audit.sqlite3` and a built-in
demo key. The key is public and provides no tamper protection against
other users. Use a configured profile with a private key for operator records.

```bash
config=/private/operator.yaml
ibkr-agent --config "$config" audit verify --json
ibkr-agent --config "$config" audit tail --limit 100 --json
ibkr-agent --config "$config" audit export --limit 500 --json
```

| Command | Result |
|---|---|
| `verify` | Scans the full chain. A broken chain returns exit code 2. |
| `tail` | Verifies the configured chain and returns recent records, newest first. |
| `export` | Exports recent records without verifying the chain. See [retention limits](audit-retention.md#backup). |

For frequent monitoring, `audit tail --recent-only --limit 50 --json` checks
only the returned events against their preceding hashes. It reads at most
one extra row, skips order recovery and reports `verification: recent_only`.
Earlier history remains unchecked. Use the configured database for this
option and run `audit verify` for integrity reviews. The default `tail` still
checks the entire configured log, so its cost grows with retained history.

The three default commands perform order recovery and log their own audit event
in the configured database. To check a different SQLite file, add
`--database-url sqlite:/path/to/audit.db`. External `verify` also requires
`--hmac-secret-env IBKR_AUDIT_HMAC_SECRET` with that database's original key.
External `tail` and `export` skip chain verification. For offline maintenance
without runtime recovery, use [state commands](package-operations.md#complete-state-backup).

MCP separates `ibkr_audit_tail` (`ibkr:audit:read`) from `ibkr_audit_export`
(`ibkr:audit:export`).

## Redaction

Account and token identifiers use keyed hashes for correlation. Sensitive
field names are matched case-insensitively, including substrings such as
`path` and `header`. Review exports for broker credentials, cookies, tokens,
raw headers, account IDs, secret paths and session data before sharing.

## Live reconciliation

Both stdio and HTTP servers poll pending live orders at
`live_trading.reconciler_interval_seconds` (default 5 seconds). Inspect
`live_order_lifecycle_changed` events for transitions. Terminal orders leave
the backlog. Startup recovery rebuilds tracking from persisted receipts.
For uncertain outcomes, follow [incident review](incident-review.md).
