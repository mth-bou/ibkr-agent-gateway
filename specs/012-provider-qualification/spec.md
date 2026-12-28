# Spec 012 — R054 provider qualification preparation

## Objective and scope

Preserve the existing provider-neutral Rust gateway while correcting obstacles
to client interoperability. Keep global workspace line coverage >=90% without
source exclusions, bounded async I/O, strict credential isolation and a focused
commit plus regression for each corrected behavior.

Supported modes include embedded SDK, local CLI/MCP stdio, remote MCP
HTTP/OAuth and optional sidecar reads. Remote access requires explicit
activation and authorization. Automated local contracts require no provider
API credentials; actual client sessions are recorded separately.

## Local acceptance

- Shipped stdio clients explicitly select the operator config, including scopes,
  backend and durable audit; missing config fails instead of using fake defaults.
- Publish issuer identifiers in OAuth resource metadata, canonical absolute
  path-aware challenges, and no mistaken issuer-key `jwks_uri`.
- Reject absent/malformed bearer credentials before JWKS network access, while
  preserving fail-closed durable denial auditing.
- Run the official independent MCP SDK against the real stdio process and the
  production HTTP listener. Check schema-conformant results and scope denials.
- Provide an optional read-only deployment probe: strict HTTPS/issuer/resource,
  no redirects or credential forwarding, size/deadline limits, health-only
  discovery/call, invalid-signature and missing-scope denials, safe reports.
- Update operator guides, profiles and roadmap to distinguish local evidence
  from deferred provider qualification.

## R054 acceptance by client and transport

Qualification is recorded separately for each client and transport:

- Record actual Cursor/Continue application sessions over local stdio without
  requiring OAuth. Qualify any claimed remote application mode separately.
- Record actual OpenAI/Anthropic remote connector sessions against an accessible
  HTTPS/OAuth test service, temporary or provided by an authorized operator.
- Record exact versions, transport, UTC dates and safe correlated evidence using
  [the operator guide](../../docs/provider-compatibility.md).

Local SDK tests, snapshots and deployment probes do not replace genuine client
sessions.

R054 remains open until its required client-session evidence is recorded.
Implemented capabilities and qualification status are reported separately.
