# IBKR Agent Gateway

[Connect an agent to the offline demo](getting-started-local.md) to inspect
a sample portfolio without an IBKR account. The client handles model access.
Local stdio needs no OAuth service.

| Goal | Start here | Next step |
|---|---|---|
| Use an existing installation | [Upgrade from v0.6.0](getting-started-local.md#upgrading-from-v060) | [Diagnose failures](troubleshooting.md) |
| Read an IBKR account | [Connect Client Portal](getting-started-local.md#connect-a-local-broker) | [Verify the broker session](ibkr-client-portal-gateway.md) |
| Analyze a portfolio | [Pick a profile](scopes.md#local-profiles) | [Try the analytics examples](agent-analytics.md) |
| Inspect available operations | [MCP tool registry](mcp-local.md#tool-registry) | [CLI reference](tools.md) |
| Estimate an order | [Preview and impact](order-preview.md) | [Simulate a paper order](mcp-local.md#offline-paper-simulation) |
| Use broker paper trading | [Paper orders](paper-orders.md) | [Validate the full cycle](broker-qualification.md) |
| Review live trading | [Readiness checklist](paper-to-live.md) | [Live runbook](live-runbook.md) |
| Embed the Rust SDK | [Public API](public-api.md) | [Build and test](developer-guide.md) |
| Deploy remotely | [HTTP and OAuth](remote-mcp-oauth.md) | [Deployment checks](production-readiness.md) |
| Maintain state | [Verify audit records](audit-log.md) | [Back up and restore](package-operations.md) |

For a suspected live incident, follow [emergency disable](live-runbook.md#emergency-disable)
and preserve [incident evidence](incident-review.md). Closing the gateway
does not cancel orders already at IBKR.
