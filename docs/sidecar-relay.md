# Sidecar Relay

The sidecar connects a remote gateway to a manually authenticated Client Portal
Gateway on the operator's local machine. `sidecar serve` runs the private relay;
`sidecar run` maintains outbound pooled HTTP long polls, heartbeats, session
renewal and reconnect. The local machine opens no inbound listener. Local
network tests exercise these running services, including separate CLI processes
and a mock Client Portal server. Real IBKR and deployed TLS/OAuth qualification
remain separate tasks in [production readiness](production-readiness.md).

```text
MCP client --OAuth--> MCP gateway --gateway token--> private HTTPS relay
                                                        ^
                                      outbound polls / sidecar token
                                                        |
                                               local sidecar daemon
                                                        |
                                           local Client Portal Gateway
```

The relay carries the closed, typed `IbkrBackend` read interface: 28 operations
for session/keepalive, accounts, portfolio, contracts, market data, orders/status,
executions and contextual reads. Unsupported local CPAPI capabilities still
refuse. The protocol accepts no arbitrary URL, HTTP method/header or order-write
operation. Paper/live writers do not cross the relay. Broker cookies, session
headers and credentials stay on the local host; IBKR browser login remains a
manual local action. A missing session returns `BROKER_SESSION_REQUIRED` with a
local login action instead of attempting authentication remotely.

## Configure the Three Roles

Copy the shipped settings examples to private operator-owned files:

- [Relay server settings](../config/relay-server.example.yaml): shared SQLite
  pairing/audit database, loopback listener and bounded resource settings.
- [Local daemon settings](../config/sidecar-daemon.example.yaml): matching
  identity, remote HTTPS relay and local Client Portal URL.

These are standalone `RelaySettings` and `DaemonSettings` files loaded with
`--settings`. Set `enabled: true` explicitly in each reviewed copy. They do not
use the gateway's old `sidecar:` / `safety.sidecar_enabled` configuration blocks.
Choose a daemon heartbeat interval below the relay heartbeat timeout. The
stable `sidecar_id` and `remote_instance_id` must match in both files. Only
ASCII letters, digits, `-` and `_` are accepted, with a maximum of 128 characters.

Provision credentials through the environment or your service's secret manager:

| Environment variable in the examples | Provision to | Purpose |
|-------------------------------------|--------------|---------|
| `IBKR_RELAY_SIDECAR_TOKEN` | Relay server and local daemon | Session, poll, heartbeat and result role |
| `IBKR_RELAY_GATEWAY_TOKEN` | Relay server and MCP/CLI/SDK gateway | Read-dispatch role |
| `IBKR_RELAY_AUDIT_KEY` | Relay server | Stable audit HMAC key |

The first two names are configurable in relay settings; the daemon's token name
is configurable too. The gateway backend always reads
`IBKR_RELAY_GATEWAY_TOKEN`. Credential values must contain 32–256 printable,
non-space ASCII characters. Use independent cryptographically random values
with more than 32 characters; the two role tokens must differ. Keep values out
of YAML, command arguments, source control and diagnostic output. Persist the
audit key and database together across restarts.

On the relay host, create the parent directory for the configured database and
start the listener behind your private HTTPS reverse proxy:

```bash
mkdir -p data
ibkr-agent sidecar serve --settings /private/relay-server.yaml
```

On the machine running Client Portal Gateway, manually log in locally, then:

```bash
ibkr-agent sidecar run --settings /private/sidecar-daemon.yaml
```

Both commands stop on Ctrl-C or SIGTERM. Network failures reconnect with bounded
jittered backoff; authentication or revoked-pairing failures stop the daemon.
The daemon sends local broker keepalive every 60 seconds. Keepalive cannot log
in again after session expiry.

## Connect the Gateway

Copy your ordinary gateway configuration, preserve its auth/audit settings, and
select the relay read backend:

```yaml
broker:
  backend: sidecar_relay
  base_url: https://relay.example.com/
  allow_insecure_tls_for_localhost: false
```

