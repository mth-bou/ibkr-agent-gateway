# Specification: Package Operations and Installation Qualification

R056 separates package guarantees (R056A) from installation-specific evidence
(R056B). Embedded SDK and local CLI/stdio require no hosted OAuth service.
HTTP/OAuth and sidecar operation remain optional integration modes.

## Package Acceptance

- Persist runtime workflow state with transaction isolation and durable commits.
- Provide a consistent, authenticated full-state backup and restoration to a
  new destination. Never overwrite existing files. JSONL audit export is not a
  full-state backup. Keep keys outside backups and reports.
- Authenticate the complete snapshot, verify SQLite integrity and audit chain,
  and block broker writes after restoring potentially stale state. Preserve
  completed and uncertain idempotency, approval reservations and broker tickets.
  No automatic quarantine release or broker reconciliation is implied.
- Test independent connections/processes, crashes, storage failures, durable
  kill-switch behavior and bounded resource admission. Measure local load under
  explicit conditions; do not promise universal broker/network throughput.
- Test packaged SDK/CLI usage and define CI coverage for supported platforms.
- Require >=90% global workspace line coverage without source exclusions.

## Installation Acceptance

Record mode, platform, version, configuration and applicable recovery/load
evidence per installation. Remote modes additionally require actual TLS,
identity-provider and supervision checks. Local fixtures and CI configuration
do not certify an external installation or an authenticated broker session.
