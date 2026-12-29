# Audit Retention and Backup

## Retention

For live writes, configure at least 2,555 days of retention, immutable events
and mandatory export before purge. Define retention for other event types
according to operational needs. The gateway validates these settings at live
startup. Archival, storage monitoring and purge scheduling remain operator
responsibilities.

## Backup

[Audit export](audit-log.md#review-and-export) returns **at most the latest
500 events** from the selected database. Increasing `--limit` cannot retrieve
older pages. A complete archive requires a separate retention process that
accounts for every sequence ID.

1. Verify the intended database and chain with the original key.
2. Run the configured export. With `--json`, retain the envelope containing
   `range.exported_count`, `file_hash` and `payload_jsonl`. The SHA-256 hash
   covers the exact decoded JSONL payload. Omit `--json` for raw JSONL.
3. Check redaction and sequence continuity against previous exports. Resolve
   gaps before purging anything. Keep evidence in restricted archival storage.

## Restore and replay

Use [complete-state backup and restoration](package-operations.md#complete-state-backup)
for workflow recovery. An audit export cannot recreate approvals, tickets or
broker sessions. Restored workflow databases block broker writes. Use only
redacted fixtures for incident replay.
