# R053 — Authenticated sidecar network daemon

The local daemon makes outbound HTTPS requests to a dedicated relay service.
The MCP gateway uses a separate authenticated read-only backend to that service.
Remote MCP OAuth remains the gateway's existing independent boundary. The relay
never receives a broker URL, cookie or raw HTTP request from the remote caller.

Use bounded reverse HTTP long polling with connection pooling: no inbound local
port, no unbounded queue, no retry of an already dispatched read. A stable
operator-provisioned identity and two distinct random environment credentials
bind the daemon and gateway roles to one remote instance. Persist pairing
revocation in SQLite; authenticate every request and bind session/job replies.
Use server time for heartbeat and expiry, bounded renewal and jittered reconnect.
Abort in-flight jobs on session replacement/revocation; never accept stale results.

Only the typed `IbkrBackend` read interface crosses this boundary. Live/paper
writes are not part of R053. Keep IBKR manual login local. TLS is required except
literal loopback HTTP for local tests; relay listeners bind loopback behind TLS
termination. Bound body sizes, requests, pending work and timeouts; redact at both
ends and record audit before forwarding. Separate local tests from deployment
and actual IBKR qualification.

Tests cover auth roles, malformed/large input, account/read contracts, disconnect,
heartbeat expiry/renewal, revoked pairing across restart, stale/replayed replies,
backpressure, timeouts, manual login, reconnect, graceful shutdown, and CLI flow.
Measure all project source lines with cargo-llvm-cov; enforce >=90%, no source
exclusions to improve the score. Record global totals and remaining boundaries.
