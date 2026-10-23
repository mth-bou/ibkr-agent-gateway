# Implementation Plan: Package Operations

Keep the existing Rust package and SQLite workflow boundary. Deliver isolated
changes with regression tests and conventional commits: durability and audit
transaction isolation, authenticated full-state snapshots with guarded restore,
offline CLI maintenance, operational concurrency/resource tests, distribution
checks and neutral documentation. Reuse existing cryptographic dependencies.

Use SQLite `VACUUM INTO` for a consistent snapshot in private staging storage.
Authenticate a versioned streaming backup envelope with the configured audit
HMAC key. Verify authentication before opening a restored SQLite payload.
Restoration targets a new file, closes the live kill switch and persists a
quarantine enforced at durable broker-write reservation boundaries.

Maintenance commands must not construct a broker backend or run startup broker
recovery. Applications embedding lower-level services retain responsibility
for persistence/coordination when bypassing the bundled runtime.

Track locally executed checks, configured remote CI and installation evidence
separately. Do not introduce a required hosting provider or OAuth deployment.
