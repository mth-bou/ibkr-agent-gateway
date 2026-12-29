# Interactive Brokers Client Portal Gateway

[Set up read-only access](getting-started-local.md#connect-a-local-broker)
after signing in through the local Client Portal Gateway. Broker credentials
and session cookies stay there. MCP authorization and model sign-in are separate.

## Session states

Check the configured session without sending account data to a model.

```bash
ibkr-agent --config "$HOME/.ibkr-reads/gateway.json" backend status --json
```

| Status | Next step |
|--------|-----------|
| `usable` | List accounts and verify the intended account. |
| `manual_action_required` | Complete or renew the login in Client Portal Gateway. |
| `unavailable` | Check the process, URL and certificate settings. |

If keepalive fails, recheck the session before relying on broker data.

## Contextual read endpoints

The [tool registry](mcp-local.md#tool-registry) distinguishes supported
adapters from sample data. For example, Client Portal can request greeks for
a known option contract. Options-chain discovery, market depth, scanners,
news, fundamentals and transfer history are available only in the demo.
Subscriptions and the selected account can further restrict broker results.

## Troubleshooting

- Compare the configured host, port and API path with the running gateway.
  Loopback requests bypass proxies. Plain HTTP is restricted to loopback.
- HTTPS verifies both the certificate chain and hostname. The certificate
  must cover the configured host. Keep `broker.allow_insecure_tls_for_localhost`
  false and the sidecar's `verify_broker_tls` true.
- For a private CA on loopback HTTPS, use `--ca-file` during setup. Supply
  a trusted PEM certificate bundle of at most 64 KiB. It replaces the public
  roots for this broker client only. CLI and MCP prioritize
  `broker.local_ca_file` over `IBKR_CPAPI_LOCAL_CA_FILE`. The [Rust SDK](public-api.md#gatewayconfig)
  accepts the environment variable.

See [connection diagnostics](troubleshooting.md) and [broker qualification](broker-qualification.md)
for additional checks.
