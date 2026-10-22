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
evidence. Local stdio application sessions need no OAuth deployment. Remote
connector sessions require an accessible HTTPS/OAuth test service, which may be
temporary or supplied by an authorized operator. A permanent maintainer service
is not required. Snapshots, templates and direct MCP probes remain protocol
evidence and cannot qualify an actual application/provider session.

The crate preserves consumers' choice of embedded SDK, CLI, local MCP stdio,
secured remote MCP HTTP and optional sidecar reads. Runtime opt-in and security
gates remain mandatory for remote access. Personal deployment choices of the
maintainer must not remove capabilities or waive qualification criteria.

Follow [the operator guide](../../../docs/provider-compatibility.md) and
[phase 012](../../012-provider-qualification/tasks.md) for the current evidence.
