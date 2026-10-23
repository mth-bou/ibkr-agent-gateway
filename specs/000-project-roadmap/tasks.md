# Tasks: IBKR Agent Gateway Roadmap

**Updated**: 2026-10-23
**Latest local implementation**: [014 package operations](../014-package-operations/tasks.md),
following [013 broker and paper qualification preparation](../013-broker-paper-qualification/tasks.md),
following [012 provider qualification preparation](../012-provider-qualification/tasks.md) and [011 sidecar network daemon](../011-sidecar-network-daemon/tasks.md),
building on [010 correctness and readiness](../010-correctness-readiness/tasks.md)

A checked historical task means its repository implementation exists. It does
not certify production readiness or a real broker/provider integration. Earlier
feature task lists retain their original paths and acceptance history; the
[current plan](plan.md) maps the consolidated codebase.

## Roadmap Baseline

- [X] R001 Create product roadmap in `specs/000-project-roadmap/spec.md`.
- [X] R002 Record architecture in `specs/000-project-roadmap/plan.md`.
- [X] R003 Record planned entities in `specs/000-project-roadmap/data-model.md`.
- [X] R004 Record architecture boundaries in `specs/000-project-roadmap/contracts/architecture-boundaries.md`.
- [X] R005 Record feature roadmap in `specs/000-project-roadmap/contracts/feature-roadmap.md`.
- [X] R006 Record scopes in `specs/000-project-roadmap/contracts/scopes.md`.
- [X] R007 Record lifecycle contract in `specs/000-project-roadmap/contracts/order-lifecycle.md`.
- [X] R008 Record sidecar design in `specs/000-project-roadmap/contracts/sidecar-relay.md`.
- [X] R009 Record provider design in `specs/000-project-roadmap/contracts/provider-compatibility.md`.

## Historical Implementation: Specs 001–003

- [X] R010 [001] Deliver `specs/001-gateway-mvp-spec/tasks.md` implementation.
- [X] R011 [001] Preserve separate read-only tier in `src/internal/auth/` and `src/internal/mcp/` after later writes were added.
- [X] R012 [001] Add CLI/backend/audit/fake acceptance tests under `tests/`.
- [X] R013 [002] Create `specs/002-order-preview-risk/spec.md`.
- [X] R014 [002] Implement deterministic preview risk in `src/internal/risk/` and `src/internal/orders/`.
- [X] R015 [002] Record preview contracts in `specs/002-order-preview-risk/contracts/`.
- [X] R016 [002] Expose preview through `src/internal/mcp/` and `src/cli/commands/`.
- [X] R017 [002] Isolate non-executable preview in `tests/contract_order_preview_no_submit.rs`.
- [X] R018 [003] Create `specs/003-paper-submit-approval/spec.md`.
- [X] R019 [003] Implement approval models/service in `src/internal/approval/`.
- [X] R020 [003] Implement paper workflow/idempotency in `src/internal/orders/`.
- [X] R021 [003] Exercise paper lifecycle in `tests/integration_order_lifecycle_paper.rs`.
- [X] R022 [003] Preserve paper/live separation in `tests/contract_paper_no_live.rs`.

## Historical Implementation: Specs 004–006

- [X] R023 [004] Create `specs/004-remote-mcp-oauth/spec.md`.
- [X] R024 [004] Implement JWT/JWKS and scope checks in `src/internal/oauth/`.
- [X] R025 [004] Implement HTTP MCP in `src/internal/mcp/`.
- [X] R026 [004] Exercise denials in `tests/contract_remote_oauth_denials.rs`.
- [X] R027 [004] Document OAuth metadata in `docs/remote-mcp-oauth.md`.
- [X] R028 [005] Create `specs/005-sidecar-relay/spec.md`.
- [X] R029 [005] Implement sidecar state/protocol primitives in `src/internal/sidecar/`; network daemon follows in spec 011 below.
- [X] R030 [005] Exercise disconnect/heartbeat in `tests/integration_sidecar_heartbeat.rs`.
- [X] R031 [005] Exercise secret isolation in `tests/replay_sidecar_secret_scan.rs`.
- [X] R032 [005] Document primitives in `docs/sidecar-relay.md`.
- [X] R033 [006] Create `specs/006-provider-compatibility/spec.md`.
- [X] R034 [006] Implement local provider scenarios in `src/internal/provider_compat/`.
- [X] R035 [006] Add local schema snapshots in `tests/provider_schema_snapshots.rs`.
- [X] R036 [006] Add local auth/redaction snapshots in `tests/provider_auth_denial_snapshots.rs` and `tests/provider_redaction_snapshots.rs`.
- [X] R037 [006] Add client examples under `examples/mcp-clients/`; real client sessions remain open below.

