//! Fault injection uses isolated in-memory databases, never operator files.
use super::*;
use crate::internal::audit::{
    AuditDecision, AuditEventType, AuditResultStatus, broker_ticket::BrokerOrderTicket,
};
use crate::internal::orders::{IdempotencyKey, fixtures::limit_order};
use time::OffsetDateTime;

type Test = Result<(), Box<dyn std::error::Error>>;

async fn writer() -> Result<SqliteAuditWriter, GatewayError> {
    SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await
}

fn assert_closed<T>(result: Result<T, GatewayError>) {
    assert!(
        matches!(result,Err(error) if error.code==ErrorCode::AuditWriteFailed && !format!("{error:?}").contains("private-"))
    );
}

#[tokio::test]
async fn non_rfc3339_events_do_not_leave_a_gap_or_partial_link() -> Test {
    let db = writer().await?;
    let mut event = AuditEvent::local_tool("read", "test", AuditResultStatus::Called);
    event.timestamp = OffsetDateTime::from_unix_timestamp(-62_167_219_201)?;
    assert_closed(db.append(&event).await);
    for (status, expected, decision) in [
        (
            AuditResultStatus::DeniedAuth,
            AuditEventType::RemoteAuthDenied,
            AuditDecision::Deny,
        ),
        (
            AuditResultStatus::Authenticated,
            AuditEventType::RemoteAuthSucceeded,
            AuditDecision::Allow,
        ),
    ] {
        let event = AuditEvent::local_tool("read", "test", status);
        assert_eq!((event.event_type, event.decision), (expected, decision));
        db.append(&event).await?;
    }
    let report = db.verify_chain().await?;
    assert_eq!(report.events_scanned, 2);
    assert!(report.chain_valid);
    assert_eq!(
        AuditEventType::LiveApprovalRecorded.as_str(),
        "live_approval_recorded"
    );
    Ok(())
}

#[tokio::test]
async fn an_intact_link_cannot_make_an_incompatible_event_schema_readable() -> Test {
    let db = writer().await?;
    let payload = r#"{"event_type":"private-unknown"}"#;
    let link = compute_chain_hash(&db.audit_hmac_key, "", "test", payload)?;
    query("INSERT INTO audit_events(event_id,event_type,timestamp,payload_json,chain_hash) VALUES ('test','legacy',0,?1,?2)")
        .bind(payload).bind(link).execute(db.test_pool()).await?;
    assert!(db.verify_chain().await?.chain_valid);
    let req = AuditTailRequest::new(1);
    assert_closed(db.tail(req).await);
    assert_closed(db.tail_recent(req).await);
    assert_closed(db.tail_verified(req).await);
    Ok(())
}

#[tokio::test]
async fn corrupt_state_cannot_open_the_gate_or_promote_an_unknown_operation() -> Test {
    let db = writer().await?;
    query("INSERT INTO gateway_controls(control_name,payload_json) VALUES ('live_kill_switch','private-corrupt')")
        .execute(db.test_pool()).await?;
    assert_closed(db.live_kill_switch().await);
    let key = IdempotencyKey::new("unknown-state")?;
    db.insert_order_pending(&key, "hash").await?;
    query("UPDATE order_idempotency_records SET status='private-state'")
        .execute(db.test_pool())
        .await?;
    assert_closed(
        db.complete_order_idempotency(&key, "hash", &serde_json::json!({}))
            .await,
    );
    assert_closed(db.replay_order_idempotency(&key, "hash").await);
    Ok(())
}

#[tokio::test]
async fn out_of_order_or_mismatched_ticket_cannot_replace_the_confirmed_order() -> Test {
    let db = writer().await?;
    let ticket = BrokerOrderTicket {
        order: limit_order()?,
        client_order_id: IdempotencyKey::new("ticket")?,
    };
    let order_id = BrokerOrderId::from_static("71");
    db.save_broker_ticket("test", &order_id, &ticket, true)
        .await?;
    assert!(
        db.finish_broker_ticket("test", &order_id, &ticket)
            .await
            .is_err()
    );
    query("UPDATE broker_order_tickets SET payload_json=json_set(payload_json,'$.order.account_id','U7654321')")
        .execute(db.test_pool()).await?;
    let result = db
        .reserve_broker_ticket("test", &ticket.order.account_id, &order_id)
        .await;
    assert!(matches!(result,Err(error) if error.code==ErrorCode::OrderValidationFailed));
    Ok(())
}

