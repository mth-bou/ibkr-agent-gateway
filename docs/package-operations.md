# Package Operations

The package supports embedded SDK, local CLI/stdio and optional HTTP/OAuth or
sidecar integration. SDK/local use requires no hosted OAuth service. Package
tests and reference configurations do not certify individual installations.

## Persistent Runtime State

The bundled runtime uses SQLite WAL with FULL commit synchronization on every
pooled connection. Audit appends hold their transaction connection until commit
or rollback. Approval reservations, idempotency and controls are shared by
processes on one host using the same local database and stable audit HMAC key.
Cross-host shared-filesystem coordination is not provided.

These guarantees depend on the filesystem and hardware honoring synchronization.
In-memory databases are ephemeral and cannot use the full-state backup API.
Custom SDK persistence and writers require application-owned coordination.

## Profile key files

`init` creates a new profile directory containing `gateway.json`, `audit.key`
and client fragments. The database is `audit.sqlite3`. Remote initialization
adds an independent `token.key`. On Unix the directory and files are created
with modes 0700 and 0600. On Windows choose a parent directory with private
inherited permissions. Keep configuration and key files outside version control.

For each secret choose one source. Use `audit.hmac_secret_file` or
`audit.hmac_secret_env` for audit, and `remote_mcp.token_id_hmac_secret_file`
or `remote_mcp.token_id_hmac_secret_env` for token identifiers. Use a private
regular file with one UTF-8 line of at most 4096 bytes, without symlinks.
Generated client settings contain paths to the gateway and configuration.
The key values stay outside the client settings.

## Complete-State Backup

JSONL audit exports contain audit evidence; they cannot restore workflow state.
Use a complete-state backup for approvals, reservations, receipts, pending
operations, broker tickets and controls in the selected workflow database:

```bash
ibkr-agent state backup \
  --database /private/runtime.sqlite \
  --output /private/runtime-backup.ibkr \
  --hmac-secret-env IBKR_AUDIT_HMAC_SECRET \
  --json
```

For a generated profile, pass `--database "$HOME/.ibkr-agent/audit.sqlite3"`
for backup. Replace `--hmac-secret-env IBKR_AUDIT_HMAC_SECRET` with
`--hmac-secret-file "$HOME/.ibkr-agent/audit.key"` for both backup and restore.

The command uses explicit files and does not accept `--config`. It opens no
broker backend and performs no startup broker recovery. Keep the original HMAC
key in separate secure storage; the backup does not contain it. Separate sidecar
pairing databases, configuration, credentials and external broker sessions are
not included. Back up those resources separately when applicable.

The version-1 envelope contains a consistent SQLite snapshot and HMAC-SHA256
authentication of the complete payload. It is **not encrypted**: complete state
can contain account identifiers and order information. Use private storage and
external encryption where required. Reports contain only version, byte length,
payload SHA-256 and verified audit-event count.

Creation uses private staging and atomic hard-link publication to a new name.
Existing files and symlinks are never replaced. The destination filesystem must
support hard links and have sufficient space for the snapshot and envelope.
Unix staging/files use modes 0700/0600; on Windows use a parent directory with
appropriate private ACLs. Interrupted staging files may require private cleanup.

## Guarded Restoration

```bash
ibkr-agent state restore \
  --input /private/runtime-backup.ibkr \
  --output /private/restored.sqlite \
  --hmac-secret-env IBKR_AUDIT_HMAC_SECRET \
  --json
```

The destination must be new and free of SQLite `-wal`, `-shm` and `-journal`
siblings. Use an exclusive directory during restoration. Authentication
precedes SQLite payload opening. SQLite integrity and the audit chain are checked before publication. A damaged
backup, wrong key or failed verification produces no published database.

Restoration preserves workflow evidence, closes the live kill switch and
persistently quarantines new broker writes, including paper operations. A valid
old backup cannot prove which orders were accepted after its snapshot. Reads
and historical receipt replay do not resolve that uncertainty.

No quarantine-release command or automatic broker reconciliation is supplied.
Use the restored database for inspection and reconciliation. Retain original
state and verify broker outcomes before defining an application-specific write
recovery procedure. Deleting pending records or creating a fresh database is
not a reconciliation procedure.

## SDK

`audit` exports `AuditHmacKey`, `SqliteAuditWriter::backup_state`,
`backup_state_file`, `restore_state`, `StateBackupReport` and
`StateRestoreReport`. File maintenance can run independently of `Gateway`.

Applications using the bundled SQLite state can query
`workflow_writes_blocked()` and enforce
`ensure_workflow_writes_allowed()` before custom broker writes. Bundled durable
CLI/MCP workflows and Client Portal writers bound to that state enforce the
guard. Lower-level services using custom persistence remain the host's
responsibility.

## Storage upgrades

Back up the database before upgrading. The schema update takes a SQLite writer
lock. Avoid mixed-version writers. The first recovery pass removes tracking
entries backed exclusively by typed paper receipts and imports identifiable
legacy live receipts in batches. Review ambiguous historical entries manually.
The first limits query indexes completed receipts in batches of 256. Allow
extra time and disk space on long histories. See [session limits](live-runbook.md#session-budgets).

## Resources and Distribution

Backup payload transfer uses fixed 64 KiB buffers on blocking worker threads.
Audit verification reads a consistent transaction snapshot in indexed batches
of 256 events. A verified tail keeps only the requested events. Verification
time remains proportional to retained data. Backups need
maintenance time and disk space. Prefer the independent file-maintenance API
when the application's writer connection must remain available.

HTTP and sidecar transports have connection, frame/body, queue and deadline
bounds. Keep those limits appropriate to the application. Local contention
tests exercise eight CLI processes sharing one approval; they are not a broker
throughput benchmark or an internet-facing load qualification.

CI is configured to test packaged public SDK contracts and an installed CLI
on Linux and Windows. Configured jobs are distinct from successful remote runs
and platform qualification. Dated results belong in validation records.

## Installation Qualification

| Mode | Application/operator evidence |
|------|-------------------------------|
| Embedded SDK | Persistence, coordination, secret handling and lifecycle/shutdown integration |
| Local CLI/stdio | Installed artifact, paths/permissions, persistent state, restart and incident procedure |
| HTTP/OAuth | Local requirements plus actual TLS, issuer/JWKS, authorization, supervision and representative load |
| Sidecar | Both service environments, role separation, reconnect/revocation and persistent state recovery |

Select only applicable modes. Keep authenticated broker qualification separate
from host and package evidence. See [production readiness](production-readiness.md).

The snapshot and durability mechanisms follow the SQLite references for
[VACUUM INTO](https://www.sqlite.org/lang_vacuum.html) and
[synchronization](https://www.sqlite.org/pragma.html#pragma_synchronous).
