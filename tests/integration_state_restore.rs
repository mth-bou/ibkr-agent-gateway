#![cfg(feature = "unstable-internal-test-support")]
#[path = "common/live.rs"]
mod live;
use ibkr_agent_gateway::testing::{
    audit::AuditResultStatus,
    audit::{AuditHmacKey, SqliteAuditWriter, restore_state},
    domain::{ErrorCode, LocalUserId},
    mcp::build_mcp_tool_event,
    orders::{IdempotencyKey, KillSwitch},
};
use sqlx_core::{query::query, row::Row};
use std::sync::Arc;
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn restoration_preserves_approval_reservations_tickets_and_closes_live_control() -> TestResult
{
    let directory = std::env::temp_dir().join(format!("ibkr-restore-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    let path = directory.join("source.sqlite");
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let writer = SqliteAuditWriter::connect(&url, key.clone()).await?;
    let approval = live::approval(live::account_id());
    writer.append_approval(&approval).await?;
    let pending = IdempotencyKey::new("reserved")?;
    writer
        .insert_order_pending_with_approvals(
            &pending,
            "hash",
            None,
            std::slice::from_ref(&approval),
        )
        .await?;
    writer
        .set_live_kill_switch(&KillSwitch::open(
            LocalUserId::from_static("operator"),
            "test",
        ))
        .await?;
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    query("INSERT INTO broker_order_tickets VALUES ('hash','123','{\"complete\":true}','ready')")
        .execute(&pool)
        .await?;
    for _ in 0..600 {
        writer
            .append(&build_mcp_tool_event(
                "ibkr_health",
                "ibkr:health:read",
                AuditResultStatus::Completed,
            ))
            .await?;
    }
    let report = writer.backup_state(&directory.join("state.ibkr")).await?;
    assert_eq!(report.audit_events, 600);
    let restored_path = directory.join("restored.sqlite");
    restore_state(&directory.join("state.ibkr"), &restored_path, key.clone()).await?;
    let restored =
        SqliteAuditWriter::connect(&format!("sqlite://{}", restored_path.display()), key).await?;
    assert_eq!(
        restored.reserved_approvals(&pending).await?,
        vec![approval.clone()]
    );
    assert_eq!(
        restored.load_approval(&approval.approval_id).await?,
        Some(approval.clone())
    );
    assert!(!restored.live_kill_switch().await?.is_open());
    assert!(
        restored
            .set_live_kill_switch(&KillSwitch::open(
                LocalUserId::from_static("operator"),
                "cannot bypass restore"
            ))
            .await
            .is_err()
    );
    assert_eq!(
        restored
            .insert_order_pending_with_approvals(
                &IdempotencyKey::new("new")?,
                "new",
                None,
                &[approval]
            )
            .await
            .err()
            .ok_or("restored writes enabled")?
            .code,
        ErrorCode::ReadonlyWriteForbidden
    );
    let read_pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{}", restored_path.display()))
        .await?;
    let row = query("SELECT payload_json FROM broker_order_tickets WHERE broker_order_id='123'")
        .fetch_one(&read_pool)
        .await?;
    assert_eq!(row.try_get::<String, _>(0)?, "{\"complete\":true}");
    assert_eq!(restored.verify_chain().await?.events_scanned, 600);
    query("UPDATE audit_events SET payload_json='{}' WHERE sequence_id=600")
        .execute(&read_pool)
        .await?;
    assert!(!restored.verify_chain().await?.chain_valid);
    assert!(
        restored
            .backup_state(&directory.join("corrupt-chain.ibkr"))
            .await
            .is_err()
    );
    assert!(!directory.join("corrupt-chain.ibkr").exists());
    read_pool.close().await;
    pool.close().await;
    drop(restored);
    drop(writer);
    let _ = std::fs::remove_dir_all(directory);
    Ok(())
}
