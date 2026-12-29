# Remote MCP OAuth/OIDC

Remote HTTP is optional and disabled by default. Local clients can use
[stdio](getting-started-local.md) without a hosted identity service. For
HTTP, provision the authorization server, registered client and HTTPS proxy
separately. Keep MCP bearer tokens out of broker requests and logs.

## Generate an endpoint profile

This offline example uses sample broker data. Substitute the public endpoint
and trusted issuer URLs. The issuer must match exactly, including any
trailing slash.

```bash
ibkr-agent init --non-interactive --directory "$HOME/.ibkr-remote" --client remote \
  --remote-url https://gateway.example.com/mcp --issuer https://auth.example.com/ \
  --jwks-url https://auth.example.com/.well-known/jwks.json
config="$HOME/.ibkr-remote/gateway.json"
ibkr-agent --config "$config" doctor
ibkr-agent --config "$config" mcp serve --transport http --enable-remote-mcp --describe --json
```

`init` accepts `read-only` or `research` for remote use and sets the resource
as the accepted audience. The client files `remote.json` and
`cursor-remote-oauth.json` list the endpoint and requested scopes. The
Cursor template references `IBKR_MCP_OAUTH_CLIENT_ID`. Inspection starts no
listener. To serve behind the proxy, use the same configuration.

```bash
ibkr-agent --config "$config" mcp serve --transport http --enable-remote-mcp --bind 127.0.0.1:8080
```

## Manual configuration

For CLI YAML or JSON, enable both `safety.remote_mcp_enabled` and
`remote_mcp.enabled`. The SDK safety field is `remote_public_mcp_enabled`.
The CLI's `--bind` value (default `127.0.0.1:8080`) overrides the file.

| Fields under `remote_mcp` | Configuration |
|---|---|
| `resource` | Public HTTPS URL ending in `/mcp`, without credentials, query or fragment |
| `issuer`, `jwks_url` | Trusted HTTPS issuer and signing key endpoint |
| `audiences`, `allowed_scopes` | Accepted audiences and maximum remote permissions |
| `token_id_hmac_secret_file` or `token_id_hmac_secret_env` | One [key source](package-operations.md#profile-key-files) independent of the audit key |
| `clock_skew_seconds` | Default 60, maximum 300 |
| `rate_limit_max_requests`, `rate_limit_window_seconds` | Default 120 requests per 60 seconds |
| `max_connections` | Default 64 concurrent connections |

## Proxy and discovery

Forward `POST /mcp` and both public metadata routes for a resource at `/mcp`.

- `GET /.well-known/oauth-protected-resource/mcp` serves the canonical metadata.
- `GET /.well-known/oauth-protected-resource` is a compatibility alias.

The [resource challenge](https://www.rfc-editor.org/rfc/rfc9728.html#section-3.1)
derives its metadata URL solely from the configured resource.
`authorization_servers` lists the issuer. The verifier keeps `jwks_url`
private. The HTTP/1.1 listener expects one request per connection. Send
`Content-Length` for the JSON body. Limits are 16 KiB for headers, 1 MiB
for the body and 10 seconds each for reading and writing.

## Authorization and diagnostics

Production builds verify RS256 JWTs against RSA keys, checking issuer,
audience, time claims and permissions. Symmetric test keys require
`unstable-internal-test-support`. Leave that feature disabled in deployments.
`initialize` and `tools/list` require
authentication. Discovery intersects token permissions with allowed scopes
and backend capabilities. `tools/call` enforces the requested operation's
scopes. Inspect the [MCP result](mcp-local.md#result-contract) even on HTTP 200.

The gateway caches signing keys for ten minutes. An unknown JWT `kid` can
trigger an earlier refresh from the configured JWKS URL. These attempts are
limited to one every 30 seconds per endpoint, including failed attempts.
Tokens still require a matching key and a valid signature.

| Status | Check |
|---|---|
| `401` | Inspect the Bearer challenge and token validity. A missing Bearer credential gets a challenge before any JWKS request. |
| `403` | Check the request origin and the token's tool scope. |
| `429` | Check the TCP peer quota before authorization and the verified user quota after authorization. Clients behind a proxy share its peer budget. |
| `503` | Check connection capacity, JWKS availability and durable authorization audit writes. |

Each process tracks up to 4,096 rate-limit keys and refuses new keys at
capacity. Forwarded addresses and MCP session headers cannot select quotas.
Valid UUID `x-request-id` and `mcp-session-id` headers provide correlation.
The gateway replaces absent or malformed IDs. When clients send `Origin`,
use the configured resource's origin or a loopback origin on the listener
port. Validate the public endpoint with the
[deployment diagnostic](provider-compatibility.md#deployment-diagnostic).
