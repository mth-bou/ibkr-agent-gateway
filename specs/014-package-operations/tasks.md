# Tasks: Package Operations

## R056A — Package Guarantees

- [ ] O001 Enforce durable SQLite connections and isolate concurrent audit writes.
- [ ] O002 Implement authenticated streaming full-state backup and guarded restore.
- [ ] O003 Expose offline maintenance through the public API and CLI.
- [ ] O004 Exercise multi-process reservations, kill-switch persistence, storage
  failures, restart and bounded admission/load with automated tests.
- [ ] O005 Verify package/install/SDK usage and configure platform CI checks.
- [ ] O006 Update guides and measure >=90% global workspace line coverage.

## R056B — Installation Evidence

- [ ] O007 Record application-specific SDK or local CLI/stdio qualification.
- [ ] O008 Record applicable HTTP/OAuth and sidecar installation evidence when
  those optional modes are used.

R056A can be delivered without a hosted service. R056B tracks evidence for
individual installations; it does not require every crate consumer to deploy
remote infrastructure. R056 remains open while its applicable operational
qualification is unrecorded.
