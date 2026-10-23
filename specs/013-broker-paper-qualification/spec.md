# Specification: Broker and Paper Qualification

R055 covers authenticated IBKR reads, a paper submit/status/modify/cancel cycle,
restart recovery and broker/session/network failures. Local HTTP fixtures and
process tests exercise the implementation; qualification requires a separately
recorded authenticated paper session on the intended gateway version.

## Requirements

- Preserve explicit scopes, paper account allowlists, persisted one-use approval,
  durable idempotency and audit before broker writes. Never enable live trading.
- Reject responses identifying a different order. Unknown outcomes remain
  blocked until reconciliation; they do not authorize another submission.
- Modify only gateway-recorded complete tickets, preserving unchanged fields
  and the original client order ID. Persist tickets across CLI/MCP restarts.
  Unknown or uncertain tickets refuse modification before networking.
- Exercise reads, paper lifecycle, replay and failure paths with automated
  tests. Require at least 90% global workspace line coverage without exclusions.
- Keep usage instructions separate from dated local and authenticated evidence.

## Operational Acceptance

Record the revision, gateway version, account correlation hash, timestamps,
operations, broker IDs/statuses and failure/recovery outcomes. Exclude credentials,
cookies, tokens and raw account data. HTTP success alone is insufficient.
