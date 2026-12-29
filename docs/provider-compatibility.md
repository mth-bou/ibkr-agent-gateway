# Provider Compatibility

The gateway exposes provider-neutral MCP tools. Production modules have no
OpenAI or Anthropic SDK dependency. The official Rust MCP SDK `rmcp` is a
development-only dependency for protocol tests.

## Integration modes

| Mode | Requirements |
|------|--------------|
| Embedded Rust SDK | Public `Gateway` facade and supported backend configuration |
| Local CLI or MCP stdio | Local configuration, scopes, backend and audit |
| Remote MCP HTTP | Explicit activation, HTTPS, OAuth issuer/JWKS, audiences, scopes and audit |
| Sidecar read backend | Private relay/daemon and local Client Portal Gateway |

Local CLI/stdio and the embedded SDK require no MCP OAuth service. Remote MCP
is disabled by default. The configured issuer supplies tokens; the gateway
verifies them and does not implement an OAuth authorization server. Broker
session authentication is separate from MCP authorization. Sidecar role
credentials are also separate from MCP OAuth.

## Qualification status

| Client/transport | Automated evidence | Remaining validation |
|------------------|--------------------|----------------------|
| Cursor CLI stdio | Tool discovery exercised with the shipped profile and a fake backend | Health calls and scope-denial session evidence |
| Cursor IDE / Continue stdio | Launch profiles exercised with mock CPAPI; stdio protocol tested with the official MCP SDK | Actual application sessions |
| Generic MCP HTTP/OAuth | Production TCP listener exercised with synthetic RS256 credentials and the official MCP SDK | External issuer and TLS deployment |
| OpenAI / Anthropic remote connectors | Local protocol/schema contracts | Actual connector sessions against HTTPS/OAuth test infrastructure |

Automated tests cover initialization, scope-filtered discovery, JSON Schemas,
structured results, authorization denials and selected configuration/audit.
They do not authenticate actual providers or IBKR. Dated measurements are in
the source checkout's `specs/012-provider-qualification/validation.md`.

### Local discovery checks on 2026-12-29

These counts predate the [analytics tools](agent-analytics.md). Use
`mcp serve --transport stdio --describe --json` with the current profile
and its launch flags for the current tool count.

Claude Code 2.1.318 reported both generated `claude-desktop.json` entries
as connected in separate offline tests with `read-only` and fake `paper`.
Codex CLI 0.180.0 loaded the generated TOML and discovered 12 and 29 tools
respectively. These checks used isolated settings and no model sessions.
Claude Desktop itself, prompt-driven calls and provider authentication
remain unverified.

## Client profiles

[Local setup](getting-started-local.md) generates ready-to-import fragments
with absolute paths and a private gateway key file. The model provider and
credentials are configured in the MCP client. The alternative manual templates
under `examples/mcp-clients/` use environment variables.

| Profile | Usage |
|---------|-------|
| `generic-inspector.json` | Inspector command/arguments |
| `cursor.json` | Cursor stdio server entry |
| `continue.yaml` | Native Continue MCP block |
| `continue.json` | Cursor-compatible JSON import in `.continue/mcpServers/` |
| `cursor-remote-oauth.json` | Remote HTTPS/public OAuth client template |

Set the executable and absolute gateway config path. `--config` selects the
configuration; the CLI does not read `IBKR_CONFIG`. Manual profiles explicitly pass
`IBKR_AUDIT_HMAC_SECRET` to the MCP child process: Cursor uses
`${env:IBKR_AUDIT_HMAC_SECRET}`; Continue uses
`${{ secrets.IBKR_AUDIT_HMAC_SECRET }}` through its local secret resolution.
Match this name to `audit.hmac_secret_env` in the gateway configuration. For the
inspector, configure the child-process environment through the client settings.
Keep credential values outside profiles. The Continue YAML and JSON profiles
are alternative configurations.

```bash
ibkr-agent --config /absolute/path/gateway.yaml mcp serve --transport stdio --describe --json
ibkr-agent --config /absolute/path/gateway.yaml mcp serve --transport stdio
```

`--describe` prints a description and exits; omit it in actual MCP clients.
Health indicates process liveness, not an authenticated IBKR session.

The remote Cursor template interpolates a public `CLIENT_ID` from environment.
Customize its HTTPS endpoint. Interactive OAuth in Continue has not been
validated. Profile references: [Cursor MCP](https://cursor.com/docs/mcp) and
[Continue MCP](https://docs.continue.dev/customize/deep-dives/mcp).

## Deployment diagnostic

With a configured [remote MCP service](remote-mcp-oauth.md), supply a dedicated
OAuth token carrying only `ibkr:health:read` through the named environment variable:

```bash
ibkr-agent compat-probe --endpoint https://gateway.example.com/mcp --issuer https://auth.example.com/ --token-env IBKR_COMPAT_TOKEN --json
```

The diagnostic checks missing-token rejection, canonical metadata and issuer,
invalid-signature rejection, initialization, health-only discovery, a health
call and account-scope denial. It verifies metadata before sending credentials,
requires HTTPS, rejects redirects, limits requests to 5 seconds and the overall
run to 30 seconds, and caps JSON bodies at 256 KiB, including chunked responses.

The report includes UTC time, endpoint, issuer, probe/server versions,
correlation id, check results and duration. It excludes credentials, remote
error bodies and tool payloads. Failures exit nonzero. The report always sets
`provider_qualification: false`; it does not prove a provider/client session.

## Session evidence

Record client/version, transport, model when applicable, gateway commit/version,
UTC time, granted scopes, schema hashes, call outcomes and correlation ids.
Remote sessions also require resource/issuer and authentication-denial evidence.
Use `not_applicable` for OAuth-only fields in stdio records. Store redacted
summaries and evidence references, not headers, credentials or account data.
The [session record template](provider-session-record.example.json) starts with
`status: not_run` and does not establish qualification.

Actual application/provider sessions are required for qualification; snapshots
and direct protocol probes are separate evidence. Remote connector references:
[OpenAI MCP](https://developers.openai.com/api/docs/guides/tools-connectors-mcp)
and [Anthropic MCP](https://platform.claude.com/docs/en/agents-and-tools/mcp-connector).
Provider qualification does not establish broker authentication or authorize
paper/live trading.
