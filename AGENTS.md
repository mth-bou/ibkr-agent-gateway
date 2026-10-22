<!-- SPECKIT START -->
Read the current architecture and operational limits first:
`specs/000-project-roadmap/plan.md`

Then read the latest implementation task list and verification evidence:
`specs/012-provider-qualification/tasks.md`
and `specs/012-provider-qualification/validation.md`. The network baseline is
`specs/011-sidecar-network-daemon/tasks.md`. The correctness baseline is
`specs/010-correctness-readiness/tasks.md`.

Open product/operational work is tracked in `specs/000-project-roadmap/tasks.md`.
Specs 001–009 are historical implementation phases. Their checked tasks do not
prove production readiness. The codebase is a single Rust package under `src/`;
old `crates/ibkr-*/` paths in historical artifacts are obsolete.

The sidecar now has a locally tested read-only network daemon under
`src/internal/sidecar/network/`, with standalone serve/run settings and durable
revocation. Local process/mock-CPAPI tests do not qualify actual IBKR or a
target deployment. Provider SDK protocol tests and the optional compat-probe
are local evidence. No OAuth MCP service is deployed; real external sessions
are deferred. Local stdio does not require deployment. Keep R054–R057 open until their operational evidence exists.

Use an automated regression test for each behavior fix and a separate
conventional commit per corrected problem. Distinguish offline tests, remote CI,
real broker validation, provider sessions and deployment evidence. Enforce
>=90% global workspace line coverage with the internal test-support feature;
do not exclude source paths or reduce the measured surface to meet the gate.
<!-- SPECKIT END -->
