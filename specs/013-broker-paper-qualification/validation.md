# Validation: Broker and Paper Qualification

Date: 2026-10-23, observed at 09:04 UTC. Branch:
`feat/broker-paper-qualification`. Code and regression baseline: `a9f7d0d`; documentation
and its local-link contracts were reconciled after the code changes.

## Evidence Boundary

The tests use local HTTP fixtures, SQLite and actual CLI/stdio subprocesses.
No authenticated IBKR session or paper execution was available for this run.
R055 and B006 remain open. Live execution, external provider sessions, remote
CI, publication and deployment were not performed.

## Local Gates

Rust/cargo 1.94.1, cargo-llvm-cov 0.9.1 with llvm-tools-preview,
mdBook 0.5.2 and cargo-audit 0.22.1. Package version remains 0.5.2; these changes
are unreleased.

| Check | Result |
|-------|--------|
| Format | Passed |
| Strict Clippy, workspace/all targets/internal feature | Passed |
| Default workspace tests | 184 passed, 0 failed, 0 ignored |
| Instrumented workspace, internal test feature | 511 passed, 0 failed, 0 ignored |
| Global line coverage, `--fail-under-lines 90` | 19,198 / 20,904 = **91.8388825105%** |
| Rustdoc and mdBook | Passed |
| Dependency audit | 0 vulnerabilities, 0 warnings; 354 dependencies |
| Package archive compilation | Passed; 375 files |
| Isolated debug installation | Passed; installed health and paper-writer help outside checkout |

No source path was excluded and the measured surface was not reduced. The
report contains 146 instrumented files under `src/`, including inline unit
tests. This is line coverage, not branch coverage or broker qualification.

```bash
cargo fmt --check
cargo clippy --locked --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --locked --workspace
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --json --output-path target/coverage/coverage.json --fail-under-lines 90
cargo llvm-cov report --lcov --output-path target/coverage/lcov.info
cargo llvm-cov report --html --output-dir target/coverage/html
cargo doc --locked --workspace --no-deps
mdbook build --dest-dir /tmp/ibkr-r055-book
cargo audit --deny warnings
cargo package --locked
cargo install --path . --locked --debug --root /tmp/ibkr-r055-install
```

The initial archive verification used `--allow-dirty` while documentation was
being reconciled. JSON, LCOV and HTML reports are local artifacts under
`target/coverage/`; the HTML entry is `target/coverage/html/html/index.html`.
No broker credentials, tokens or raw account data are included in this record.

## Corrections and Regression Evidence

Each correction reproduced a failing regression before its fix:

| Commit | Corrected problem |
|--------|-------------------|
| `08f15f4` | Foreign paper modify/cancel receipts could complete the requested lifecycle |
| `f68e12d` | CPAPI modification sent a partial wrapped ticket; complete tickets now persist with atomic reservations and unchanged client IDs |
| `ce10e96` | Paper services could pass invalid financial changes to a custom writer |
| `3e4f914` | Reply limits over-confirmed paper warnings or discarded the final live acknowledgement |
| `afd635d` | Arbitrary cancellation messages or malformed identities could be accepted |
| `f84d65d` | Single-order CPAPI operations could transmit a bulk selector or ambiguous target |
| `313f8f1` | A ticket persistence failure after broker acceptance could release pending submission ownership |

`50409e2` and `a9f7d0d` add six process-level scenarios in
`tests/integration_broker_paper_qualification.rs`: read/preview/approval and the
complete paper cycle, submit-response recovery, unavailable-broker retention,
uncertain modification across restart, session/account refusal, and recovery
after terminating a submission process while its HTTP response is in flight. Completed
operations replay without another mock write; a conflicting key is refused.
The audit chain is verified after the successful cycle.

CPAPI contracts additionally cover exact full-ticket JSON, stop/stop-limit and
trailing changes, currency/type/positive-value checks, gateway/account binding,
unknown tickets, pending/refused/warning/malformed replies, cancellation
invalidation, concurrent modify/cancel and post-acceptance storage failure.

## Operational Acceptance Still Required

Follow the [broker and paper procedure](../../docs/broker-qualification.md).
Record actual gateway version, authenticated reads, paper broker IDs/statuses,
restart/replay observations and safely exercised failure outcomes separately.
The local tests do not satisfy that operational gate.
