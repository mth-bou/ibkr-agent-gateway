# Spec 012 — R054 provider qualification preparation

## Objective and scope

Preserve the existing provider-neutral Rust gateway while correcting obstacles
to client interoperability. Keep global workspace line coverage >=90% without
source exclusions, bounded async I/O, strict credential isolation and a focused
commit plus regression for each corrected behavior.

This is a published, reusable crate. Developers and users choose embedded SDK,
local CLI/MCP stdio or explicitly enabled remote MCP HTTP/OAuth, optionally
using the sidecar read backend. The maintainer's personal deployment choice
does not restrict consumers. Remote access retains its opt-in and authorization
requirements; no permanent maintainer service is a prerequisite for the crate.
This delivery prepares qualification without OpenAI API calls. Do not infer
credentials or fabricate external sessions.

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

The original wording grouped client qualification under deployed OAuth MCP.
Track the relevant transports separately to preserve consumer choice:

- Record actual Cursor/Continue application sessions over local stdio without
  requiring OAuth. Qualify any claimed remote application mode separately.
- Record actual OpenAI/Anthropic remote connector sessions against an accessible
  HTTPS/OAuth test service, temporary or provided by an authorized operator.
- Record exact versions, transport, UTC dates and safe correlated evidence using
  [the operator guide](../../docs/provider-compatibility.md).

Local SDK tests, snapshots and deployment probes do not replace genuine client
sessions.

R054 remains unchecked until its required session evidence exists. A missing
qualification is an explicit evidence gap; it neither removes an implemented
capability nor makes a public maintainer-hosted service a product requirement.
