# Local Validation: Sidecar Network Daemon and Global Coverage

**Date**: 2026-10-22
**Scope**: Source checkout, branch `feat/sidecar-network-daemon`.
**Code baseline**: `0b1afbe`; CI/documentation-link gate commit `28c010e`.
Subsequent changes reconcile documentation and include the two settings examples
in the Cargo package inventory.

## Environment

- Linux x86_64, WSL2 kernel `6.6.87.2-microsoft-standard-WSL2`.
- `rustc 1.94.1 (e408947bf 2026-03-25)`; Rust 2024 edition.
- `cargo 1.94.1 (29ea6fb6a 2026-03-24)`.
- cargo-llvm-cov 0.9.1 with `llvm-tools-preview`.
- mdBook 0.5.2; cargo-audit 0.22.1.
- Package version remains 0.5.2; this work is unreleased.

## Final Check Record

| Check | Result |
|-------|--------|
| Global instrumented workspace tests, internal feature | 463 passed, 0 ignored |
| `--fail-under-lines 90` | Passed: 17,960 / 19,721 source lines, **91.0704325%** |
| Default workspace tests | 170 passed, 0 ignored |
| `cargo fmt --check` | Passed |
| Clippy, workspace/all targets/internal feature, warnings denied | Passed |
| `cargo doc --workspace --no-deps` | Passed |
| Active guide/roadmap link checks, including spec 011 | 2 passed |
| `mdbook build` | Passed |
| `cargo audit --deny warnings` | Passed: 0 vulnerabilities, 0 warnings; 307 dependencies, 1,349 advisories |
| CLI `sidecar serve`, `run`, `revoke` help | Passed; `--settings` documented |
| `cargo package --locked --allow-dirty --no-verify --list` | Passed: 357 entries; both standalone settings examples included |
| `cargo package --locked` | Passed: 357 files; compilation from the extracted archive succeeded |
| Isolated debug CLI install | Passed under `/tmp/ibkr-sidecar-install`; health and serve/run/revoke help passed outside the checkout |
| Installed disabled examples | Relay/daemon examples refuse before networking, as intended |

Coverage measures the workspace's source with
`unstable-internal-test-support`. No source files were excluded to raise the
percentage or reduce the measured surface. The earlier baseline was 76.60%.
The final source report confirms the numerator, denominator and tool version
above. The CI gate enforces the same 90% minimum; this record establishes the
local run, not a remote CI execution.

Generated local reports, relative to the source checkout:

- JSON: `target/coverage/coverage.json`.
- LCOV: `target/coverage/lcov.info`.
- HTML entrypoint: `target/coverage/html/html/index.html` (the report tool adds
  its own `html` subdirectory).

The CI job retains its LCOV/HTML output as a workflow artifact. These generated
local reports are not source-controlled or a replacement for a fresh run before
release. Reproduce the coverage gate and reports using [testing.md](../../docs/testing.md).

## Network and Correctness Evidence

Eight server unit scenarios and nine local network integration scenarios pass.
They exercise role separation, closed protocol/input limits, monotonic
expiry/renewal, replacement, stale/replayed results, admission/backpressure,
read cancellation, reconnect, persisted revocation, all 28 typed reads, served
MCP stdio and missing local manual login. A non-success HTTP status cannot be
accepted merely because its body contains a forged successful result.

The process scenario starts actual `sidecar serve` / `sidecar run` CLI binaries
against mock CPAPI, restarts the relay on the same port and verifies SIGTERM
shutdown. It proves local process/network behavior with simulated broker
responses; it does not authenticate to IBKR.

The expanded coverage suite also injects SQLite corruption/write failures and
checks transactional recovery, paper receipt replay and independent live write
gates. Two additional reproduced bugs were fixed separately: CLI live submit
account binding and rejection of foreign account/order statuses during
reconciliation. Per-problem commits are listed in [tasks.md](tasks.md).

## Evidence Not Produced

Remote CI execution, publication, target-host TLS/proxy deployment, authenticated
IBKR access or orders, external provider/OAuth sessions, production load and
backup/restore were not exercised by these local tests. R053 records the locally
implemented network daemon; R054–R057 remain open.

This phase adds its own archive compilation and isolated installed-artifact
checks to the dated historical evidence from
[spec 010](../010-correctness-readiness/validation.md). The installed binary used
this phase's source; its smoke checks do not authenticate to a real broker.
