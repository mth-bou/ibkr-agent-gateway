# Contract: Feature Roadmap

**Updated**: 2026-10-22. Specs 001–009 are historical implementation phases;
their completed local tasks are not certification of the target topology.
Current acceptance is tracked in [spec 011](../../011-sidecar-network-daemon/tasks.md),
building on [spec 010](../../010-correctness-readiness/tasks.md).

| Spec | Local implementation | Explicit remaining boundary |
|------|----------------------|-----------------------------|
| `001` | Read-only CLI/MCP, fake and CPAPI adapters, scopes and audit | Real broker read smoke |
| `002` | Non-executable local preview and deterministic risk | No broker commission/margin estimate; unsupported contextual checks are reported |
| `003` | Paper approval, idempotency, lifecycle and writer adapters | Real authenticated paper qualification |
| `004` | HTTP MCP, OAuth/JWKS, scopes and protected-resource metadata | Deployed identity provider and remote client qualification |
| `005` | Historical identity, pairing, heartbeat and relay safety primitives; network extension in 011 | Original primitives alone do not establish a deployed relay |
| `006` | Local provider schemas/scenarios/snapshots and example configs | No proof of current external provider sessions |
| `007` | Live gates, policy/writer interfaces, retention and reconciliation | Disabled by default; requires paper and operator qualification |
| `008` | Local observability, audit export/verification and packaging/runbooks | Target-host operations and incident drills |
| `009` | Expanded MCP reads, approvals, modify and bracket workflows | Fake support does not imply CPAPI support; real linked brackets remain unavailable |
| `010` | Correctness regression fixes and documentation reconciliation | Does not authorize live trading or production deployment |
| `011` | Authenticated read-only relay/daemon, renewal/reconnect, durable revocation and local network/process tests | Target-host TLS/OAuth, actual IBKR/provider access, restore and production load remain unqualified |
