#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    domain::{AccountId, ErrorCode, OrderGroupId},
};
use serde_json::json;
use sqlx_core::query::query;
use sqlx_sqlite::SqlitePool;
use std::sync::Arc;

#[tokio::test]
async fn upgrade_rechecks_partial_brackets_without_poisoning_other_accounts()
-> Result<(), Box<dyn std::error::Error>> {
    let url = format!(
        "sqlite:file:groups-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let initial = SqliteAuditWriter::connect(&url, key.clone()).await?;
    let pool = SqlitePool::connect(&url).await?;
    query("DELETE FROM gateway_controls WHERE control_name='bracket_usage_v2'")
        .execute(&pool)
        .await?;
    for (name, ids) in [
        ("U1", json!(["1"])),
        ("U2", json!(["1", "2", "3"])),
        ("U3", json!(["1", "1", "2"])),
        ("U4", json!([" ", "1", "2"])),
    ] {
        let receipt = json!({"status":"submitted","account_id":name,
            "group_id":OrderGroupId::new(),"broker_order_ids":ids});
        query("INSERT INTO order_idempotency_records
              (idempotency_key, request_hash, status, created_at, workflow_kind, operation, payload_json, usage_account, usage_count)
              VALUES (?1, 'request', 'submitted', unixepoch(), 'live', 'submit', ?2, ?1, 1)")
            .bind(name).bind(receipt.to_string()).execute(&pool).await?;
    }
    let valid = AccountId::from_static("U2");
    assert_eq!(
        initial
            .live_rate_counts(&valid, None)
            .await?
            .submitted_in_session,
        1
    );
    let writer = SqliteAuditWriter::connect(&url, key.clone()).await?;
    for account in ["U1", "U3", "U4"] {
        let result = writer
            .live_rate_counts(&AccountId::from_static(account), Some(60))
            .await;
        assert!(matches!(result,Err(error) if error.code==ErrorCode::LiveLimitRefused));
    }
    let counts = writer.live_rate_counts(&valid, Some(60)).await?;
    assert_eq!(
        (counts.submitted_in_session, counts.submitted_in_window),
        (3, 3)
    );
    query("CREATE TRIGGER forbid_projection BEFORE UPDATE OF usage_count ON order_idempotency_records BEGIN SELECT RAISE(FAIL,'duplicate'); END").execute(&pool).await?;
    let reopened = SqliteAuditWriter::connect(&url, key).await?;
    assert_eq!(reopened.live_rate_counts(&valid, Some(60)).await?, counts);
    Ok(())
}
