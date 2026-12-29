#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    approval::ApprovalStatus,
    audit::{
        AuditDecision, AuditEvent, AuditEventType, AuditHmacKey, AuditRecorder, AuditResultStatus,
        AuditTail, AuditTailRecord, AuditTailRequest, ReplayCase, SecretScanExpectation,
        SqliteAuditWriter, export_audit_tail_jsonl, replay_case,
    },
    domain::{
        AuditEventId, ErrorCode, GatewayError, LocalUserId, OrderPreviewId, RequestId, SessionId,
    },
    orders::{IdempotencyKey, create_bracket_order_preview, create_order_preview},
};
use serde_json::json;
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqlitePool, SqlitePoolOptions};
use std::{collections::BTreeMap, sync::Arc};
use time::OffsetDateTime;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn database() -> Result<(SqliteAuditWriter, SqlitePool), Box<dyn std::error::Error>> {
    let url = format!(
        "sqlite:file:coverage-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let writer = SqliteAuditWriter::connect(&url, Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    Ok((writer, pool))
}
fn event() -> AuditEvent {
    AuditEvent {
        event_id: AuditEventId::new(),
        event_type: AuditEventType::ToolCalled,
        timestamp: OffsetDateTime::now_utc(),
        user_id: LocalUserId::from_static("auditor"),
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        account_id_hash: None,
        tool_name: Some("ibkr_health".into()),
        scopes: vec!["ibkr:health:read".into()],
        decision: AuditDecision::Allow,
        result_status: AuditResultStatus::Called,
        error_code: None,
        input_hash: None,
        output_hash: None,
        redactions: vec![],
        metadata: BTreeMap::new(),
    }
}
fn assert_error<T>(result: Result<T, GatewayError>, code: ErrorCode) {
    assert!(matches!(result, Err(error) if error.code == code));
}

fn replay_input(input_event: AuditEvent) -> ReplayCase {
    ReplayCase {
        case_id: "audit-fixture".into(),
        input_event,
        expected_decision: AuditDecision::Allow,
        expected_output_shape: "decision::allow".into(),
        secret_scan_expectation: SecretScanExpectation::Pass,
    }
}

fn assert_unsafe_for_replay_and_export(input: AuditEvent) {
    assert_error(
        replay_case(&replay_input(input.clone())),
        ErrorCode::OutputUnsafe,
    );
    let tail = AuditTail {
        events: vec![AuditTailRecord {
            sequence_id: 1,
            event: input,
        }],
    };
    assert_error(export_audit_tail_jsonl(&tail, 1), ErrorCode::OutputUnsafe);
}

#[test]
fn audit_event_names_are_stable_for_every_workflow_kind() -> TestResult {
    use AuditEventType::*;
    for kind in [
        ToolCalled,
        ToolDeniedScope,
        ToolCompleted,
        ToolFailed,
        ToolRefused,
        BackendSessionChanged,
        BackendSessionChecked,
        OrderIntentReceived,
        OrderRiskChecked,
        OrderPreviewCreated,
        OrderPreviewRefused,
        PaperApprovalRecorded,
        PaperOrderSubmitted,
        PaperOrderCancelled,
        PaperOrderLifecycleChanged,
        LiveOrderLifecycleChanged,
        RemoteAuthSucceeded,
        RemoteAuthDenied,
        SidecarRelayForwarded,
        SidecarRelayFailed,
    ] {
        assert_eq!(serde_json::to_value(kind)?, json!(kind.as_str()));
        assert_eq!(
            serde_json::from_value::<AuditEventType>(json!(kind.as_str()))?,
            kind
        );
    }
    assert_eq!(AuditTailRequest::new(0).normalized_limit(), 100);
    assert_eq!(AuditTailRequest::new(501).normalized_limit(), 500);
    Ok(())
}

#[tokio::test]
async fn recorder_export_and_replay_preserve_redacted_decisions() -> TestResult {
    let (writer, _) = database().await?;
    let recorder = AuditRecorder::new(writer.clone());
    let event = event();
    recorder.record(&event).await?;
    let exported = writer.export_jsonl(AuditTailRequest::new(10)).await?;
    assert_eq!(exported.range.exported_count, 1);
    assert!(exported.payload_jsonl.ends_with('\n'));
    let record: AuditTailRecord = serde_json::from_str(exported.payload_jsonl.trim())?;
    assert_eq!(record.event.event_id, event.event_id);
    let mut case = replay_input(event);
    assert!(replay_case(&case)?.matched);
    case.expected_decision = AuditDecision::Deny;
    assert!(!replay_case(&case)?.matched);
    case.input_event.error_code = Some(ErrorCode::AuthMissingScope);
    case.expected_decision = AuditDecision::Allow;
    case.expected_output_shape = "refusal::AuthMissingScope".into();
    assert!(replay_case(&case)?.matched);
    assert_eq!(
        export_audit_tail_jsonl(&AuditTail { events: vec![] }, 0)?.payload_jsonl,
        ""
    );
    Ok(())
}

#[tokio::test]
async fn replay_and_export_require_sensitive_fields_to_be_redacted() -> TestResult {
    let (writer, _) = database().await?;
    let mut input = event();
    input
        .metadata
        .insert("nested".into(), json!([{"X-Api-Key": "fixture-only"}]));
    assert_unsafe_for_replay_and_export(input.clone());

    input
        .metadata
        .insert("refresh_token".into(), json!("fixture-only"));
    writer.append(&input).await?;
    let exported = writer.export_jsonl(AuditTailRequest::new(1)).await?;
    assert!(!exported.payload_jsonl.contains("fixture-only"));
    let record: AuditTailRecord = serde_json::from_str(exported.payload_jsonl.trim())?;
    assert_eq!(
        record.event.metadata["nested"][0]["X-Api-Key"],
        "[REDACTED]"
    );
    assert_eq!(record.event.metadata["refresh_token"], "[REDACTED]");
    assert_eq!(record.event.redactions.len(), 2);
    assert!(replay_case(&replay_input(record.event))?.matched);
    Ok(())
}

#[test]
fn replay_and_export_refuse_secret_like_content_even_in_noncredential_fields() -> TestResult {
    let mut invalid_timestamp = event();
    invalid_timestamp.timestamp = OffsetDateTime::UNIX_EPOCH.replace_year(-1)?;
    assert_unsafe_for_replay_and_export(invalid_timestamp);
    let mut unsafe_tool = event();
    unsafe_tool.tool_name = Some("Basic fixture-only".into());
    assert_unsafe_for_replay_and_export(unsafe_tool);
    let mut unsafe_case = replay_input(event());
    unsafe_case.case_id = "Bearer fixture-only".into();
    assert_error(replay_case(&unsafe_case), ErrorCode::OutputUnsafe);
    for marker in [
        "Bearer fixture-only",
        "Basic fixture-only",
        "ACCESS_TOKEN=fixture",
        "Authorization: fixture",
        "Password: fixture",
        "api_key=fixture",
        "/Users/fixture",
        "client_secret",
        "cookie=fixture",
        "refresh_token",
        "password=fixture",
        "/home/fixture",
        "\\Users\\fixture",
    ] {
        let mut input = event();
        input.metadata.insert("description".into(), json!(marker));
        assert_unsafe_for_replay_and_export(input);
    }
    let a = AuditHmacKey::new(vec![1; 32])?;
    assert_ne!(a, AuditHmacKey::new(vec![1; 33])?);
    assert_eq!(a.clone(), a);
    Ok(())
}

#[tokio::test]
async fn legacy_idempotency_schema_is_upgraded_without_losing_receipts() -> TestResult {
    let url = format!(
        "sqlite:file:legacy-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    query("CREATE TABLE order_idempotency_records (idempotency_key TEXT PRIMARY KEY, request_hash TEXT NOT NULL, result_hash TEXT, created_at INTEGER NOT NULL, payload_json TEXT NOT NULL)").execute(&pool).await?;
    query("INSERT INTO order_idempotency_records VALUES ('legacy-key','legacy-hash',NULL,42,'{\"safe\":true}')").execute(&pool).await?;
    let writer = SqliteAuditWriter::connect(&url, Arc::new(AuditHmacKey::ephemeral()?)).await?;
    assert_eq!(
        writer
            .replay_order_idempotency(&IdempotencyKey::new("legacy-key")?, "legacy-hash")
            .await?,
        Some(json!({"safe":true}))
    );
    let row = query("SELECT updated_at,status FROM order_idempotency_records")
        .fetch_one(&pool)
        .await?;
    assert_eq!(row.try_get::<i64, _>("updated_at")?, 42);
    assert_eq!(row.try_get::<String, _>("status")?, "submitted");
    Ok(())
}

#[tokio::test]
async fn corrupted_persisted_payloads_fail_closed_instead_of_becoming_missing_records() -> TestResult
{
    let (writer, pool) = database().await?;
    let order = live::validated_order(live::account_id())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    writer.append_order_preview(&preview, &order).await?;
    let mut approval = live::approval_for_order(order.account_id.clone(), &order);
    for status in [
        ApprovalStatus::Pending,
        ApprovalStatus::Expired,
        ApprovalStatus::Revoked,
    ] {
        approval.approval_id = ibkr_agent_gateway::testing::approval::ApprovalId::new();
        approval.status = status;
        writer.append_approval(&approval).await?;
        assert_eq!(
            writer
                .load_approval(&approval.approval_id)
                .await?
                .ok_or("missing approval")?
                .status,
            status
        );
    }
    query("UPDATE order_preview_records SET payload_json='not-json'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.load_order_preview(&order.preview_id).await,
        ErrorCode::AuditWriteFailed,
    );
    query("UPDATE approval_records SET payload_json='not-json'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.load_approval(&approval.approval_id).await,
        ErrorCode::AuditWriteFailed,
    );
    query("INSERT INTO gateway_controls VALUES ('live_kill_switch','not-json')")
        .execute(&pool)
        .await?;
    assert_error(writer.live_kill_switch().await, ErrorCode::AuditWriteFailed);
    Ok(())
}

#[tokio::test]
async fn group_preview_binding_and_corruption_are_checked_before_reuse() -> TestResult {
    use ibkr_agent_gateway::testing::domain::{OrderGroupId, ValidatedOrderGroup};
    let (writer, pool) = database().await?;
    let order = live::validated_order(live::account_id())?;
    let mut group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: order.account_id.clone(),
        parent: order.clone(),
        take_profit: live::validated_order(order.account_id.clone())?,
        stop_loss: live::validated_order(order.account_id)?,
    };
    let preview = create_bracket_order_preview(&group)?;
    group.group_id = OrderGroupId::new();
    assert_error(
        writer.append_order_group(&preview, &group).await,
        ErrorCode::OrderValidationFailed,
    );
    group.group_id = preview.group_id.clone();
    writer.append_order_group(&preview, &group).await?;
    assert!(
        writer
            .load_order_group_for_previews(
                &OrderPreviewId::new(),
                &group.take_profit.preview_id,
                &group.stop_loss.preview_id
            )
            .await?
            .is_none()
    );
    for sql in [
        "UPDATE order_groups SET payload_json=json_set(payload_json,'$.validated_group.parent.account_id','U7654321')",
        "UPDATE order_groups SET payload_json='not-json'",
    ] {
        query(sql).execute(&pool).await?;
        assert_error(
            writer
                .load_order_group_for_previews(
                    &group.parent.preview_id,
                    &group.take_profit.preview_id,
                    &group.stop_loss.preview_id,
                )
                .await,
            ErrorCode::AuditWriteFailed,
        );
    }
    let mut wrong = preview.parent;
    wrong.preview_id = OrderPreviewId::new();
    assert_error(
        writer.append_order_preview(&wrong, &group.parent).await,
        ErrorCode::OrderValidationFailed,
    );
    Ok(())
}

#[tokio::test]
async fn corrupt_receipt_and_pending_recovery_context_do_not_replay() -> TestResult {
    let (writer, pool) = database().await?;
    let key = IdempotencyKey::new("corrupt-key")?;
    writer
        .insert_order_idempotency(&key, "hash", &json!({"safe":true}))
        .await?;
    query("UPDATE order_idempotency_records SET status='unexpected'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.replay_order_idempotency(&key, "hash").await,
        ErrorCode::AuditWriteFailed,
    );
    query("UPDATE order_idempotency_records SET status='submitted',payload_json='not-json'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.replay_order_idempotency(&key, "hash").await,
        ErrorCode::AuditWriteFailed,
    );
    query("UPDATE order_idempotency_records SET status='pending_writer'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.pending_order_idempotency_records().await,
        ErrorCode::AuditWriteFailed,
    );
    Ok(())
}

#[tokio::test]
async fn damaged_pending_order_identifiers_and_statuses_are_not_polled() -> TestResult {
    let (writer, pool) = database().await?;
    for (account, broker_id, status) in [
        ("", "order", "open"),
        ("U1234567", "", "open"),
        ("U1234567", "order", "unknown-state"),
    ] {
        query("DELETE FROM live_orders_pending")
            .execute(&pool)
            .await?;
        query("INSERT INTO live_orders_pending (account_id, broker_order_id, last_status, created_at, last_polled_at) VALUES (?1,?2,?3,0,0)")
            .bind(account)
            .bind(broker_id)
            .bind(status)
            .execute(&pool)
            .await?;
        assert_error(
            writer.pending_live_orders().await,
            ErrorCode::AuditWriteFailed,
        );
    }
    Ok(())
}

#[tokio::test]
async fn audit_storage_loss_fails_reads_and_writes_closed() -> TestResult {
    let (writer, pool) = database().await?;
    query("DROP TABLE audit_events").execute(&pool).await?;
    assert_error(
        writer.tail(AuditTailRequest::new(1)).await,
        ErrorCode::AuditWriteFailed,
    );
    assert_error(
        writer.tail_verified(AuditTailRequest::new(1)).await,
        ErrorCode::AuditWriteFailed,
    );
    assert_error(writer.verify_chain().await, ErrorCode::AuditWriteFailed);
    assert_error(
        writer.export_jsonl(AuditTailRequest::new(1)).await,
        ErrorCode::AuditWriteFailed,
    );
    assert_error(writer.append(&event()).await, ErrorCode::AuditWriteFailed);
    Ok(())
}

#[tokio::test]
async fn duplicate_event_does_not_advance_the_chain_or_prevent_a_later_valid_append() -> TestResult
{
    let (writer, _) = database().await?;
    let original = event();
    writer.append(&original).await?;
    assert_error(writer.append(&original).await, ErrorCode::AuditWriteFailed);
    writer.append(&event()).await?;
    assert!(writer.verify_chain().await?.chain_valid);
    assert_eq!(
        writer.tail(AuditTailRequest::new(10)).await?.events.len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn corrupted_json_and_types_in_workflow_storage_are_reported_as_audit_failures() -> TestResult
{
    let (writer, pool) = database().await?;
    let key = IdempotencyKey::new("decode-receipt")?;
    writer
        .insert_order_idempotency(&key, "hash", &json!({"ok":true}))
        .await?;
    for column in ["request_hash", "status", "payload_json"] {
        query("UPDATE order_idempotency_records SET request_hash='hash',status='submitted',payload_json='{}'").execute(&pool).await?;
        query(sqlx_core::sql_str::AssertSqlSafe(format!(
            "UPDATE order_idempotency_records SET {column}=x'ff'"
        )))
        .execute(&pool)
        .await?;
        assert_error(
            writer.replay_order_idempotency(&key, "hash").await,
            ErrorCode::AuditWriteFailed,
        );
    }
    let original = event();
    writer.append(&original).await?;
    query("UPDATE audit_events SET payload_json='not-json'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.tail(AuditTailRequest::new(1)).await,
        ErrorCode::AuditWriteFailed,
    );
    let order = live::validated_order(live::account_id())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    writer.append_order_preview(&preview, &order).await?;
    query("UPDATE order_preview_records SET payload_json=x'ff'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.load_order_preview(&order.preview_id).await,
        ErrorCode::AuditWriteFailed,
    );
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    writer.append_approval(&approval).await?;
    query("UPDATE approval_records SET payload_json=x'ff'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.load_approval(&approval.approval_id).await,
        ErrorCode::AuditWriteFailed,
    );
    Ok(())
}

#[tokio::test]
async fn sql_write_failure_rolls_back_receipt_and_approval_completion_together() -> TestResult {
    let (writer, pool) = database().await?;
    let order = live::validated_order(live::account_id())?;
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    writer.append_approval(&approval).await?;
    let key = IdempotencyKey::new("atomic-failed-completion")?;
    writer
        .insert_order_pending_with_approvals(&key, "hash", None, std::slice::from_ref(&approval))
        .await?;
    query("CREATE TRIGGER fail_consumption BEFORE UPDATE ON approval_records BEGIN SELECT RAISE(FAIL,'simulated storage fault'); END").execute(&pool).await?;
    assert_error(
        writer
            .complete_order_workflow(
                &key,
                "hash",
                &json!({"receipt":"broker-1"}),
                std::slice::from_ref(&approval),
            )
            .await,
        ErrorCode::AuditWriteFailed,
    );
    assert_eq!(
        writer
            .load_approval(&approval.approval_id)
            .await?
            .ok_or("approval missing")?
            .status,
        ApprovalStatus::Approved
    );
    assert_eq!(writer.reserved_approvals(&key).await?.len(), 1);
    assert_error(
        writer.replay_order_idempotency(&key, "hash").await,
        ErrorCode::PaperIdempotencyConflict,
    );
    query("DROP TRIGGER fail_consumption")
        .execute(&pool)
        .await?;
    writer
        .complete_order_workflow(
            &key,
            "hash",
            &json!({"receipt":"broker-1"}),
            std::slice::from_ref(&approval),
        )
        .await?;
    assert_eq!(
        writer.replay_order_idempotency(&key, "hash").await?,
        Some(json!({"receipt":"broker-1"}))
    );
    Ok(())
}

#[tokio::test]
async fn rejected_receipt_insert_or_update_does_not_partially_commit() -> TestResult {
    for pending in [false, true] {
        let (writer, pool) = database().await?;
        let key = IdempotencyKey::new("failed-receipt")?;
        if pending {
            writer.insert_order_pending(&key, "hash").await?;
        }
        let operation = if pending { "UPDATE" } else { "INSERT" };
        query(sqlx_core::sql_str::AssertSqlSafe(format!("CREATE TRIGGER fail_receipt BEFORE {operation} ON order_idempotency_records BEGIN SELECT RAISE(FAIL,'simulated full storage'); END"))).execute(&pool).await?;
        assert_error(
            writer
                .complete_order_workflow(&key, "hash", &json!({"safe":true}), &[])
                .await,
            ErrorCode::AuditWriteFailed,
        );
        let row = query("SELECT status FROM order_idempotency_records WHERE idempotency_key=?1")
            .bind(key.as_str())
            .fetch_optional(&pool)
            .await?;
        assert_eq!(
            row.map(|row| row.try_get::<String, _>("status"))
                .transpose()?
                .as_deref(),
            pending.then_some("pending_writer")
        );
        query("DROP TRIGGER fail_receipt").execute(&pool).await?;
        writer
            .complete_order_workflow(&key, "hash", &json!({"safe":true}), &[])
            .await?;
        assert_error(
            writer
                .complete_order_workflow(&key, "different", &json!({}), &[])
                .await,
            ErrorCode::PaperIdempotencyConflict,
        );
        assert_error(
            writer
                .insert_order_idempotency(&key, "different", &json!({}))
                .await,
            ErrorCode::PaperIdempotencyConflict,
        );
    }
    Ok(())
}

#[tokio::test]
async fn live_completion_failure_keeps_the_order_pending_until_storage_recovers() -> TestResult {
    use ibkr_agent_gateway::testing::orders::{LiveOrderLifecycleRecord, LiveOrderLifecycleStatus};
    let (writer, pool) = database().await?;
    let lifecycle = LiveOrderLifecycleRecord {
        account_id: live::account_id(),
        broker_order_id: ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static(
            "broker-received",
        ),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: Some(live::market_snapshot().last.ok_or("last")?),
        execution_correlation: None,
        updated_at: OffsetDateTime::now_utc(),
    };
    let key = IdempotencyKey::new("live-storage-failure")?;
    writer.insert_order_pending(&key, "hash").await?;
    query("CREATE TRIGGER fail_live BEFORE INSERT ON live_orders_pending BEGIN SELECT RAISE(FAIL,'simulated live backlog storage failure'); END").execute(&pool).await?;
    assert_error(
        writer
            .complete_live_order_workflow(
                &key,
                "hash",
                &serde_json::to_value(&lifecycle)?,
                &lifecycle,
                &[],
            )
            .await,
        ErrorCode::AuditWriteFailed,
    );
    // Inspect from the independent connection before reusing the writer.
    let row = query(
        "SELECT status, result_hash, (SELECT count(*) FROM live_orders_pending) AS tracked
        FROM order_idempotency_records WHERE idempotency_key=?1",
    )
    .bind(key.as_str())
    .fetch_one(&pool)
    .await?;
    assert_eq!(row.try_get::<String, _>("status")?, "pending_writer");
    assert!(row.try_get::<Option<String>, _>("result_hash")?.is_none());
    assert_eq!(row.try_get::<i64, _>("tracked")?, 0);
    query("DROP TRIGGER fail_live").execute(&pool).await?;
    writer
        .complete_live_order_workflow(
            &key,
            "hash",
            &serde_json::to_value(&lifecycle)?,
            &lifecycle,
            &[],
        )
        .await?;
    assert_eq!(writer.pending_live_orders().await?.len(), 1);
    for status in [
        LiveOrderLifecycleStatus::Filled,
        LiveOrderLifecycleStatus::Cancelled,
        LiveOrderLifecycleStatus::Refused,
    ] {
        let mut finished = lifecycle.clone();
        finished.status = status;
        writer.upsert_live_order_pending(&finished).await?;
        assert!(writer.pending_live_orders().await?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn missing_approval_reservation_and_corrupt_reserved_payload_fail_closed() -> TestResult {
    let (writer, pool) = database().await?;
    let order = live::validated_order(live::account_id())?;
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    let key = IdempotencyKey::new("reserved-corrupt")?;
    assert_error(
        writer
            .insert_order_pending_with_approvals(
                &key,
                "hash",
                None,
                std::slice::from_ref(&approval),
            )
            .await,
        ErrorCode::ApprovalConsumed,
    );
    writer.append_approval(&approval).await?;
    writer
        .insert_order_pending_with_approvals(&key, "hash", None, std::slice::from_ref(&approval))
        .await?;
    query("UPDATE approval_records SET payload_json='not-json'")
        .execute(&pool)
        .await?;
    assert_error(
        writer.reserved_approvals(&key).await,
        ErrorCode::ApprovalConsumed,
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_file_migrations_preserve_the_same_legacy_receipt() -> TestResult {
    let dir = std::env::temp_dir().join(format!("ibkr-upgrade-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let url = format!("sqlite://{}?mode=rwc", dir.join("legacy.sqlite").display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    query("PRAGMA journal_mode=WAL").execute(&pool).await?;
    query("CREATE TABLE order_idempotency_records (idempotency_key TEXT PRIMARY KEY, request_hash TEXT NOT NULL, result_hash TEXT, created_at INTEGER NOT NULL, payload_json TEXT NOT NULL)").execute(&pool).await?;
    query(r#"INSERT INTO order_idempotency_records VALUES ('legacy-key','legacy-hash',NULL,42,'{"safe":true}')"#).execute(&pool).await?;
    pool.close().await;
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let (writer, other) = tokio::try_join!(
        SqliteAuditWriter::connect(&url, key.clone()),
        SqliteAuditWriter::connect(&url, key)
    )?;
    for db in [writer, other] {
        assert_eq!(
            db.replay_order_idempotency(&IdempotencyKey::new("legacy-key")?, "legacy-hash")
                .await?,
            Some(json!({"safe":true}))
        );
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn late_completion_cannot_replace_the_first_durable_receipt() -> TestResult {
    let (writer, pool) = database().await?;
    let key = IdempotencyKey::new("late-recovery")?;
    let original = json!({"status":"filled", "broker_order_id": "first"});
    writer.insert_order_pending(&key, "request").await?;
    writer
        .complete_order_idempotency(&key, "request", &original)
        .await?;
    // A replay must also preserve any already indexed usage projection.
    query("UPDATE order_idempotency_records SET usage_count=1")
        .execute(&pool)
        .await?;
    writer
        .complete_order_idempotency(&key, "request", &original)
        .await?;
    assert_error(
        writer
            .complete_order_idempotency(
                &key,
                "request",
                &json!({"status":"open", "broker_order_id":"second"}),
            )
            .await,
        ErrorCode::PaperIdempotencyConflict,
    );
    assert_eq!(
        writer.replay_order_idempotency(&key, "request").await?,
        Some(original)
    );
    assert_eq!(
        sqlx_core::query_scalar::query_scalar::<_, i64>(
            "SELECT usage_count FROM order_idempotency_records"
        )
        .fetch_one(&pool)
        .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn completion_requires_all_and_only_the_approvals_held_by_the_workflow() -> TestResult {
    let (writer, pool) = database().await?;
    let key = IdempotencyKey::new("one-reservation")?;
    let own = live::approval(live::account_id());
    let other = live::approval(live::account_id());
    writer.append_approval(&own).await?;
    writer.append_approval(&other).await?;
    let reserved = std::slice::from_ref(&own);
    let receipt = json!({});
    writer
        .insert_order_pending_with_approvals(&key, "request", None, reserved)
        .await?;
    let fresh = IdempotencyKey::new("other-receipt")?;
    assert_error(
        writer
            .complete_order_workflow(&fresh, "request", &receipt, reserved)
            .await,
        ErrorCode::ApprovalConsumed,
    );
    let replayed = writer.replay_order_idempotency(&fresh, "request").await?;
    assert!(replayed.is_none());
    for wrong in [&[][..], std::slice::from_ref(&other)] {
        assert_error(
            writer
                .complete_order_workflow(&key, "request", &receipt, wrong)
                .await,
            ErrorCode::ApprovalConsumed,
        );
        assert_eq!(writer.reserved_approvals(&key).await?, reserved);
        assert_error(
            writer.replay_order_idempotency(&key, "request").await,
            ErrorCode::PaperIdempotencyConflict,
        );
    }
    query("DELETE FROM approval_records WHERE approval_id=?1")
        .bind(own.approval_id.as_uuid().to_string())
        .execute(&pool)
        .await?;
    assert_error(
        writer.reserved_approvals(&key).await,
        ErrorCode::ApprovalConsumed,
    );
    assert_error(
        writer
            .complete_order_workflow(&key, "request", &receipt, reserved)
            .await,
        ErrorCode::ApprovalConsumed,
    );
    assert_eq!(writer.load_approval(&other.approval_id).await?, Some(other));
    assert_error(
        writer.replay_order_idempotency(&key, "request").await,
        ErrorCode::PaperIdempotencyConflict,
    );
    Ok(())
}
