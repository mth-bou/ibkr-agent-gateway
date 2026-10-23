<!-- SPECKIT START -->
Read the current architecture and operational limits first:
`specs/000-project-roadmap/plan.md`

Then read the latest implementation task list and verification evidence:
`specs/014-package-operations/tasks.md`
and `specs/014-package-operations/validation.md`. Broker preparation is
`specs/013-broker-paper-qualification/tasks.md`. Provider preparation is
`specs/012-provider-qualification/tasks.md`. The network baseline is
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
are local evidence. Supported modes include embedded SDK, local CLI/stdio,
secured remote HTTP/OAuth and optional sidecar reads. Track qualification per
client/transport. Local stdio does not require OAuth. Keep R054–R057 open until
their required operational evidence exists. R056A package guarantees are
separate from R056B installation qualification. SDK/local use requires no hosted
OAuth service; restored runtime state remains quarantined against broker writes.

Versioned documentation must be concise, factual, impersonal and neutral.
Describe behavior, configuration, requirements and known limits; omit
conversation history and personal deployment preferences. Keep dated validation
results distinct from general usage instructions.

Use an automated regression test for each behavior fix and a separate
conventional commit per corrected problem. Distinguish offline tests, remote CI,
real broker validation, provider sessions and deployment evidence. Enforce
>=90% global workspace line coverage with the internal test-support feature;
do not exclude source paths or reduce the measured surface to meet the gate.
<!-- SPECKIT END -->
