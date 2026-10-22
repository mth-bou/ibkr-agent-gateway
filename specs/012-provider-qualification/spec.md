# Spec 012 — R054 provider qualification preparation

## Objective and scope

Preserve the existing provider-neutral Rust gateway while correcting obstacles
to client interoperability. Keep global workspace line coverage >=90% without
source exclusions, bounded async I/O, strict credential isolation and a focused
commit plus regression for each corrected behavior.

The user confirmed on 2026-10-22 that no server is deployed and deployment may
never be desired. Prepare without any OpenAI API call. Local stdio is useful
independently of a remote service. No deployment or paid provider call is needed
for this delivery; do not infer credentials or fabricate external sessions.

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

## Original R054 external acceptance

Actual OpenAI, Anthropic, Cursor and Continue client sessions against the
intended deployed OAuth MCP remain required to close R054 as originally written.
Record exact versions, UTC dates and safe correlated evidence using
[the operator guide](../../docs/provider-compatibility.md). Local SDK tests,
snapshots and deployment probes do not satisfy this external gate. Without a
server and chosen client access, that work is deferred and R054 stays unchecked.