Supply `IBKR_RELAY_GATEWAY_TOKEN` to that gateway process. Remote MCP continues
to use its existing `remote_mcp` OAuth/JWKS and safety settings; the relay's
private bearer role does not replace MCP authorization. Restrict remote scopes
to the reads needed by clients. See [remote-mcp-oauth.md](remote-mcp-oauth.md).

Verify connectivity through the gateway, using the same explicit configuration:

```bash
ibkr-agent --config /private/gateway-relay.yaml backend status --json
ibkr-agent --config /private/gateway-relay.yaml accounts list --json
```

An SDK application can select the same read transport with
`GatewayConfig::sidecar_relay(url)`, supplying a parsed `url::Url` and the same
gateway-token environment variable. The high-level SDK surface remains session
status, keepalive, account listing and contract search.

Relay clients require HTTPS with normal certificate validation. HTTP is accepted
only for a literal loopback IP such as `http://127.0.0.1:8090/` in local tests;
`http://localhost` is refused. Relay URLs cannot contain credentials, query,
fragment or a non-root path. The backend factory refuses TLS-bypass settings
for this backend. The local broker connection can use a
[private loopback CA](ibkr-client-portal-gateway.md).

## Session, Bounds and Revocation

Pairing is provisioned from the two stable IDs in relay settings and persisted
in SQLite. Each request authenticates its role. Session IDs and request IDs bind
replies to one active lease; stale, repeated or foreign replies refuse. Relay
server time controls heartbeat expiry and session renewal. Replacement,
revocation, expiry or disconnect abort pending reads; an already dispatched
read is not transparently reissued.

| Bound | Current value |
|-------|---------------|
| Relay HTTP admission | 128 simultaneous handlers, before auth/body reads |
| Pending requests | Default 32; configurable 1–128 |
| Daemon concurrent reads | Default 32; configurable 1–128 |
| Request/response body | 1 MiB maximum |
| Relay request body read | 5 seconds |
| Local broker read | 8 seconds |
| Relay dispatch wait | 12 seconds |
| HTTP connect / whole exchange | 3 / 20 seconds |
| Relay heartbeat timeout | Default 45 seconds; configurable 2–300 |
| Session lifetime | Default 300 seconds; greater than heartbeat timeout, at most 3600 |
| Daemon heartbeat | Default 10 seconds; configurable 1–10 |

Durable audit precedes forwarding and records the result. Requests containing
secret-like data refuse; responses and error text are scrubbed at the relay
boundary. Backpressure returns an unavailable error instead of growing an
unbounded queue.

Revoke the configured binding on the relay host, with the same settings and
persistent database used by the running service:

```bash
ibkr-agent sidecar revoke --settings /private/relay-server.yaml
```

Revocation is checked on active calls and persists across relay restarts. It
invalidates in-flight results before they reach the gateway. There is no
unrevoke command; restarting a revoked configuration does not reactivate it.
Provisioning a replacement identity and rotating its credentials is an explicit
operator action. Back up the pairing/audit database rather than recreating it
as a recovery shortcut.

The older `sidecar identity`, `pairing`, `session` and `relay accept` commands
remain local protocol/state primitives. In particular, `sidecar pairing revoke`
prints a legacy record; use `sidecar revoke --settings ...` to revoke the
running network binding durably.

## Local Evidence and Remaining Qualification

`tests/integration_sidecar_network.rs` exercises the network relay, all typed
read adapters, authentication-role separation, bounded input, renewal,
reconnect, persisted revocation, missing manual login and served MCP stdio.
Its process test launches actual `sidecar serve` / `sidecar run`, bridges mock
CPAPI responses, restarts the relay and verifies SIGTERM shutdown. Unit tests
cover server-time expiry, stale replies, replacement, admission and queue
backpressure. See [testing.md](testing.md) for commands.

These tests establish local network behavior with fake or mock broker data.
They do not establish authenticated IBKR access, external MCP provider sessions,
private TLS proxy configuration, target-host restarts, backup/restore or
production load. Qualify those on the intended deployment before relying on
this topology operationally.
