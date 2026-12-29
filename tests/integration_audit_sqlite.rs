use ibkr_agent_gateway::testing::approval::{ApprovalId, ApprovalRecord, ApprovalStatus};
use ibkr_agent_gateway::testing::audit::{
    AuditDecision, AuditEvent, AuditEventType, AuditHmacKey, AuditResultStatus, SqliteAuditWriter,
};
use ibkr_agent_gateway::testing::domain::{
    AccountId, AuditEventId, BrokerOrderId, ErrorCode, GatewayError, LocalUserId, OrderPreviewId,
    RequestId, SessionId,
};
use ibkr_agent_gateway::testing::orders::{
    IdempotencyKey, LiveOrderLifecycleRecord, LiveOrderLifecycleStatus,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use time::OffsetDateTime;

#[tokio::test]
async fn appends_audit_event_to_sqlite() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(key) = AuditHmacKey::ephemeral() else {
        return Err("ephemeral audit key generation must succeed".into());
    };
    let writer = SqliteAuditWriter::connect("sqlite::memory:", Arc::new(key)).await?;
    let Some(user_id) = LocalUserId::new("local-user") else {
        return Err("valid local user id rejected".into());
    };

    let event = AuditEvent {
        event_id: AuditEventId::new(),
        event_type: AuditEventType::ToolCalled,
        timestamp: OffsetDateTime::UNIX_EPOCH,
        user_id,
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        account_id_hash: None,
        tool_name: Some("ibkr_health".to_string()),
        scopes: vec!["ibkr:health:read".to_string()],
        decision: AuditDecision::Allow,
        result_status: AuditResultStatus::Called,
        error_code: None,
        input_hash: None,
        output_hash: None,
        redactions: Vec::new(),
        metadata: BTreeMap::new(),
    };

    writer.append(&event).await?;
    Ok(())
}

#[tokio::test]
async fn chain_hash_detects_row_payload_tampering() -> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::audit::AuditTailRequest;
    use sqlx_core::query::query;
    use sqlx_sqlite::{SqlitePool, SqlitePoolOptions};

    let Ok(key) = AuditHmacKey::ephemeral() else {
        return Err("ephemeral audit key generation must succeed".into());
    };
    let key = Arc::new(key);
    // Use a shared file URI so the writer and our forensic tamper-helper
    // observe the same SQLite database.
    let url = "sqlite:file:audit_tamper?mode=memory&cache=shared";
    let writer = SqliteAuditWriter::connect(url, key.clone()).await?;
    let Some(user_id) = LocalUserId::new("local-user") else {
        return Err("valid local user id rejected".into());
    };

    for label in ["first", "second", "third"] {
        let event = AuditEvent {
            event_id: AuditEventId::new(),
            event_type: AuditEventType::ToolCalled,
            timestamp: OffsetDateTime::UNIX_EPOCH,
            user_id: user_id.clone(),
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            account_id_hash: None,
            tool_name: Some(format!("ibkr_health_{label}")),
            scopes: vec!["ibkr:health:read".to_string()],
            decision: AuditDecision::Allow,
            result_status: AuditResultStatus::Called,
            error_code: None,
            input_hash: None,
            output_hash: None,
            redactions: Vec::new(),
            metadata: BTreeMap::new(),
        };
        writer.append(&event).await?;
    }

    // Verification must pass on an untouched chain.
    let verified = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(verified.events.len(), 3);
    let verify_report = writer.verify_chain().await?;
    assert_eq!(verify_report.events_scanned, 3);
    assert!(verify_report.chain_valid);

    // Open a second handle to the same in-memory database and overwrite the
    // middle row's payload. This simulates an attacker editing the SQLite
    // file directly.
    let pool: SqlitePool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await?;
    query("UPDATE audit_events SET payload_json = ?1 WHERE sequence_id = 2")
        .bind("{\"forged\":true}")
        .execute(&pool)
        .await?;

    // Verification must now refuse the chain.
    let Err(error) = writer.tail_verified(AuditTailRequest::new(10)).await else {
        return Err("tampered row must break chain verification".into());
    };
    assert_eq!(error.code, ErrorCode::AuditWriteFailed);
    let verify_report = writer.verify_chain().await?;
    assert_eq!(verify_report.events_scanned, 2);
    assert!(!verify_report.chain_valid);
    assert_eq!(verify_report.first_break_at_sequence, Some(2));
    Ok(())
}