## Historical Implementation: Specs 007–009

- [X] R038 [007] Create `specs/007-live-trading-gated/spec.md`.
- [X] R039 [007] Implement live config in `src/internal/config/live.rs`.
- [X] R040 [007] Implement live gates in `src/internal/risk/live_gate.rs` and `src/internal/risk/live_limits.rs`.
- [X] R041 [007] Implement kill-switch state in `src/internal/orders/kill_switch.rs`.
- [X] R042 [007] Enforce audit/write gates in `src/internal/orders/live_submit.rs`.
- [X] R043 [007] Exercise default denials in `tests/contract_live_disabled_by_default.rs`.
- [X] R044 [008] Create `specs/008-operations-hardening/spec.md`.
- [X] R045 [008] Implement local metrics in `src/internal/observability/metrics.rs`.
- [X] R046 [008] Implement audit export in `src/internal/audit/export.rs`.
- [X] R047 [008] Document deployment prerequisites in `docs/production-readiness.md`.
- [X] R048 [008] Document incident/live operations in `docs/incident-review.md` and `docs/live-runbook.md`.
- [X] R049 [009] Deliver local MCP maturity surface from `specs/009-mcp-tool-maturity/tasks.md`.
- [X] R050 [009] Expose explicit schemas/scopes in `src/internal/mcp/` and `src/internal/auth/`.
- [X] R051 [009] Exercise modify/bracket and contextual fake workflows under `tests/`.
- [X] R052 [010] Create `specs/010-correctness-readiness/` to track current fixes and acceptance evidence.

## Current Network Delivery

- [X] R053 [005/011] Deliver and locally exercise the persistent authenticated read-only sidecar relay/daemon in `src/internal/sidecar/network/`, including renewal/reconnect, durable revocation, actual CLI processes with mock CPAPI, relay restart and SIGTERM. See [spec 011 evidence](../011-sidecar-network-daemon/validation.md); target-host/broker qualification remains below.

## Remaining Operational Work

- [ ] R054 [006/012] **Client/transport qualification**: local profiles, OAuth corrections, independent SDK tests and diagnostic are delivered in [spec 012](../012-provider-qualification/tasks.md). Record actual Cursor/Continue stdio sessions and remote connector sessions with HTTPS/OAuth test infrastructure separately. Cursor CLI discovery is recorded; full application/provider sessions remain unverified. See [provider compatibility](../../docs/provider-compatibility.md).
- [ ] R055 [001/003/007/013] **Broker/paper qualification**: local correctness fixes and automated CLI/stdio lifecycle, restart and failure contracts are delivered in [spec 013](../013-broker-paper-qualification/tasks.md). Record authenticated IBKR reads and paper submit/status/modify/cancel, restart recovery and failure evidence using the [qualification procedure](../../docs/broker-qualification.md). Actual broker evidence remains open.
- [ ] R056 [008/014] **Package operations and installation qualification**: deliver [R056A package guarantees](../014-package-operations/tasks.md) for durable storage, authenticated backup/restore, incident/concurrency/resource behavior and standalone distribution. Track R056B installation evidence separately by SDK, local CLI/stdio, optional HTTP/OAuth and sidecar mode. A hosted service is not required for SDK/local use; local tests do not certify external installations.
  - [X] R056A Package guarantees implemented and locally verified; see [validation](../014-package-operations/validation.md).
  - [ ] R056B Applicable installation qualification remains unrecorded.
- [ ] R057 [009] Implement documented, entitlement-aware CPAPI contextual operations and broker-native linked brackets before enabling those real broker workflows; preserve refusal in `src/internal/cpapi/` until then.

## Execution Rules

Use [spec 014](../014-package-operations/tasks.md) for package operations and its
validation record, [spec 013](../013-broker-paper-qualification/tasks.md) for broker preparation, [spec 012](../012-provider-qualification/tasks.md)
for provider preparation, [spec 011](../011-sidecar-network-daemon/tasks.md) for
networking, and [spec 010](../010-correctness-readiness/tasks.md) as the corrected
baseline. Require >=90% global workspace line coverage without
source exclusions. Before taking an open operational task, preserve one conventional
commit per corrected problem, with an automated regression test that reproduced
the failure. Do not enable broker writes, publish, deploy or mark the operational
tasks complete based only on offline tests.
