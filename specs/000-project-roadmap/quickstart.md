# Quickstart: Resume the Gateway Roadmap

Read [plan.md](plan.md) for the current single-package architecture and
[tasks.md](tasks.md) for historical delivery and open operational work.
The active implementation phase is [010 correctness and readiness](../010-correctness-readiness/tasks.md).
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
paper qualification and target-host operation. Persistent sidecar networking,
actual provider/client sessions, and unsupported contextual/linked-bracket
broker adapters require their own implementation and evidence. Live enablement
is a separate operator decision after those relevant prerequisites.
