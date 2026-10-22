# Implementation Plan: Correctness and Readiness

**Created**: 2026-10-22 | **Spec**: [spec.md](spec.md)

Work within the existing single Rust package. Preserve the `src/public/`
facade and deterministic domain/service boundaries. Add regression coverage at
the layer responsible for each guarantee: pure risk checks, writer services,
SQLite concurrency, CPAPI HTTP requests, MCP schemas/outputs, transport runtime
and documentation links.

One conventional commit per corrected problem. Keep uncertain broker writes
pending; never infer that a transport failure means IBKR rejected an order.
Use documented CPAPI operations or return an explicit unsupported refusal.

## Verification

Record the final dated environment and results in [validation.md](validation.md).

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --workspace
cargo test --workspace --features unstable-internal-test-support
cargo doc --workspace --no-deps
mdbook build
cargo audit --deny warnings
cargo package --allow-dirty --no-verify --list
```

`tests/contract_active_documentation.rs` checks current local Markdown links.
Financial and quote tests use current timestamps with wide failure margins;
workflow tests create isolated fresh fixtures instead of disabling freshness.
Security results depend on the advisory database at verification time and must
be refreshed before a release.

Do not treat local checks as evidence that remote CI, published artifacts,
production infrastructure, provider clients or a real IBKR account work. Those
need explicit independent evidence and remain open in the roadmap.
