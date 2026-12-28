# Local Validation: Correctness and Readiness

**Date**: 2026-10-22
**Scope**: Source checkout on `fix/gateway-correctness-and-readiness`.
**Code baseline**: `2a6df6e` (last behavior correction before documentation).
The source checks below completed after that correction. The generated Cargo
archive was separately built and verified after the documentation update.

## Environment

- Linux x86_64, WSL2 kernel `6.6.87.2-microsoft-standard-WSL2`.
- `rustc 1.94.1 (e408947bf 2026-03-25)`; Rust 2024 edition.
- `cargo 1.94.1 (29ea6fb6a 2026-03-24)`.
- mdBook 0.5.2; cargo-audit 0.22.1.
- Package version remains 0.5.2; changes are unreleased.

## Final Check Record

| Check | Result |
|-------|--------|
| `cargo fmt --check` | Passed |
| Clippy, workspace/all targets/internal feature, warnings denied | Passed |
| Default workspace tests | 143 passed, 0 ignored; 34 target summaries including empty targets |
| Workspace tests with `unstable-internal-test-support` | 360 passed, 0 ignored; 87 target summaries including empty targets |
| `cargo doc --workspace --no-deps` | Passed |
| `mdbook build` | Passed |
| Current-guide/check-out link tests | 2 passed |
| `cargo audit --deny warnings` | Passed: 0 vulnerabilities, 0 warnings |
| Package inventory | 339 entries inspected; source/docs/fixtures/migrations present, local agent/Git state excluded |
| `cargo package --locked` | Passed: 339 files packaged; compilation from the extracted archive succeeded |
| Isolated debug CLI installation from `2a6df6e` | Passed; distinct from archive compilation |
| Installed `health` and stdio `--describe` outside checkout | Passed; liveness/description only |
| Installed accounts CLI and stdio initialize/tool-call outside checkout | Passed with explicitly configured absolute fixture root; fake backend only |

The reviewed audit database contained 1,349 advisories and inspected 302 locked
dependencies. Advisory/database results are time-specific and must be refreshed
before a release. The final isolated debug install was rebuilt from `2a6df6e`, used a temporary
install root and passed smoke commands outside the checkout. Data-read smoke tests used an explicit absolute
fixture directory; they did not authenticate to IBKR.

All listed source quality/test/doc/security commands exited successfully.
`cargo package --locked` also compiled the extracted archive successfully.
The installed-binary smoke used the source installation described above;
archive compilation does not establish real broker or deployment behavior.

Per-problem regression coverage and commit references are in [tasks.md](tasks.md).
The final aggregate test run supplements those regressions; it does not replace
proof from the responsible service, database or transport boundary.

## Evidence Not Produced

Remote CI, crate publication, target-host deployment, real IBKR reads or orders,
external OAuth/provider sessions, production load and a persistent sidecar
tunnel were not exercised. The operational roadmap gates remain open.
