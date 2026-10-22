# R054 — Provider and client qualification

Preserve the provider-neutral Rust core, fail-closed scopes, bounded async I/O,
redaction and >=90% global line coverage without source exclusions. Keep each
behavioral fix and its automated regression together in a focused commit.

Correct configuration-selection and OAuth discovery bugs before qualification.
Test the gateway using an independent official MCP client, not only locally
constructed JSON. Add a read-only HTTPS/OAuth connectivity probe with bounded
bodies/deadlines, no redirects and explicit issuer/resource validation before
sending a credential. Limit its functional probe to health; deliberately test
missing/invalid credentials and insufficient scope without accessing accounts.
Reports must label direct protocol probes as such, never as provider sessions.

Actual R054 acceptance additionally needs genuine client sessions per transport:
Cursor/Continue local stdio requires no OAuth service, while remote connectors
require reachable HTTPS/OAuth test infrastructure. A temporary environment or
authorized consumer deployment is sufficient; the maintainer need not operate
a permanent service. Preserve consumers' embedded SDK/local/remote/sidecar
choices independently of which topology the maintainer personally uses.
Record exact client/model versions, transport, UTC time, endpoint when relevant,
discovery/call outcomes, safe correlation and evidence kind. Keep each
unavailable target pending.
Snapshots, templates, mock API responses, self-asserted attestations and a direct
MCP probe do not prove an external provider has connected. Do not mark R054
complete until that evidence exists. Preparation makes no OpenAI API call.
Missing client access/test infrastructure limits session evidence, not the
crate's offered topologies. Local protocol work proceeds without deployment.

Primary references checked 2026-10-22:
- https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization
- https://datatracker.ietf.org/doc/html/rfc9728
- https://github.com/modelcontextprotocol/rust-sdk
- https://cursor.com/docs/mcp
- https://docs.continue.dev/reference
- https://developers.openai.com/api/docs/guides/tools-connectors-mcp
- https://platform.claude.com/docs/en/agents-and-tools/mcp-connector