#[tokio::test]
async fn pending_order_idempotency_blocks_retry_until_completed()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let idempotency_key = IdempotencyKey::new("pending-submit-key")?;
    let request_hash = "stable-request-hash";

    writer
        .insert_order_pending(&idempotency_key, request_hash)
        .await?;
    let pending = writer.pending_order_idempotency_records().await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].idempotency_key, idempotency_key.as_str());

    let Err(pending_error) = writer
        .replay_order_idempotency(&idempotency_key, request_hash)
        .await
    else {
        return Err("pending writer record must block retry".into());
    };
    assert_eq!(pending_error.code, ErrorCode::PaperIdempotencyConflict);

    let payload = json!({ "broker_order_id": "paper-1", "status": "submitted" });
    writer
        .complete_order_idempotency(&idempotency_key, request_hash, &payload)
        .await?;
    assert!(writer.pending_order_idempotency_records().await?.is_empty());
    let replayed = writer
        .replay_order_idempotency(&idempotency_key, request_hash)
        .await?
        .ok_or("completed idempotency record must replay")?;
    assert_eq!(replayed, payload);
    Ok(())
}

#[tokio::test]
async fn failed_after_writer_record_blocks_retry_without_completion()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let idempotency_key = IdempotencyKey::new("failed-writer-key")?;
    let request_hash = "failed-request-hash";
    writer
        .insert_order_pending(&idempotency_key, request_hash)
        .await?;

    let writer_error = GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "writer unavailable",
        true,
        Some("check broker".to_string()),
    );
    writer
        .mark_order_failed_after_writer(&idempotency_key, request_hash, &writer_error)
        .await?;

    let Err(replay_error) = writer
        .replay_order_idempotency(&idempotency_key, request_hash)
        .await
    else {
        return Err("failed writer record must not replay or recall writer".into());
    };
    assert_eq!(replay_error.code, ErrorCode::BrokerBackendUnavailable);
    Ok(())
}

#[tokio::test]
async fn live_reconciliation_backlog_and_rate_counts_rebuild_from_idempotency()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let account = AccountId::from_static("U1234567");
    let lifecycle = LiveOrderLifecycleRecord {
        account_id: account.clone(),
        broker_order_id: BrokerOrderId::from_static("live-1"),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: None,
        execution_correlation: None,
        updated_at: OffsetDateTime::now_utc(),
    };
    let payload = serde_json::to_value(&lifecycle)?;
    writer
        .insert_order_idempotency(
            &IdempotencyKey::new("live-rate-key")?,
            "live-rate-hash",
            &payload,
        )
        .await?;

    let rebuilt = writer.rebuild_live_order_pending_from_idempotency().await?;
    assert_eq!(rebuilt, 1);
    assert_eq!(writer.pending_live_orders().await?.len(), 1);
    let counts = writer.live_rate_counts(&account, Some(300)).await?;
    assert_eq!(counts.submitted_in_window, 1);
    assert_eq!(counts.submitted_in_session, 1);

    writer
        .remove_live_order_pending(&account, &lifecycle.broker_order_id)
        .await?;
    for _ in 0..2 {
        assert_eq!(
            writer.rebuild_live_order_pending_from_idempotency().await?,
            0
        );
    }
    writer.upsert_live_order_pending(&lifecycle).await?;
    let terminal_lifecycle = LiveOrderLifecycleRecord {
        status: LiveOrderLifecycleStatus::Cancelled,
        updated_at: OffsetDateTime::now_utc(),
        ..lifecycle
    };
    writer
        .insert_order_idempotency(
            &IdempotencyKey::new("live-cancel-key")?,
            "live-cancel-hash",
            &serde_json::to_value(&terminal_lifecycle)?,
        )
        .await?;

    let rebuilt = writer.rebuild_live_order_pending_from_idempotency().await?;
    assert_eq!(rebuilt, 0);
    assert!(writer.pending_live_orders().await?.is_empty());
    let counts = writer.live_rate_counts(&account, Some(300)).await?;
    assert_eq!(counts.submitted_in_window, 1);
    assert_eq!(counts.submitted_in_session, 1);
    Ok(())
}

