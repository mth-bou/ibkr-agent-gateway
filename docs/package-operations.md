# Package Operations

Use these procedures for the bundled SQLite workflow store. The
[audit export](audit-retention.md#backup) covers recent events only.
For orders, pending reservations, receipts and controls, take a complete
snapshot of the active database.

## Persistent runtime state

The bundled runtime uses SQLite WAL with FULL commit synchronization on every
pooled connection. Audit appends hold their transaction connection until commit
or rollback. Approval reservations, idempotency and controls are shared by
processes on one host using the same local database and stable audit HMAC key.
Cross-host shared-filesystem coordination is not provided.

These guarantees depend on the filesystem and hardware honoring synchronization.
In-memory databases are ephemeral and cannot use the full-state backup API.
Custom SDK persistence and writers require application-owned coordination.

## Profile key files

`init` creates a private directory containing `gateway.json`, `audit.key`
and client fragments. Run `doctor` with that configuration to initialize
the database, `audit.sqlite3`, and check its chain. Remote initialization
adds an independent `token.key`. On Unix the directory and files are created
with modes 0700 and 0600. On Windows choose a parent directory with private
inherited permissions. Keep configuration and key files outside version control.

For each secret choose one source. Use `audit.hmac_secret_file` or
`audit.hmac_secret_env` for audit, and `remote_mcp.token_id_hmac_secret_file`
or `remote_mcp.token_id_hmac_secret_env` for token identifiers. Use independent
keys generated from at least 32 random bytes. Files must contain one UTF-8
line of at most 4,096 bytes. Symlinks are refused. On Unix a secret file
must have one hard link and no group or other permissions. Keep the original
audit key for verification and restoration. Plan key rotation before changing
the configuration.

## Complete-state backup

Both state commands run offline, skip order recovery and reject `--config`.
Check the profile's database and key paths first. For the default generated
profile, choose an unused filename in a private backup directory.

```bash
ibkr-agent state backup \
  --database "$HOME/.ibkr-agent/audit.sqlite3" \
  --output /private/runtime-backup.ibkr \
  --hmac-secret-file "$HOME/.ibkr-agent/audit.key" \
  --json
```

For an environment-backed key, replace `--hmac-secret-file` and its path with
`--hmac-secret-env IBKR_AUDIT_HMAC_SECRET` in both commands. Use the actual
variable name from the selected profile.

Keep the original HMAC key in separate protected storage. Back up configuration,
credentials and sidecar pairing databases independently. A workflow backup
excludes those resources and external broker sessions.

The version-1 envelope contains a consistent SQLite snapshot and HMAC-SHA256
authentication of the complete payload. **The archive is unencrypted** and can
contain account identifiers and order tickets. Use private storage and external
encryption where required. Retain the report's `format_version`, `bytes`,
`sha256` and verified `audit_events` count for comparison during recovery.

Creation uses private staging and atomic hard-link publication to a new name.
Existing files and symlinks are never replaced. The destination filesystem must
support hard links and have sufficient space for the snapshot and envelope.
Unix staging directories and files use modes 0700 and 0600. On Windows use
a parent directory with private ACLs. Interrupted staging files may require
private cleanup.

## Guarded restoration

```bash
ibkr-agent state restore \
  --input /private/runtime-backup.ibkr \
  --output /private/restored.sqlite \
  --hmac-secret-file "$HOME/.ibkr-agent/audit.key" \
  --json
```

The destination must be new and free of SQLite `-wal`, `-shm` and `-journal`
siblings. Use an exclusive directory during restoration. Authentication
precedes SQLite payload opening. SQLite integrity and the audit chain are
checked before publication. A damaged backup, wrong key or failed verification
produces no published database. Compare the returned `backup` fields with the
original report and confirm `writes_blocked: true`.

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
lock. Avoid mixed-version writers. Recreate [previews](order-preview.md#account-mode)
that lack a saved account mode before estimating impact, requesting approval
or submitting a new order. Existing receipts remain available for replay.

The first recovery pass removes tracking entries backed exclusively by
typed paper receipts and imports identifiable
legacy live receipts in batches. Review ambiguous historical entries manually.
The upgrade also indexes bracket previews by parent ID and adds a revision
to each tracked live order. The first limits query indexes completed
receipts in batches of 256. Allow
extra time and disk space on long histories. See [session limits](live-runbook.md#session-budgets).

## Resources and distribution

Backup payload transfer uses fixed 64 KiB buffers on blocking worker threads.
Audit verification reads a consistent transaction snapshot in indexed batches
of 256 events. A verified tail keeps only the requested events. Verification
time remains proportional to retained data. Backups need
maintenance time and disk space. Prefer the independent file-maintenance API
when the application's writer connection must remain available.

Follow the [packaging checks](testing.md#packaging) and verify the installed
CLI and public SDK contracts on the target operating system. Size the
[HTTP](remote-mcp-oauth.md) and [sidecar](sidecar-relay.md) connection and
queue limits against representative load.

## Installation qualification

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
