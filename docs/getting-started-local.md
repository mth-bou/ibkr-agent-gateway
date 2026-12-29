# Getting started locally

## First connection

The MCP client handles model selection and provider sign-in. The gateway runs
as a local process over stdio. The offline demo needs no IBKR account, LLM
key in the gateway or OAuth service.

Use Rust 1.94.1 and Cargo from the root of this checkout. The published
[v0.6.0 CLI](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.6.0/docs/getting-started-local.md)
predates `init`, `doctor` and the embedded sample data. Existing installations
should follow the [upgrade steps](#upgrading-from-v060) first.

```bash
cargo install --locked --path .
ibkr-agent init --non-interactive
ibkr-agent doctor
```

`init` creates a new private directory at `~/.ibkr-agent/`. It refuses to
overwrite an existing profile. Expect `doctor` to report simulated data,
an available account and 19 local MCP tools for the default read-only demo.

Open the file for your client in that directory. Merge the gateway entry
into the existing settings, preserve other servers and reload the client.

| Client | Generated file | Entry to import |
|--------|----------------|-----------------|
| Claude Desktop | `claude-desktop.json` | `mcpServers` in the desktop configuration |
| Cursor | `cursor.json` | `mcpServers` in `mcp.json` |
| Continue | `continue.json` | JSON file in `.continue/mcpServers/` |
| VS Code | `vscode.json` | `servers` in the MCP configuration |
| Codex | `codex.toml` | `[mcp_servers.ibkr-agent-gateway]` in `config.toml` |
| Other stdio client | `generic.json` | Executable and argument array |

Try these requests. The client may ask for permission to call tools.

| Request | Expected demo result |
|---------|----------------------|
| “List the sample accounts and their holdings.” | `DU1234567` holds 10 shares of AAPL. |
| “How would a 15% drop affect those USD positions?” | A USD 300 loss, excluding cash. |

## Profiles and diagnostics

For interactive setup, run `ibkr-agent init` in a terminal. To generate only a
Codex entry for a separate [research profile](scopes.md#local-profiles), run

```bash
ibkr-agent init --directory "$HOME/.ibkr-research" --client codex --profile research --non-interactive
ibkr-agent --config "$HOME/.ibkr-research/gateway.json" doctor
```

Use the new `codex.toml` entry in place of the demo entry. Ask for AAPL
dividends in USD. The sample total is USD 2.50. See the [analytics examples](agent-analytics.md)
and [offline paper simulation](mcp-local.md#offline-paper-simulation).

Only `doctor` looks for `~/.ibkr-agent/gateway.json` automatically. It checks
the audit chain, session and permitted account access. It can create SQLite
state and append an event. An absent default directory selects the demo.
An incomplete profile fails validation. These checks cover the gateway only.
Confirm that the client can discover and call `ibkr_accounts_list` to test
the connection from the client.

Other broker commands default to the demo. Without a configuration file,
its state persists in `~/.ibkr-agent-demo/audit.sqlite3`, separate from
the profile created by `init`. Previous shared temporary databases are ignored.
Pass `--config` explicitly. Generated entries include absolute program
and configuration paths. Update the entry if either moves.

## Connect a local broker

Start Client Portal Gateway and sign in manually. The default API URL is
`https://localhost:5000/v1/api/`. If necessary, add `--base-url` or
`--ca-file /absolute/path/ca.pem` to `init` for a [trusted local CA](ibkr-client-portal-gateway.md#troubleshooting).

```bash
ibkr-agent init --directory "$HOME/.ibkr-reads" --backend client-portal --profile read-only --non-interactive
config="$HOME/.ibkr-reads/gateway.json"
ibkr-agent --config "$config" doctor
ibkr-agent --config "$config" accounts list --json
```

Confirm that the diagnostic identifies Client Portal and that the listed
accounts match IBKR. Keep the output private. Only then import the client
entry from `~/.ibkr-reads/` and share data with an authorized provider.
See [troubleshooting](troubleshooting.md) for missing tools or connection failures.

Keep the profile directory private and store a separate backup of `audit.key`.
[Paper orders](paper-orders.md) and [live trading](live-runbook.md) require
separate setup. The Client Portal paper profile can send paper orders.

## Upgrading from v0.6.0

1. Stop older writers. [Back up the workflow database](package-operations.md)
   and preserve its original audit key and configuration.
2. Install this checkout with the command above. Keep the existing profile
   and database together. Running `init` creates independent state.
3. Review stdio permissions. Without `--config`, stdio now defaults to
   portfolio reads. Existing `auth.enabled_scopes` lists retain their grants.
   Use either that list or `auth.profile`. Transaction history and dividends
   require `ibkr:transactions:read`.
4. Run `doctor` with the intended configuration. Check the client's exact
   [startup flags and visible tools](mcp-local.md#local-stdio) before resuming.
   The gateway now hides unsupported operations and inactive trading tools.
   Outside the fake backend, missing `--paper-broker` or `--live-broker`
   options refuse writes. Check [paper](paper-orders.md) and
   [live](live-runbook.md) settings before selecting a writer.
5. Recreate [previews without a recorded account mode](order-preview.md#account-mode)
   before an estimate, approval or new submission. Existing receipts remain
   readable. Recreate trailing previews to use the nullable cost estimate.
   [Reconcile uncertain orders](live-runbook.md#resolve-an-uncertain-write)
   with the broker before another submission.
