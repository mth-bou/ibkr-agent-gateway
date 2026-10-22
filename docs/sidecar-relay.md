# Sidecar Relay

The planned sidecar relay connects a remote MCP gateway to a local Client
Portal Gateway without exposing IBKR session material remotely. The repository
currently implements identity, pairing, heartbeat and request-safety primitives.
It does not include a persistent authenticated network daemon, broker tunnel or
automatic reconnect workflow. The topology below remains an integration goal.

Required gates for a remote deployment:

- remote MCP OAuth is already enabled and validates the MCP client token
- the local sidecar has an explicit pairing record for the remote instance
- the relay session is bound to the paired sidecar id
- heartbeat is valid and the relay session has not expired
- the local Client Portal Gateway session is usable

The sidecar does not automate retail IBKR browser login. If the local Client
Portal Gateway requires authentication, the remote gateway must return a manual
local action requirement instead of attempting login automation.

Sensitive material is not forwarded to MCP clients. Forwarded broker requests
carry the tool name, required scope, request id, and a payload hash. Cookies,
authorization headers, tokens, credentials, secrets, and local filesystem paths
are refused before forwarding.

Typical local flow:

```bash
ibkr-agent sidecar identity create --public-key <public-key> --display-name laptop --json
ibkr-agent sidecar pairing create \
  --remote-instance-id remote-1 \
  --sidecar-id sidecar-example \
  --user-id local-user \
  --ttl-seconds 300 \
  --json
ibkr-agent sidecar session create \
  --remote-instance-id remote-1 \
  --sidecar-id sidecar-example \
  --ttl-seconds 300 \
  --json
ibkr-agent sidecar relay accept \
  --remote-instance-id remote-1 \
  --sidecar-id sidecar-example \
  --tool-name ibkr_accounts_list \
  --scope ibkr:accounts:read \
  --payload-json '{}' \
  --json
```

The CLI currently exposes relay primitives for operator and integration
workflows: identity creation, pairing records, relay sessions, and request
sanitization. It is not a long-running sidecar daemon and it does not persist or
heartbeat a local relay process by itself.

Both the CLI YAML config and the SDK `GatewayConfiguration` model sidecar
enablement as fail-closed. A remote deployment must satisfy all of:

- `sidecar.enabled: true` (CLI YAML or SDK config);
- `safety.sidecar_enabled: true` — the independent safety flag is now loaded
  from `CliConfigFile.safety.sidecar_enabled` and the SDK
  `GatewayConfiguration.safety.sidecar_enabled`;
- `sidecar.remote_relay_url` and `sidecar.local_client_portal_base_url`
  configured;
- `sidecar.heartbeat_timeout_seconds > sidecar.heartbeat_interval_seconds`;
- remote MCP OAuth already enabled and validated.

If any item is missing the gateway refuses to start with
`CONFIG_SIDECAR_FORBIDDEN` or `CONFIG_INVALID` before serving relay traffic.
