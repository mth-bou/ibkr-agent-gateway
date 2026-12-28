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
    use ibkr_agent_gateway::testing::{
        backend::{FakeBackend, FakeFixtureStore},
        orders::{reconcile_live_orders_once, recover_pending_order_idempotency},
    };
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    assert_eq!(
        recover_pending_order_idempotency(&restored, &backend)
            .await?
            .scanned,
        0
    );
    assert_eq!(restored.pending_order_idempotency_records().await?.len(), 1);
    assert_eq!(
        restored
            .rebuild_live_order_pending_from_idempotency()
            .await?,
        0
    );
    assert_eq!(
        reconcile_live_orders_once(&restored, &backend)
            .await?
            .scanned,
        0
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
    let request = ibkr_agent_gateway::testing::audit::AuditTailRequest::new(10);
    let tail = restored.tail_verified(request).await?;
    assert_eq!(
        tail.events
            .iter()
            .map(|record| record.sequence_id)
            .collect::<Vec<_>>(),
        (591..=600).rev().collect::<Vec<_>>()
    );
    assert_restored_broker_writers_refuse_network(&restored).await?;
    query("UPDATE audit_events SET payload_json='{}' WHERE sequence_id=1")
        .execute(&read_pool)
        .await?;
    assert!(restored.tail_verified(request).await.is_err());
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

async fn assert_restored_broker_writers_refuse_network(store: &SqliteAuditWriter) -> TestResult {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig,
        cpapi::{ClientPortalClient, ClientPortalLiveWriter, ClientPortalPaperWriter},
        domain::{BrokerOrderId, TimeInForce},
        orders::{LiveOrderWriter, OrderModifyFields, PaperOrderWriter},
    };
    let server = wiremock::MockServer::start().await;
    let client = ClientPortalClient::new(url::Url::parse(&format!("{}/", server.uri()))?, false)?;
    let order = live::validated_order(live::account_id())?;
    let paper = ClientPortalPaperWriter::with_config(
        client.clone(),
        PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![order.account_id.clone()],
        },
    )
    .with_ticket_store(store.clone());
    let live = ClientPortalLiveWriter::new(client).with_ticket_store(store.clone());
    let broker_id = BrokerOrderId::from_static("123");
    let key = IdempotencyKey::new("quarantined")?;
    let changes = OrderModifyFields {
        quantity: None,
        limit_price: None,
        stop_price: None,
        time_in_force: Some(TimeInForce::Day),
        trailing_amount: None,
        trailing_percent: None,
    };
    let errors = [
        paper.submit_paper(&order, &key).await.err(),
        paper
            .cancel_paper(&order.account_id, &broker_id, &key)
            .await
            .err(),
        paper
            .modify_paper(&order.account_id, &broker_id, &changes, &key)
            .await
            .err(),
        live.submit_live(&order, &key).await.err(),
        live.cancel_live(&order.account_id, &broker_id, &key)
            .await
            .err(),
        live.modify_live(&order, &broker_id, &changes, &key)
            .await
            .err(),
    ];
    assert!(
        errors.iter().all(|error| error
            .as_ref()
            .is_some_and(|error| error.code == ErrorCode::ReadonlyWriteForbidden)),
        "{errors:?}"
    );
    assert!(
        server
            .received_requests()
            .await
            .ok_or("missing request log")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_cli_processes_share_one_approval_and_a_verifiable_audit_chain() -> TestResult {
    use tokio::{
        process::Command,
        time::{Duration, timeout},
    };
    let directory = std::env::temp_dir().join(format!("ibkr-process-ops-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    let path = directory.join("state.sqlite");
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let secret = "synthetic-ops-multiprocess-key-000001";
    let key = Arc::new(AuditHmacKey::new(secret.as_bytes().to_vec())?);
    let writer = SqliteAuditWriter::connect(&url, key.clone()).await?;
    let account = ibkr_agent_gateway::testing::domain::AccountId::from_static("DU1234567");
    let order = live::validated_order(account.clone())?;
    let preview = ibkr_agent_gateway::testing::orders::create_order_preview(
        &order,
        ibkr_agent_gateway::testing::domain::AuditEventId::new(),
        None,
        None,
    )?;
    writer.append_order_preview(&preview, &order).await?;
    let approval = live::approval_for_order(account, &order);
    writer.append_approval(&approval).await?;
    let config = directory.join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: fake\n  fixture_root: {}\nauth:\n  enabled_scopes: [ibkr:health:read, ibkr:orders:paper:submit, ibkr:orders:live:cancel]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: IBKR_OPS_TEST_KEY\npaper_trading:\n  enabled: true\n  allowed_accounts: [DU1234567]\n",
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/cpapi")
                .display(),
            path.display()
        ),
    )?;
    let mut workers = Vec::new();
    for index in 0..8 {
        let config = config.clone();
        let approval_id = approval.approval_id.as_uuid().to_string();
        workers.push(tokio::spawn(async move {
            let start = std::time::Instant::now();
            let result = timeout(
                Duration::from_secs(20),
                Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
                    .arg("--config")
                    .arg(config)
                    .args([
                        "--json",
                        "orders",
                        "submit",
                        "--account",
                        "DU1234567",
                        "--approval-id",
                        &approval_id,
                        "--idempotency-key",
                        &format!("process-{index}"),
                        "--enable-paper",
                    ])
                    .env("IBKR_OPS_TEST_KEY", secret)
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
            (result, start.elapsed().as_millis())
        }));
    }
    let backup_path = directory.join("concurrent.ibkr");
    let (backup, outcomes) = tokio::join!(
        ibkr_agent_gateway::audit::backup_state_file(&path, &backup_path, key),
        async {
            let mut values = Vec::new();
            for worker in workers {
                values.push(worker.await);
            }
            values
        }
    );
    backup?;
    let mut successes = 0;
    let mut latencies = Vec::new();
    for outcome in outcomes {
        let (result, elapsed) = outcome?;
        let output = result??;
        successes += usize::from(output.status.success());
        if !output.status.success() {
            let refusal: serde_json::Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(refusal["code"], "APPROVAL_CONSUMED", "{refusal}");
        }
        latencies.push(elapsed);
    }
    assert_eq!(successes, 1);
    assert!(writer.verify_chain().await?.chain_valid);
    assert!(writer.verify_chain().await?.events_scanned >= 8);
    assert_eq!(
        writer
            .load_approval(&approval.approval_id)
            .await?
            .ok_or("approval")?
            .status,
        ibkr_agent_gateway::testing::approval::ApprovalStatus::Consumed
    );
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let row = query("SELECT COUNT(*) FROM order_idempotency_records WHERE status='submitted'")
        .fetch_one(&pool)
        .await?;
    assert_eq!(row.try_get::<i64, _>(0)?, 1);
    // A damaged pending record must not prevent an emergency shutdown.
    query("INSERT INTO order_idempotency_records (idempotency_key, request_hash, created_at, payload_json, status) VALUES ('broken', 'hash', 0, 'not-json', 'pending_writer')").execute(&pool).await?;
    assert!(writer.pending_order_idempotency_records().await.is_err());
    writer
        .set_live_kill_switch(&KillSwitch::open(
            LocalUserId::from_static("operator"),
            "test",
        ))
        .await?;
    let closed = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .arg("--config")
        .arg(&config)
        .args([
            "--json",
            "kill-switch",
            "close",
            "--reason",
            "isolated recovery exercise",
        ])
        .env("IBKR_OPS_TEST_KEY", secret)
        .kill_on_drop(true)
        .output()
        .await?;
    assert!(
        closed.status.success(),
        "{}",
        String::from_utf8_lossy(&closed.stderr)
    );
    assert!(!writer.live_kill_switch().await?.is_open());
    latencies.sort_unstable();
    eprintln!(
        "R056 local contention: attempts=8 accepted=1 p50_ms={} p95_ms={}",
        latencies[3], latencies[7]
    );
    pool.close().await;
    drop(writer);
    let _ = std::fs::remove_dir_all(directory);
    Ok(())
}
