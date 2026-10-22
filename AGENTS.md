<!-- SPECKIT START -->
Read the current architecture and operational limits first:
`specs/000-project-roadmap/plan.md`

Then read the latest implementation task list and verification evidence:
`specs/010-correctness-readiness/tasks.md`

Open product/operational work is tracked in `specs/000-project-roadmap/tasks.md`.
Specs 001–009 are historical implementation phases. Their checked tasks do not
prove production readiness. The codebase is a single Rust package under `src/`;
old `crates/ibkr-*/` paths in historical artifacts are obsolete.

Use an automated regression test for each behavior fix and a separate
conventional commit per corrected problem. Distinguish offline tests, remote CI,
real broker validation, provider sessions and deployment evidence.
<!-- SPECKIT END -->
