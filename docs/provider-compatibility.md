# Provider Compatibility

The gateway is provider-neutral. Broker, risk, audit and MCP production modules
have no OpenAI or Anthropic SDK dependency. The official Rust MCP SDK `rmcp`
is a development-only dependency used as an independent protocol client.

## Consumer choice

This is a reusable Rust crate with a CLI, not a service that requires a
maintainer-operated deployment. Each developer or operator chooses their
integration and infrastructure:

| Usage | Configuration and authorization |
|-------|---------------------------------|
| Embedded Rust SDK | Use the public `Gateway` facade and its supported backend configuration; MCP OAuth is not required |
| Local CLI or MCP stdio | Select local configuration, scopes, backend and audit; MCP OAuth is not required |
| Remote MCP HTTP | Explicitly enable the remote service and configure HTTPS, the expected OAuth issuer/JWKS, audiences, scopes and audit |
| Sidecar read backend | Optionally reach a local Client Portal Gateway through the private relay/daemon; remote MCP OAuth remains separate |

The maintainer's own topology does not restrict these choices. Remote access
remains disabled by default and requires its security settings when enabled.
An operator may configure their compatible OAuth issuer; the crate verifies
tokens and does not provide an authorization server that issues them. Neither
an identity provider nor a model provider is hardcoded as mandatory. Broker
authentication is independent of MCP client authorization.

R054 qualifies client/transport combinations. It must track implementation,
automated protocol evidence and actual client sessions separately. Missing
external-session evidence means that combination is not yet qualified; it
does not remove the capability or require every consumer to deploy a server.

## Current evidence

Local tests launch the real CLI and exercise stdio and HTTP using the official
MCP SDK. They check initialization, scope-filtered discovery, JSON Schemas,
structured health results and authorization denials. Client-profile contracts
also execute the shipped launch arguments against mock CPAPI and the selected
audit database. These tests do not launch Cursor or Continue applications and
do not authenticate an OpenAI or Anthropic connector.

The 2026-10-22 validation run used local test services and made no provider API
call. Actual client sessions remain unverified, independently of whether the
maintainer personally deploys a service. R054 remains open for that evidence.

| Combination | Automated evidence | Actual application/provider session |
|-------------|--------------------|-------------------------------------|
| Cursor / Continue over stdio | Shipped launch profiles executed with mock CPAPI; independent SDK exercises stdio | Not yet recorded; requires no remote OAuth deployment |
| Generic MCP over HTTP/OAuth | Official SDK exercises the production listener with synthetic RS256 credentials | External issuer/TLS deployment not qualified |
| OpenAI / Anthropic remote connectors | Local protocol/schema contracts and optional deployment probe | Not yet recorded; requires an accessible HTTPS/OAuth test service |

A temporary qualification environment or an explicitly authorized operator
deployment can provide remote evidence; a permanent maintainer service is not
required. Evidence must identify the exact client, transport and configuration
tested, rather than implying universal compatibility.

## Local clients

Use these examples under `examples/mcp-clients/`:

| Client | Profile | Installation |
|--------|---------|--------------|
| MCP inspector | `generic-inspector.json` | Adapt command/args to the inspector |
| Cursor stdio | `cursor.json` | Copy server entry to Cursor MCP configuration |
| Continue | `continue.yaml` | Merge native `schema: v1` MCP server into Continue YAML |
| Continue standalone JSON | `continue.json` | Copy to `.continue/mcpServers/` |
| Cursor remote OAuth | `cursor-remote-oauth.json` | Optional future HTTPS/public OAuth client |

Customize the executable and the absolute gateway config path in each profile.
`--config` explicitly selects the operator config; `IBKR_CONFIG` is not read by
the CLI. Set the audit HMAC environment variable referenced by that config in
the launching process. Keep credentials, tokens and cookies outside profiles.
The YAML and JSON Continue examples are alternatives for the same server.

Smoke-check the chosen configuration before starting a client:

```bash
ibkr-agent --config /absolute/path/gateway.yaml mcp serve --transport stdio --describe --json
ibkr-agent --config /absolute/path/gateway.yaml mcp serve --transport stdio
```

Omit `--describe` in actual clients so the process stays attached to stdio.
A fake backend exercises local contracts; successful health reports process
liveness and does not establish an IBKR login. Enable only required scopes.

The remote Cursor profile interpolates a public `CLIENT_ID` from environment
and uses an HTTPS placeholder to customize. It embeds no client secret or
bearer token. Interactive OAuth in Continue is not claimed as validated.
Profile formats follow the official [Cursor MCP guide](https://cursor.com/docs/mcp)
and [Continue MCP guide](https://docs.continue.dev/customize/deep-dives/mcp).

## Optional deployed OAuth diagnostic

For an operator's deployed or temporary test service, first use
[remote MCP OAuth](remote-mcp-oauth.md).
With a dedicated OAuth token carrying only `ibkr:health:read` supplied through a
secure environment, run:

```bash
ibkr-agent compat-probe --endpoint https://gateway.example.com/mcp --issuer https://auth.example.com/ --token-env IBKR_COMPAT_TOKEN --json
```

The command operates independently of broker configuration and performs:
missing-token challenge, canonical resource metadata/issuer verification,
invalid-token denial, initialization, health-only discovery, health call and
account-scope denial. It sends no real credential before trusted discovery,
never follows redirects, verifies normal HTTPS certificates, uses a pooled
client, bounds each request to 5 seconds and the overall run to 30 seconds,
and caps JSON bodies at 256 KiB including chunked responses.

It prints only a summary with UTC time, endpoint, expected issuer, local probe
version, generated request correlation id, checks and elapsed time. It never
prints remote error bodies, tool payloads or credentials. Failures exit nonzero.
The JSON field `provider_qualification` is always `false`: a direct MCP probe
cannot prove a provider/client session. Health-only discovery is checked before
the deliberately forbidden account call; no successful account read is intended.
Do not use a token carrying account or write permissions for this diagnostic.

## Future external-session acceptance

For each intended client, record an actual session with exact UTC time,
client/version, model identifier when applicable, gateway commit/version,
canonical resource/issuer, granted scopes, discovered tool/schema hashes,
successful health call, correlation ids and denied access evidence. Store safe
request/response summaries, never full headers, credentials or account data.
Record failed and unavailable targets explicitly. A versioned template is
[provider-session-record.example.json](provider-session-record.example.json).

Qualify local stdio sessions in the actual Cursor/Continue application without
requiring OAuth. Qualify remote sessions separately with the configured HTTPS
endpoint and issuer. Record `not_applicable` for OAuth-only evidence fields in a
stdio record, and identify its transport explicitly. The example record is a
template, not evidence of a completed session.

OpenAI and Anthropic connectors require their genuine remote MCP calls;
local snapshots or direct HTTP probes cannot substitute for them. Their current
contracts are documented in the [OpenAI remote MCP guide](https://developers.openai.com/api/docs/guides/tools-connectors-mcp)
and [Anthropic MCP connector guide](https://platform.claude.com/docs/en/agents-and-tools/mcp-connector).
No API credentials, model selection or provider calls are required to use the
local gateway or run the automated suite. Provider sessions remain independent
from authenticated broker qualification, order approval and live enablement.
