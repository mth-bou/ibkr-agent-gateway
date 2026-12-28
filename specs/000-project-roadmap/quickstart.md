# Quickstart: Resume the Gateway Roadmap

Read [plan.md](plan.md) for the current single-package architecture and
[tasks.md](tasks.md) for historical delivery and open operational work.
The current local phase is [014 package operations](../014-package-operations/tasks.md),
following [013 broker and paper qualification preparation](../013-broker-paper-qualification/tasks.md),
following [012 provider qualification preparation](../012-provider-qualification/tasks.md),
after [011 sidecar network daemon](../011-sidecar-network-daemon/tasks.md)
and [010 correctness and readiness](../010-correctness-readiness/tasks.md).
Specs 001–009 already exist; do not restart their original bootstrap sequence.

From the checkout:

```bash
cargo run --bin ibkr-agent -- health --json
cargo run --bin ibkr-agent -- mcp serve --transport stdio --describe --json
cargo fmt --check
cargo test --workspace
cargo test --workspace --features unstable-internal-test-support
```

Use [the developer guide](../../docs/developer-guide.md) for usage and
[testing](../../docs/testing.md) for the full validation commands.
Use [production readiness](../../docs/production-readiness.md) to distinguish
simulated workflows from real IBKR paper trading and deployed OAuth MCP.

The remaining product sequence is correctness first, then authenticated broker
paper qualification and target-host operation. Sidecar networking is implemented locally. Actual provider/client sessions
remain unverified per client/transport. Local stdio requires no OAuth;
remote HTTP qualification requires an accessible HTTPS/OAuth test service.
Unsupported contextual/linked-bracket broker adapters require their own
implementation and evidence. Live enablement
is a separate operator decision after those relevant prerequisites.
