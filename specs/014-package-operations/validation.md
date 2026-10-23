# Validation: Package Operations

Date: 2026-10-23 (UTC). Branch: `feat/package-operations-readiness`.
Code and regression baseline: `4139aa6`; documentation was reconciled afterward.
Package version remains 0.5.2; these changes are unreleased.

## Evidence Boundary

R056A has local package evidence. R056B remains open for applicable installations.
Tests use actual local CLI/stdio processes, temporary SQLite databases, fake
writers and mock HTTP servers. No authenticated IBKR execution, external
provider session, deployed OAuth/sidecar environment, remote CI execution or
publication was performed. Linux was exercised locally; Windows checks are
configured in CI and have not been executed in this run.

## Local Gates

Rust/cargo 1.94.1, cargo-llvm-cov 0.9.1 with llvm-tools-preview,
mdBook 0.5.2 and cargo-audit 0.22.1.

| Check | Result |
|-------|--------|
| Format and strict Clippy, workspace/all targets/internal feature | Passed |
| Default workspace tests | 192 passed, 0 failed, 0 ignored |
| Instrumented workspace, internal test feature | 522 passed, 0 failed, 0 ignored |
| Global line coverage, `--fail-under-lines 90` | 19,641 / 21,361 = **91.9479425121%** |
| Rustdoc, mdBook and active local documentation links | Passed |
| Dependency audit | 0 vulnerabilities, 0 warnings; 354 dependencies |
| Package archive compilation | Passed; 380 files |
| Extracted archive public SDK and state-maintenance contracts | 7 passed |
| Installation from extracted archive | Passed; installed health and state help outside checkout |

The coverage report measures 148 files under `src/`, including inline unit
tests. No source path was excluded and the measured surface was not reduced.
This is line coverage, not branch coverage or external qualification.

```bash
cargo fmt --check
cargo clippy --locked --workspace --all-targets --features unstable-internal-test-support -- -D warnings
cargo test --locked --workspace
cargo llvm-cov --locked --workspace --features unstable-internal-test-support --json --output-path target/coverage/coverage.json --fail-under-lines 90
cargo llvm-cov report --lcov --output-path target/coverage/lcov.info
cargo llvm-cov report --html --output-dir target/coverage/html
RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --features unstable-internal-test-support
mdbook build --dest-dir /tmp/ibkr-r056-book
cargo audit --deny warnings
cargo package --locked
cargo test --locked --manifest-path target/package/ibkr-agent-gateway-0.5.2/Cargo.toml --test contract_public_api --test contract_state_backup
cargo install --path target/package/ibkr-agent-gateway-0.5.2 --locked --debug --force --root /tmp/ibkr-r056-install
```

The initial archive verification used `--allow-dirty` during documentation
updates. JSON, LCOV and HTML reports are local artifacts under `target/coverage/`;
the HTML entry is `target/coverage/html/html/index.html`.

## Regression and Incident Evidence

| Commit | Change and automated evidence |
|--------|-------------------------------|
| `5f58e20` | A failing PRAGMA regression reproduced NORMAL synchronization; every workflow connection now requests FULL |
| `3be750b` | Concurrent audit append/reservation reproduced a storage error; audit transactions now retain their reserved connection |
| `f5bbbc7` | Authenticated complete-state backup, guarded restore and offline CLI; public contracts cover integrity, wrong keys, tampering, no overwrite and invalid configuration |
| `c2eba40` | Query-plan regression reproduced a full scan on subsequent audit pages; verification now uses indexed ranges of 256 events in one read snapshot |
| `de78db4` | Independent CLI processes share reservations and controls; read-only SQLite fault injection refuses writes without partial workflow records |
| `b7338a7` | Linux/Windows CI matrix compiles the archive, tests packaged public contracts and installs the extracted package |
| `b64a63c` | Restored-file synchronization uses a write-capable handle; restore contracts run in the configured platform matrix |
| `05d98a7` | Registers internal restore/process scenarios in the explicit Cargo test list |
| `91c617d` | Contention test requires approval-consumed refusals rather than accepting unrelated process errors |
| `4139aa6` | All six paper/live submit/modify/cancel adapter calls refuse quarantined state with zero mock HTTP requests |

`contract_state_backup` exercises completed and uncertain idempotency, corrupted
or non-SQLite envelopes, private files and maintenance without broker configuration.
`integration_state_restore` retains reserved/unconsumed approvals and complete
broker tickets, verifies 600 audit events, detects late-page tampering and refuses
backing up an invalid chain. Restoration closes the durable live kill switch;
opening it and reserving new broker writes are refused.

One native debug contention run launched eight CLI processes sharing one paper
approval while a separate connection created a backup. Exactly one fake
local-candidate submission succeeded; seven returned `APPROVAL_CONSUMED`.
Observed per-process latency was p50 33 ms and p95 71 ms. The completed receipt,
consumed approval and audit chain were checked. An independently executed
kill-switch command was observed through an already-open connection. These are
single local measurements, not a throughput or broker-latency guarantee.

Existing broker-process tests in spec 013 additionally exercise termination
mid-submission, restart, uncertain outcomes and unavailable mock brokers. Existing
transport/sidecar tests cover bounded admission, queues, frame/body size,
deadlines, reconnect, durable revocation and shutdown. They were rerun in the
global suite; they do not constitute external load or deployment qualification.

## Limits and Installation Work

The [operations guide](../../docs/package-operations.md) describes the supported
modes and recovery limits. Backups authenticate rather than encrypt the selected
workflow database. Separate sidecar stores, configuration, credentials and broker
sessions are outside that snapshot. Storage must support hard links; filesystem
and hardware synchronization remain prerequisites. Windows private ACLs and
actual Windows execution need platform evidence.

Restored workflow state is quarantined. No unlock command or automatic broker
reconciliation is supplied. Custom SDK persistence/writers require host-owned
coordination and write guards. Per-installation persistence, permissions,
supervision, recovery and representative load evidence remain separate; optional
remote modes add actual TLS/identity-provider/sidecar checks.

SQLite documents snapshot and synchronization behavior in
[VACUUM INTO](https://www.sqlite.org/lang_vacuum.html) and
[PRAGMA synchronous](https://www.sqlite.org/pragma.html#pragma_synchronous).
The Windows handle correction follows
[FlushFileBuffers access requirements](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers);
source review does not replace a Windows run.
