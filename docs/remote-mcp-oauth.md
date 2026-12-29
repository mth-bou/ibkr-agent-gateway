# Remote MCP OAuth/OIDC

Remote MCP is disabled by default. Enabling it requires both the remote MCP
configuration block and the explicit safety flag, so an incomplete deployment
fails closed instead of exposing unauthenticated broker tools.

## Generate an endpoint profile

Prepare the configuration offline, using the public URLs of the intended
service and trusted authorization server. The following example uses sample
broker data and a new directory.

```bash
ibkr-agent init --non-interactive --directory "$HOME/.ibkr-remote" --client remote \
  --remote-url https://gateway.example.com/mcp --issuer https://auth.example.com/ \
  --jwks-url https://auth.example.com/.well-known/jwks.json
ibkr-agent --config "$HOME/.ibkr-remote/gateway.json" doctor
ibkr-agent --config "$HOME/.ibkr-remote/gateway.json" mcp serve --transport http --enable-remote-mcp --describe --json
```

The generated profile allows `read-only` or `research` permissions. The MCP
resource is also the accepted audience. Check the exact issuer, including any
trailing slash. The files `remote.json` and `cursor-remote-oauth.json` contain
the public endpoint and requested scopes. The Cursor template references
`IBKR_MCP_OAUTH_CLIENT_ID`. Provision the issuer, registered client and HTTPS
proxy separately. Initialization and inspection open no listener.
Omitting `--describe` starts the service on `127.0.0.1:8080` by default.

## Manual configuration

The CLI YAML or JSON config uses `safety.remote_mcp_enabled`. The public Rust
`GatewayConfiguration` struct exposes the equivalent SDK-facing field as
`safety.remote_public_mcp_enabled`.

Minimum configuration fields:

- `remote_mcp.enabled: true`
- `remote_mcp.resource`: exact canonical public HTTPS MCP URL, without credentials, query or fragment
- `remote_mcp.issuer`: expected OIDC issuer
- `remote_mcp.jwks_url`: JWKS endpoint used for token signature checks
- `remote_mcp.audiences`: accepted token audiences/resources
- `remote_mcp.allowed_scopes`: gateway scopes that may be granted remotely
- `remote_mcp.token_id_hmac_secret_env` or `remote_mcp.token_id_hmac_secret_file`
  supplies a separate secret for token ID correlation (at least 32 random bytes)
- `remote_mcp.rate_limit_max_requests`: requests per TCP peer and per verified
  principal per window. Forwarding and session headers do not select quotas.
  Clients behind the same proxy share its peer budget. The in-memory table
  accepts up to 4096 keys per process and refuses new keys at capacity.
- `remote_mcp.rate_limit_window_seconds`: rate-limit window duration
- `remote_mcp.max_connections`: concurrent HTTP connections accepted by the
  transport before returning `503`
- `safety.remote_mcp_enabled: true`

The CLI HTTP transport is functional when `--describe` is omitted:

```bash
ibkr-agent --config config/remote.example.yaml mcp serve --transport http --enable-remote-mcp --bind 0.0.0.0:8080
```

It binds the configured address and serves canonical protected-resource metadata
at `/.well-known/oauth-protected-resource/mcp` for a resource ending in `/mcp`.
The root `/.well-known/oauth-protected-resource` remains a compatibility alias.
Expose both public GET paths through the HTTPS proxy. It accepts JSON-RPC MCP requests at
`POST /mcp`. The implementation intentionally uses a small bounded HTTP/1.1
server: it validates `Content-Length`, caps headers and bodies, returns one
response per connection, caps concurrent connections, applies configured rate
limits, and routes authorized requests through the same tool handlers as stdio.

A `401` publishes an absolute `WWW-Authenticate: Bearer resource_metadata="..."`
URL derived only from the trusted `remote_mcp.resource`, never request `Host`
or forwarding headers. The metadata lists `authorization_servers: [issuer]`,
not the URL of the issuer's discovery document. `metadata_url` is optional;
`jwks_url` remains internal verifier configuration and is not published as a
resource signing-key URL. Missing or malformed Bearer credentials receive a
challenge before fetching JWKS, including when the issuer is unavailable.
Authorization denials still require a durable audit record; audit failure
returns `503` rather than proceeding. These discovery rules follow
[RFC 9728](https://www.rfc-editor.org/rfc/rfc9728.html#section-3.1).

Broker authentication remains separate from MCP client authorization; MCP
bearer tokens must never be forwarded to IBKR.

Example configuration shape:

```yaml
remote_mcp:
  enabled: true
  bind_address: 0.0.0.0:8080
  resource: https://gateway.example.com/mcp
  issuer: https://auth.example.com/
  jwks_url: https://auth.example.com/.well-known/jwks.json
  metadata_url: https://auth.example.com/.well-known/openid-configuration
  audiences:
    - https://gateway.example.com/mcp
  allowed_scopes:
    - ibkr:health:read
    - ibkr:accounts:read
    - ibkr:portfolio:read
    - ibkr:positions:read
    - ibkr:marketdata:read
    - ibkr:orders:read
    - ibkr:audit:read
  clock_skew_seconds: 60
  rate_limit_max_requests: 120
  rate_limit_window_seconds: 60
  max_connections: 64
  token_id_hmac_secret_env: IBKR_REMOTE_TOKEN_HMAC_SECRET

safety:
  remote_mcp_enabled: true
```

The authorization scheme is case-insensitive; one or more ASCII spaces may
separate `Bearer` from the token. Token contents remain case-sensitive and
still require signature, issuer, audience, expiry and scope verification.
See [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html#section-11.1) and
[RFC 6750](https://www.rfc-editor.org/rfc/rfc6750.html#section-2.1).

Request behavior:

- missing, malformed, expired, wrong issuer, wrong audience, or bad signature:
  `401` with `WWW-Authenticate` and protected-resource metadata
- valid token with missing tool scope: `403`
- repeated authorization attempts from the same forwarded IP or MCP session:
  `429`
- concurrent connections beyond `remote_mcp.max_connections`: `503`
- valid token with the required scope: the request is authorized and the token
  is not included in downstream broker calls or audit payloads
- valid UUID `x-request-id` and `mcp-session-id` headers are preserved for
  request/session correlation; missing or malformed values are replaced with
  gateway-generated ids
- `initialize` and `tools/list` validate the bearer token without a single
  required tool scope; visible tools are filtered to the token scopes allowed
  by `remote_mcp.allowed_scopes`
- `tools/call` requires the called tool scope before any backend access or
  writer call; authorization and scope denials themselves are audited

Production builds validate RS256 JWTs against RSA JWKS keys. HS256 and JWKS
`oct` key material are compiled only with the `unstable-internal-test-support`
feature for deterministic local and CI coverage. Adding ES256 provider keys
should stay inside the OAuth verifier without changing broker-core modules or
tool schemas.
