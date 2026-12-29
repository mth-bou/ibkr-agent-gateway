# Sidecar Relay

Use the sidecar when Client Portal Gateway runs on a different host from
the MCP gateway. Only the local daemon talks to Client Portal. It opens
outbound connections to a private relay and needs no inbound listener.

```text
MCP client --OAuth--> MCP gateway --gateway token--> private HTTPS relay
                                                        ^
                                      outbound polls / sidecar token
                                                        |
                                               local sidecar daemon
                                                        |
                                           local Client Portal Gateway
```

The relay accepts 28 typed read operations, including session keepalive.
It accepts no arbitrary URLs, headers, HTTP methods or order writes.
[Tool availability](mcp-local.md#tool-registry) depends on the local broker
adapter and permissions. Credentials and browser login stay on the broker
host. A missing session returns `BROKER_SESSION_REQUIRED`.

## Configure the three roles

Copy the examples under `config/` to private, operator-owned paths.

- [Relay server settings](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.6.0/config/relay-server.example.yaml)
  define a persistent SQLite pairing and audit database, loopback listener,
  identity, credential sources and capacity limits.
- [Local daemon settings](https://github.com/mth-bou/ibkr-agent-gateway/blob/v0.6.0/config/sidecar-daemon.example.yaml)
  define the relay URL, matching identity and local Client Portal endpoint.
  Keep `verify_broker_tls: true`. For a private broker CA, set
  [`IBKR_CPAPI_LOCAL_CA_FILE`](ibkr-client-portal-gateway.md) on the daemon host.

Both files use `--settings` independently of the gateway's `--config`.
Set `enabled: true` in each reviewed copy. Match `sidecar_id` and
`remote_instance_id` exactly across the two files. Each ID accepts 1–128
ASCII letters, digits, hyphens or underscores. Set the daemon heartbeat
interval below the relay heartbeat timeout.

Provision separate random credentials through the service environment.
Use 32–256 printable non-space ASCII characters per value. Keep secrets
out of settings, command arguments and diagnostics.

| Example variable | Required by | Purpose |
|---|---|---|
| `IBKR_RELAY_SIDECAR_TOKEN` | Relay and daemon | Session, poll, heartbeat and result |
| `IBKR_RELAY_GATEWAY_TOKEN` | Relay and gateway | Read dispatch |
| `IBKR_RELAY_AUDIT_KEY` | Relay | Stable audit HMAC key |

The two role tokens must differ. The relay can select its environment
variable names, and the daemon can select its token source. The gateway
always reads `IBKR_RELAY_GATEWAY_TOKEN`. Preserve the audit key separately
from the database across restarts.

On the relay host, create the database parent directory (`data` in the
example). Place the loopback listener behind a private HTTPS reverse proxy.

```bash
mkdir -p data
ibkr-agent sidecar serve --settings /private/relay-server.yaml
```

On the broker host, sign in to Client Portal Gateway manually and start
the daemon.

```bash
ibkr-agent sidecar run --settings /private/sidecar-daemon.yaml
```

Both processes stop on Ctrl-C or SIGTERM. The daemon reconnects after
network failures with bounded backoff and jitter. Authentication or
revocation failures stop it. A broker keepalive every 60 seconds can extend
a session. Expired sessions require a new manual login.

## Connect the gateway

Keep the gateway's audit and authorization settings and select the relay
as its read backend.

```yaml
broker:
  backend: sidecar_relay
  base_url: https://relay.example.com/
  allow_insecure_tls_for_localhost: false
```

Relay clients verify HTTPS certificates. Only literal loopback IPs such as
`http://127.0.0.1:8090/` allow HTTP in local tests. Relay URLs must use the
root path and omit credentials, query and fragment.

Supply the gateway token and verify the session and intended accounts.

```bash
ibkr-agent --config /private/gateway-relay.yaml backend status --json
ibkr-agent --config /private/gateway-relay.yaml accounts list --json
```

The SDK accepts `GatewayConfig::sidecar_relay(url)` with a parsed `url::Url`
and the same token source. For [remote MCP](remote-mcp-oauth.md), configure
OAuth separately and restrict clients to the necessary read scopes.

## Session, bounds and revocation

SQLite persists the pairing. Each request authenticates its role. Session and
request IDs bind replies to one active lease. The relay rejects stale,
repeated or foreign replies. Replacement, revocation, expiry or disconnect
abort pending reads. The relay never automatically reissues dispatched reads.

| Bound | Default or fixed limit | Configurable range |
|---|---|---|
| Relay HTTP handlers before authentication | 128 | Fixed |
| Pending requests | 32 | 1–128 |
| Concurrent daemon reads | 32 | 1–128 |
| Request or response body | 1 MiB | Fixed |
| Request body read | 5 s | Fixed |
| Local broker read | 8 s | Fixed |
| Relay dispatch wait | 12 s | Fixed |
| HTTP connect / entire exchange | 3 s / 20 s | Fixed |
| Relay heartbeat timeout | 45 s | 2–300 s |
| Session lifetime | 300 s | Above heartbeat timeout, up to 3,600 s |
| Daemon heartbeat | 10 s | 1–10 s |

The relay audits broker reads before forwarding and records their outcomes.
It logs session starts and disconnects, job deliveries, refusals and failures.
Successful heartbeats and empty polls add no audit entries. The relay rejects
secret-like request data, scrubs responses and errors, and reports unavailability
at capacity.

To revoke a binding, run this command on the relay host with the active
settings and the existing file-backed database. The command checks that
the stored binding matches the configured identities before revoking it.

```bash
ibkr-agent sidecar revoke --settings /private/relay-server.yaml
```

Revocation invalidates in-flight results and survives restart. There is no
unrevoke command. A replacement needs a new identity and rotated credentials.

Legacy `sidecar identity create`, `pairing create`, `session create` and
`relay accept` commands simulate records locally. Their JSON output includes
`"simulation": true`. They cannot bind a relay or forward requests. The legacy
`sidecar pairing revoke` exits with an error and points to the durable command
above.

## Local evidence and remaining qualification

[Local tests](testing.md) cover relay and daemon processes with mock broker
responses, reconnect, role separation, revocation and shutdown. Test the HTTPS
proxy, broker session expiry, concurrent load, restart and service supervision
on both hosts. Back up the separate pairing database and its key and rehearse
recovery without reviving a revoked binding.