#[test]
fn driver_failures_hide_sensitive_paths_and_raw_driver_text() {
    for failure in [
        SqlxError::Io(std::io::Error::other("private-file")),
        SqlxError::Configuration("private-config".into()),
        SqlxError::PoolTimedOut,
        SqlxError::PoolClosed,
        SqlxError::RowNotFound,
        SqlxError::Decode("private-record".into()),
    ] {
        assert_closed(Err::<(), _>(failure).audit_context("read snapshot"));
    }
}

#[tokio::test]
async fn legacy_brackets_use_indexed_lookup_even_with_unrelated_corrupt_records() -> Test {
    use crate::internal::domain::OrderGroupId;
    use crate::internal::orders::create_bracket_order_preview;
    let url = format!(
        "sqlite:file:lookup-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let pool = SqlitePool::connect(&url).await?;
    query(include_str!("../migrations/0004_order_groups.sql"))
        .execute(&pool)
        .await?;
    let parent = limit_order()?;
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: parent.account_id.clone(),
        parent,
        take_profit: limit_order()?,
        stop_loss: limit_order()?,
    };
    let preview = create_bracket_order_preview(&group)?;
    let legacy = OrderGroupRecord {
        preview,
        validated_group: group.clone(),
    };
    query("INSERT INTO order_groups VALUES (?1,'hash',?2,0), ('unrelated','hash','not-json',1)")
        .bind(group.group_id.as_uuid().to_string())
        .bind(serde_json::to_string(&legacy)?)
        .execute(&pool)
        .await?;
    let db = SqliteAuditWriter::connect(&url, Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let lookup = || {
        db.load_order_group_for_previews(
            &group.parent.preview_id,
            &group.take_profit.preview_id,
            &group.stop_loss.preview_id,
        )
    };
    assert_eq!(lookup().await?, Some(legacy));
    let plan=query("EXPLAIN QUERY PLAN SELECT payload_json FROM order_groups WHERE parent_preview_id=?1 LIMIT 2")
        .bind(group.parent.preview_id.as_uuid().to_string()).fetch_one(&pool).await?;
    assert!(
        plan.try_get::<&str, _>("detail")?
            .contains("bracket_by_parent")
    );
    let other = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        ..group.clone()
    };
    db.append_order_group(&create_bracket_order_preview(&other)?, &other)
        .await?;
    assert!(matches!(lookup().await, Err(e) if e.code==ErrorCode::ApprovalPreviewMismatch));
    Ok(())
}

#[tokio::test]
async fn valid_json_cannot_substitute_another_preview_or_approval() -> Test {
    use crate::internal::approval::{ApprovalId, ApprovalService};
    use crate::internal::domain::{AuditEventId, LocalUserId};
    use crate::internal::orders::create_order_preview;
    let db = writer().await?;
    let order = limit_order()?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    let mut approval = ApprovalService::default().create_approval(
        order.preview_id.clone(),
        order.account_id.clone(),
        LocalUserId::from_static("operator"),
        300,
    );
    db.append_order_preview(&preview, &order).await?;
    db.append_approval(&approval).await?;
    let key = IdempotencyKey::new("held")?;
    db.insert_order_pending_with_approvals(&key, "request", None, std::slice::from_ref(&approval))
        .await?;
    let expected = approval.approval_id.clone();
    approval.approval_id = ApprovalId::new();
    query("UPDATE approval_records SET payload_json=?1")
        .bind(serde_json::to_string(&approval)?)
        .execute(db.test_pool())
        .await?;
    assert!(
        matches!(db.reserved_approvals(&key).await,Err(e) if e.code==ErrorCode::ApprovalConsumed)
    );
    assert_closed(db.load_approval(&expected).await);

    for path in [
        "$.preview.preview_id",
        "$.validated_order.preview_id",
        "$.validated_order.validated_order_id",
    ] {
        let changes =
            query("UPDATE order_preview_records SET payload_json=json_set(payload_json,?1,?2)")
                .bind(path)
                .bind(uuid::Uuid::new_v4().to_string())
                .execute(db.test_pool())
                .await?;
        assert_eq!(changes.rows_affected(), 1);
        assert_closed(db.load_order_preview(&order.preview_id).await);
        query("DELETE FROM order_preview_records")
            .execute(db.test_pool())
            .await?;
        db.append_order_preview(&preview, &order).await?;
    }
    assert!(db.load_order_preview(&order.preview_id).await?.is_some());
    Ok(())
}