#[tokio::test]
async fn live_workflow_completion_consumes_approval_and_backlog_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let account = AccountId::from_static("U1234567");
    let approval = ApprovalRecord {
        approval_id: ApprovalId::new(),
        purpose: Default::default(),
        preview_id: OrderPreviewId::new(),
        account_id: account.clone(),
        approved_by: LocalUserId::from_static("operator"),
        status: ApprovalStatus::Approved,
        approved_at: Some(OffsetDateTime::now_utc()),
        expires_at: OffsetDateTime::now_utc() + time::Duration::minutes(5),
    };
    writer.append_approval(&approval).await?;
    let lifecycle = LiveOrderLifecycleRecord {
        account_id: account,
        broker_order_id: BrokerOrderId::from_static("live-atomic"),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: None,
        execution_correlation: None,
        updated_at: OffsetDateTime::now_utc(),
    };
    let payload = serde_json::to_value(&lifecycle)?;
    let idempotency_key = IdempotencyKey::new("live-atomic-key")?;
    writer
        .complete_live_order_workflow(
            &idempotency_key,
            "live-atomic-hash",
            &payload,
            &lifecycle,
            std::slice::from_ref(&approval),
        )
        .await?;

    let replayed = writer
        .replay_order_idempotency(&idempotency_key, "live-atomic-hash")
        .await?
        .ok_or("completed workflow must replay")?;
    assert_eq!(replayed, payload);
    let loaded = writer
        .load_approval(&approval.approval_id)
        .await?
        .ok_or("approval should remain persisted")?;
    assert_eq!(loaded.status, ApprovalStatus::Consumed);
    assert_eq!(writer.pending_live_orders().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn concurrent_live_workflow_completion_keeps_transaction_connection()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect("sqlite::memory:", key).await?;
    let account = AccountId::from_static("U1234567");
    let approval_a = approval_record(account.clone());
    let approval_b = approval_record(account.clone());
    writer.append_approval(&approval_a).await?;
    writer.append_approval(&approval_b).await?;

    let lifecycle_a = live_lifecycle(account.clone(), "live-concurrent-a");
    let lifecycle_b = live_lifecycle(account, "live-concurrent-b");
    let payload_a = serde_json::to_value(&lifecycle_a)?;
    let payload_b = serde_json::to_value(&lifecycle_b)?;
    let writer_a = writer.clone();
    let writer_b = writer.clone();
    let idempotency_a = IdempotencyKey::new("live-concurrent-key-a")?;
    let idempotency_b = IdempotencyKey::new("live-concurrent-key-b")?;

    let (result_a, result_b) = tokio::join!(
        writer_a.complete_live_order_workflow(
            &idempotency_a,
            "live-concurrent-hash-a",
            &payload_a,
            &lifecycle_a,
            std::slice::from_ref(&approval_a),
        ),
        writer_b.complete_live_order_workflow(
            &idempotency_b,
            "live-concurrent-hash-b",
            &payload_b,
            &lifecycle_b,
            std::slice::from_ref(&approval_b),
        )
    );
    result_a?;
    result_b?;

    assert_eq!(
        writer
            .load_approval(&approval_a.approval_id)
            .await?
            .ok_or("approval a should remain persisted")?
            .status,
        ApprovalStatus::Consumed
    );
    assert_eq!(
        writer
            .load_approval(&approval_b.approval_id)
            .await?
            .ok_or("approval b should remain persisted")?
            .status,
        ApprovalStatus::Consumed
    );
    assert_eq!(writer.pending_live_orders().await?.len(), 2);
    Ok(())
}

fn approval_record(account_id: AccountId) -> ApprovalRecord {
    ApprovalRecord {
        approval_id: ApprovalId::new(),
        purpose: Default::default(),
        preview_id: OrderPreviewId::new(),
        account_id,
        approved_by: LocalUserId::from_static("operator"),
        status: ApprovalStatus::Approved,
        approved_at: Some(OffsetDateTime::now_utc()),
        expires_at: OffsetDateTime::now_utc() + time::Duration::minutes(5),
    }
}

