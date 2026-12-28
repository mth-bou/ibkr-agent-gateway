# Contract: Provider Compatibility

Provider compatibility must preserve broker, risk, order and audit semantics.
Production modules have no provider SDK dependencies. An independent MCP SDK
is allowed as a development dependency; provider code belongs in examples or
`src/internal/provider_compat/`, never separate obsolete `crates/` paths.

Local contracts cover schemas, scope-filtered discovery, redaction, protocol
errors and successful read-only calls. Shipped stdio profiles must explicitly
select operator configuration. HTTP discovery publishes canonical absolute
metadata URLs and authorization issuer identifiers from trusted configuration.

Actual qualification requires genuine OpenAI/Anthropic/Cursor/Continue sessions,
exact versions, transport, UTC timestamps, safe correlated results and denial
evidence. Local stdio sessions require no OAuth. Remote connector sessions
require an accessible HTTPS/OAuth test service. Snapshots, templates and direct
MCP probes are protocol evidence, not actual application/provider sessions.

Supported modes include embedded SDK, CLI, local MCP stdio, secured remote MCP
HTTP and optional sidecar reads. Remote access requires explicit activation,
authorization and audit configuration.

Follow [the operator guide](../../../docs/provider-compatibility.md) and
[phase 012](../../012-provider-qualification/tasks.md) for the current evidence.
