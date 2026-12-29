# Getting Started Locally

## First connection

An MCP client runs the gateway as a local process. The client handles model
selection and provider sign-in. The gateway needs no LLM key or hosted OAuth
service for stdio. The default profile uses embedded sample data and grants
portfolio reads without order submission.

Install the current checkout and accept the default choices for an offline demo.

```bash
cargo install --locked --path .
ibkr-agent init
ibkr-agent doctor
```

Open the matching file in `~/.ibkr-agent/`. Merge its server entry into the
client settings, then restart or reload the client. Keep other servers intact.
The executable and configuration paths are absolute. If the executable moves,
update its path in the client.

| Client | Generated file | Entry to import |
|--------|----------------|-----------------|
| Claude Desktop | `claude-desktop.json` | `mcpServers` in the desktop configuration |
| Cursor | `cursor.json` | `mcpServers` in `mcp.json` |
| Continue | `continue.json` | JSON file in `.continue/mcpServers/` |
| VS Code | `vscode.json` | `servers` in the MCP configuration |
| Codex | `codex.toml` | `[mcp_servers.ibkr-agent-gateway]` in `config.toml` |
| Other stdio client | `generic.json` | Executable and argument array |

Try asking the client to list the sample accounts and summarize their
positions. The default demo profile exposes 19 tools, including
`ibkr_accounts_list` and `ibkr_positions_list`. The client may request
permission to call tools. Only share data with an authorized model provider.

## Profiles and diagnostics

`init` prompts on a terminal. With `--non-interactive`, `--json` or redirected
input it uses defaults for omitted options. It requires a new directory and
never replaces client settings, gateway configuration or existing keys.
Use `--client codex` or another client name to generate a single format.
See [permission profiles](scopes.md#local-profiles),
[agent analytics examples](agent-analytics.md) and
[local paper simulation](mcp-local.md#offline-paper-simulation).

```bash
ibkr-agent init --directory "$HOME/.ibkr-research" --client codex --profile research --non-interactive
ibkr-agent --config "$HOME/.ibkr-research/gateway.json" doctor --json
```

`doctor` reads `~/.ibkr-agent/gateway.json` unless given `--config`. If the
default directory is absent, it checks the embedded demo. An incomplete
installation fails closed. It verifies the local audit chain, checks the
session and permitted account access, then reports the expected stdio tool
count for the generated profile. It may create the SQLite database and append
an audit event. It does not recover orders, test remote OAuth, authenticate a
model or place orders. For custom MCP launch flags, inspect that exact
command with `--describe --json`.

Other broker commands require an explicit `--config` to use an installed
profile. Without it, the CLI runs the embedded demo with local temporary
SQLite state. Standalone stdio defaults to portfolio reads.

```bash
ibkr-agent accounts list --json
ibkr-agent positions list --account DU1234567 --json
ibkr-agent mcp serve --transport stdio --describe --json
```

## Connect a local broker

Start Client Portal Gateway and sign in manually. Use a separate profile.

```bash
ibkr-agent init --directory "$HOME/.ibkr-reads" --backend client-portal --profile read-only --non-interactive
ibkr-agent --config "$HOME/.ibkr-reads/gateway.json" doctor
```

The default URL is `https://localhost:5000/v1/api/`. Pass `--base-url` to
change it and `--ca-file /absolute/path/ca.pem` for a trusted private loopback
CA. See [TLS and login troubleshooting](ibkr-client-portal-gateway.md).
Import the new client entry only after checking the selected backend.

The Client Portal paper profile requires a DU account via the prompt or
`--paper-account`. Its generated client uses the broker paper writer.
The live profile starts disabled with a refusing writer. See
[paper orders](paper-orders.md) and the [live runbook](live-runbook.md).

Protect the entire profile directory. Back up the audit key separately from
the database. See [package operations](package-operations.md),
[remote OAuth](remote-mcp-oauth.md) and [provider compatibility](provider-compatibility.md).