fn live_lifecycle(
    account_id: AccountId,
    broker_order_id: &'static str,
) -> LiveOrderLifecycleRecord {
    LiveOrderLifecycleRecord {
        account_id,
        broker_order_id: BrokerOrderId::from_static(broker_order_id),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: None,
        execution_correlation: None,
        updated_at: OffsetDateTime::now_utc(),
    }
}

#[tokio::test]
async fn approval_reservations_are_atomic_and_pre_writer_refusals_release_them()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalService,
        domain::{AccountId, LocalUserId, OrderPreviewId},
        orders::IdempotencyKey,
    };
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let mut service = ApprovalService::default();
    let first = service.create_approval(
        OrderPreviewId::new(),
        AccountId::from_static("DU1234567"),
        LocalUserId::from_static("operator"),
        300,
    );
    let second = service.create_approval(
        OrderPreviewId::new(),
        first.account_id.clone(),
        first.approved_by.clone(),
        300,
    );
    writer.append_approval(&first).await?;
    writer.append_approval(&second).await?;
    let key = IdempotencyKey::new("approval-owner")?;
    writer
        .insert_order_pending_with_approvals(&key, "hash", None, std::slice::from_ref(&first))
        .await?;
    let competing = IdempotencyKey::new("competing")?;
    let result = writer
        .insert_order_pending_with_approvals(
            &competing,
            "other",
            None,
            &[second.clone(), first.clone()],
        )
        .await;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(ibkr_agent_gateway::prelude::ErrorCode::ApprovalConsumed)
    );
    assert!(
        writer.reserved_approvals(&competing).await?.is_empty(),
        "partial bracket reservations must roll back"
    );
    writer.delete_order_pending(&key, "wrong-hash").await?;
    assert_eq!(
        writer.reserved_approvals(&key).await?.len(),
        1,
        "wrong key/hash cannot release ownership"
    );
    writer.delete_order_pending(&key, "hash").await?;
    assert!(writer.reserved_approvals(&key).await?.is_empty());
    writer
        .insert_order_pending_with_approvals(&competing, "other", None, &[first, second])
        .await?;
    assert_eq!(writer.reserved_approvals(&competing).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn ambiguous_writer_failures_keep_approvals_reserved()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalService,
        domain::{AccountId, ErrorCode, GatewayError, LocalUserId, OrderPreviewId},
        orders::IdempotencyKey,
    };
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let approval = ApprovalService::default().create_approval(
        OrderPreviewId::new(),
        AccountId::from_static("DU1234567"),
        LocalUserId::from_static("operator"),
        300,
    );
    writer.append_approval(&approval).await?;
    let key = IdempotencyKey::new("ambiguous")?;
    writer
        .insert_order_pending_with_approvals(&key, "hash", None, std::slice::from_ref(&approval))
        .await?;
    writer
        .mark_order_failed_after_writer(
            &key,
            "hash",
            &GatewayError::new(ErrorCode::BrokerBackendUnavailable, "timeout", true, None),
        )
        .await?;
    assert_eq!(writer.reserved_approvals(&key).await?.len(), 1);
    assert!(
        writer
            .insert_order_pending_with_approvals(
                &IdempotencyKey::new("retry")?,
                "retry",
                None,
                &[approval]
            )
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn durable_kill_switch_is_shared_with_an_existing_runtime_and_survives_reconnect()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{domain::LocalUserId, orders::KillSwitch};
    let dir = std::env::temp_dir().join(format!("ibkr-control-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let url = format!("sqlite://{}?mode=rwc", dir.join("audit.db").display());
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let runtime = SqliteAuditWriter::connect(&url, key.clone()).await?;
    assert!(!runtime.live_kill_switch().await?.is_open());
    let operator = SqliteAuditWriter::connect(&url, key.clone()).await?;
    operator
        .set_live_kill_switch(&KillSwitch::open(
            LocalUserId::from_static("operator"),
            "paper validated",
        ))
        .await?;
    assert!(runtime.live_kill_switch().await?.is_open());
    operator
        .set_live_kill_switch(&KillSwitch::closed(
            LocalUserId::from_static("operator"),
            "emergency",
        ))
        .await?;
    assert!(!runtime.live_kill_switch().await?.is_open());
    let restarted = SqliteAuditWriter::connect(&url, key).await?;
    assert!(!restarted.live_kill_switch().await?.is_open());
    drop((operator, runtime, restarted));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn paper_receipts_never_consume_the_live_session_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = AccountId::from_static("DU1234567");
    let payload = json!({"account_id":account.as_str(),"broker_order_id":"paper-1","status":"submitted","updated_at":"2026-05-01T00:00:00Z"});
    writer
        .insert_order_idempotency(&IdempotencyKey::new("paper-history")?, "hash", &payload)
        .await?;
    assert_eq!(
        writer.rebuild_live_order_pending_from_idempotency().await?,
        0
    );
    let counts = writer.live_rate_counts(&account, None).await?;
    assert_eq!(counts.submitted_in_session, 0);
    Ok(())
}

#[tokio::test]
async fn persisted_notional_overflow_is_a_refusal_instead_of_a_process_panic()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = AccountId::from_static("U1234567");
    for (key, amount) in [
        ("large-one", rust_decimal::Decimal::MAX.to_string()),
        ("large-two", "1".to_string()),
    ] {
        let payload = json!({"account_id":account.as_str(),"broker_order_id":key,"status":"submitted","notional":{"amount":amount,"currency":"USD"},"execution_correlation":null,"updated_at":"2026-05-01T00:00:00Z"});
        writer
            .insert_order_idempotency(&IdempotencyKey::new(key)?, "hash", &payload)
            .await?;
    }
    let currency = ibkr_agent_gateway::prelude::CurrencyCode::new("USD").ok_or("currency")?;
    assert!(
        writer
            .live_rate_counts_with_session_currency(&account, None, Some(&currency))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn bounded_session_refuses_unknown_or_incompatible_historical_live_notional()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        domain::{AssetClass, CurrencyCode, Money},
        risk::{LiveLimitContext, LiveLimitPolicy, LiveSessionLimit, apply_live_rate_counters},
    };
    use rust_decimal::Decimal;
    let usd = CurrencyCode::new("USD").ok_or("currency")?;
    let eur = CurrencyCode::new("EUR").ok_or("currency")?;
    for historical_notional in [
        None,
        Some(Money {
            amount: Decimal::ONE,
            currency: eur,
        }),
        Some(Money {
            amount: -Decimal::ONE,
            currency: usd.clone(),
        }),
    ] {
        let writer =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let account = AccountId::from_static("U1234567");
        let lifecycle = LiveOrderLifecycleRecord {
            account_id: account.clone(),
            broker_order_id: BrokerOrderId::from_static("historical-recovered"),
            status: LiveOrderLifecycleStatus::Open,
            notional: historical_notional,
            execution_correlation: None,
            updated_at: OffsetDateTime::now_utc(),
        };
        writer
            .complete_live_order_workflow(
                &IdempotencyKey::new("historical-submit")?,
                "hash",
                &serde_json::to_value(&lifecycle)?,
                &lifecycle,
                &[],
            )
            .await?;
        let error = writer
            .live_rate_counts_with_session_currency(&account, Some(300), Some(&usd))
            .await
            .err()
            .ok_or("unknown history was treated as zero")?;
        assert_eq!(error.code, ErrorCode::LiveLimitRefused);
        let mut policy = LiveLimitPolicy {
            policy_id: "bounded-session".to_string(),
            enabled: true,
            session_limit: Some(LiveSessionLimit {
                reset_daily_utc: false,
                max_orders_per_session: 10,
                max_session_notional: Some(Money {
                    amount: Decimal::from(100),
                    currency: usd.clone(),
                }),
            }),
            ..Default::default()
        };
        let mut context = LiveLimitContext {
            symbol: "AAPL".to_string(),
            asset_class: AssetClass::Stock,
            submitted_in_window: 0,
            submitted_in_session: 0,
            session_notional: Some(Money {
                amount: Decimal::ZERO,
                currency: usd.clone(),
            }),
            market_snapshot: None,
        };
        assert_eq!(
            apply_live_rate_counters(&writer, &account, &policy, &mut context)
                .await
                .err()
                .ok_or("bounded counter accepted unknown history")?
                .code,
            ErrorCode::LiveLimitRefused
        );
        // Operators can explicitly choose an order-count-only policy; it must
        // not silently acquire a notional cap from the incoming order currency.
        policy
            .session_limit
            .as_mut()
            .ok_or("session policy")?
            .max_session_notional = None;
        apply_live_rate_counters(&writer, &account, &policy, &mut context).await?;
        assert_eq!(context.submitted_in_session, 1);
        assert_eq!(
            writer
                .live_rate_counts(&account, Some(300))
                .await?
                .submitted_in_session,
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn audit_append_does_not_lend_its_transaction_to_workflow_writes()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let event = ibkr_agent_gateway::testing::mcp::build_mcp_tool_event(
        "ibkr_health",
        "ibkr:health:read",
        AuditResultStatus::Completed,
    );
    let key = IdempotencyKey::new("concurrent-audit-workflow")?;
    let (audit, workflow) = tokio::join!(
        writer.append(&event),
        writer.insert_order_pending(&key, "request")
    );
    audit?;
    workflow?;
    assert!(writer.verify_chain().await?.chain_valid);
    assert_eq!(writer.pending_order_idempotency_records().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn upgrade_removes_only_paper_tracking_and_keeps_replay_evidence()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::audit::{
        OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
    };
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = AccountId::from_static("DU1234567");
    let context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Paper,
        operation: OrderIdempotencyOperation::Submit,
        account_id: account.clone(),
        broker_order_id: None,
    };
    let key = IdempotencyKey::new("paper-tracking")?;
    let payload = json!({"account_id":account.as_str(),"broker_order_id":"123","status":"submitted","updated_at":"2026-05-01T00:00:00Z"});
    writer
        .insert_order_pending_with_context(&key, "hash", Some(&context))
        .await?;
    writer
        .complete_order_workflow(&key, "hash", &payload, &[])
        .await?;
    for id in ["123", "456"] {
        writer
            .upsert_live_order_pending(&LiveOrderLifecycleRecord {
                account_id: account.clone(),
                broker_order_id: BrokerOrderId::from_static(id),
                status: LiveOrderLifecycleStatus::Submitted,
                notional: None,
                execution_correlation: None,
                updated_at: OffsetDateTime::now_utc(),
            })
            .await?;
    }
    for _ in 0..2 {
        assert_eq!(
            writer.rebuild_live_order_pending_from_idempotency().await?,
            1
        );
        assert_eq!(
            writer.pending_live_orders().await?[0]
                .broker_order_id
                .as_str(),
            "456"
        );
    }
    assert_eq!(
        writer.replay_order_idempotency(&key, "hash").await?,
        Some(payload)
    );
    Ok(())
}

#[tokio::test]
async fn standalone_consumption_preserves_metadata_and_cannot_steal_a_reservation()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::approval::ApprovalService;
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let mut approval = ApprovalService::default().create_approval(
        OrderPreviewId::new(),
        AccountId::from_static("DU1234567"),
        LocalUserId::from_static("operator"),
        300,
    );
    assert!(writer.mark_approval_consumed(&approval).await.is_err());
    writer.append_approval(&approval).await?;
    let mut wrong = approval.clone();
    wrong.account_id = AccountId::from_static("DU7654321");
    assert!(writer.mark_approval_consumed(&wrong).await.is_err());
    wrong = approval.clone();
    wrong.preview_id = OrderPreviewId::new();
    assert!(writer.mark_approval_consumed(&wrong).await.is_err());
    let key = IdempotencyKey::new("standalone")?;
    writer
        .insert_order_pending_with_approvals(&key, "request", None, std::slice::from_ref(&approval))
        .await?;
    assert_eq!(
        writer
            .mark_approval_consumed(&approval)
            .await
            .err()
            .map(|e| e.code),
        Some(ErrorCode::ApprovalConsumed)
    );
    assert_eq!(writer.reserved_approvals(&key).await?, [approval.clone()]);
    writer.delete_order_pending(&key, "request").await?;
    let mut stale = approval.clone();
    stale.approved_by = LocalUserId::from_static("untrusted");
    writer.mark_approval_consumed(&stale).await?;
    writer.mark_approval_consumed(&approval).await?;
    approval.status = ApprovalStatus::Consumed;
    assert_eq!(
        writer.load_approval(&approval.approval_id).await?,
        Some(approval)
    );
    Ok(())
}
