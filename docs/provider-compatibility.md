# Provider compatibility

Clients choose and authenticate the model. The gateway implements MCP
without production dependencies on a model provider SDK. The Rust MCP SDK
`rmcp` is used in protocol tests.

## Integration modes

| Mode | Setup |
|------|-------|
| [Local stdio](getting-started-local.md) | The client launches a child process with a local profile. No hosted OAuth service is required. |
| [Remote HTTP](remote-mcp-oauth.md) | A connector reaches an explicitly enabled HTTPS endpoint. An external issuer supplies tokens that the gateway validates. |
| [Embedded Rust](public-api.md) | The host constructs a gateway and handles application authorization. |

Broker login is separate in all modes. The optional [sidecar](sidecar-relay.md)
uses its own credentials for remote reads.

## Client profiles

Use [generated client entries](getting-started-local.md#first-connection)
for absolute paths and a private key file. The manual templates in
`examples/mcp-clients/` accept these settings.

| Template | Configuration |
|----------|---------------|
| `generic-inspector.json` | Set the executable, configuration path and child environment in the inspector. |
| `cursor.json` | Resolve `IBKR_AUDIT_HMAC_SECRET` with `${env:IBKR_AUDIT_HMAC_SECRET}`. |
| `continue.yaml` or `continue.json` | Use one file in `.continue/mcpServers/` and resolve `${{ secrets.IBKR_AUDIT_HMAC_SECRET }}`. |
| `cursor-remote-oauth.json` | Set the HTTPS endpoint and the public client ID via `IBKR_MCP_OAUTH_CLIENT_ID`. |

For manual stdio templates, set an absolute path after `--config`. Match
`audit.hmac_secret_env` to the child environment variable. The CLI ignores
`IBKR_CONFIG`. Keep secret values outside templates. When the client
cannot find `ibkr-agent`, set the full path to the executable. Check its
arguments with [local inspection](mcp-local.md#local-stdio).
See [Cursor MCP](https://cursor.com/docs/mcp) and [Continue MCP](https://docs.continue.dev/customize/deep-dives/mcp).

## Deployment diagnostic

For a configured remote endpoint, replace the example URLs and supply a
dedicated token with only `ibkr:health:read` through `IBKR_COMPAT_TOKEN`.

```bash
ibkr-agent compat-probe --endpoint https://gateway.example.com/mcp --issuer https://auth.example.com/ --token-env IBKR_COMPAT_TOKEN --json
```

The probe verifies metadata before sending credentials. It checks issuer,
missing-token and invalid-signature rejection, initialization, tool discovery,
health and account-scope denial. It requires HTTPS, rejects redirects and
limits JSON bodies to 256 KiB. Requests time out after 5 seconds and the full
run after 30 seconds.

Failures exit nonzero. The report records timing, versions, endpoint, issuer,
correlation ID and outcomes. It excludes credentials and tool payloads.
`provider_qualification` remains false even on success.

## Qualification status

| Client or transport | Recorded evidence | Still to verify |
|---------------------|-------------------|-----------------|
| Cursor CLI over stdio | Discovery with the shipped profile and demo | Health call and scope denial |
| Cursor IDE and Continue | Launch profiles with simulated Client Portal and SDK protocol tests | Actual application sessions |
| MCP HTTP with OAuth | TCP listener with synthetic RS256 tokens and protocol tests | External issuer and TLS deployment |
| [OpenAI](https://developers.openai.com/api/docs/guides/tools-connectors-mcp) and [Anthropic](https://platform.claude.com/docs/en/agents-and-tools/mcp-connector) connectors | Local protocol and schema tests | Authenticated connector sessions |

### Local discovery checks on 2026-12-29

Claude Code 2.1.318 reported both generated `claude-desktop.json` entries
connected in separate read-only and fake paper tests. Codex CLI 0.180.0
loaded the generated TOML and discovered 12 and 29 tools respectively.
These isolated checks predate the [analytics tools](agent-analytics.md).
They exercised neither Claude Desktop nor authenticated model sessions.
Use [transport inspection](mcp-local.md#local-stdio) for current counts.

## Session evidence

Record each client and transport separately in the [session template](provider-session-record.example.json).
Include versions, model where applicable, gateway revision, UTC time,
granted scopes, schema hashes, outcomes and correlation IDs. For remote
sessions include resource, issuer and authentication denials. Use
`not_applicable` for OAuth fields in stdio records. Keep only redacted
summaries and evidence references. [Broker qualification](broker-qualification.md)
is independent of provider compatibility.
