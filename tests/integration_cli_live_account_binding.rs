#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    approval::ApprovalRecord,
    audit::{AuditHmacKey, SqliteAuditWriter},
    backend::{FakeBackend, FakeFixtureStore},
    domain::{
        AccountId, AccountMode, AuditEventId, ErrorCode, GatewayError, LocalUserId, ValidatedOrder,
    },
    orders::{IdempotencyKey, KillSwitch, LocalCandidateLiveWriter, create_order_preview},
};
use rust_decimal::Decimal;

type TestResult = Result<(), Box<dyn std::error::Error>>;
async fn audit_db() -> Result<SqliteAuditWriter, GatewayError> {
    SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await
}
async fn persist_approved(
    db: &SqliteAuditWriter,
    mut order: ValidatedOrder,
    mode: AccountMode,
) -> Result<(ValidatedOrder, ApprovalRecord), GatewayError> {
    if let Some(price) = &mut order.limit_price {
        price.amount = Decimal::from(200);
    }
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview_for_mode(&preview, &order, mode)
        .await?;
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    db.append_approval(&approval).await?;
    Ok((order, approval))
}
fn error<T>(result: Result<T, GatewayError>, code: ErrorCode) {
    assert_eq!(result.err().map(|error| error.code), Some(code));
}

async fn submit_live(
    db: &SqliteAuditWriter,
    backend: &FakeBackend,
    account: &str,
    approval: &ApprovalRecord,
    key: &str,
) -> Result<(), GatewayError> {
    use ibkr_agent_gateway::cli::commands::orders_live::{
        self, LiveCommandGates, LiveOrderCommandRuntime,
    };
    orders_live::submit(
        LiveOrderCommandRuntime {
            audit_writer: db,
            backend,
            writer: &LocalCandidateLiveWriter,
            live_config: &live::live_config(live::account_id()),
            live_policy: Some(&live::live_limit_policy()?),
        },
        account,
        &approval.approval_id.as_uuid().to_string(),
        key,
        LiveCommandGates {
            enable_live: true,
            live_scope: true,
            open_kill_switch: false,
            acknowledge_migration: true,
        },
        true,
    )
    .await
}

async fn assert_unreserved(
    db: &SqliteAuditWriter,
    key: &IdempotencyKey,
    approval: ApprovalRecord,
) -> TestResult {
    assert!(db.replay_order_idempotency(key, "unused").await?.is_none());
    assert!(db.reserved_approvals(key).await?.is_empty());
    assert_eq!(
        db.load_approval(&approval.approval_id).await?,
        Some(approval)
    );
    Ok(())
}

#[tokio::test]
async fn cli_live_submit_must_not_execute_an_approved_order_for_a_different_requested_account()
-> TestResult {
    for approval_matches_requested_account in [false, true] {
        let db = audit_db().await?;
        let fixtures = live::fresh_live_fixtures()?;
        let (order, approval) = persist_approved(
            &db,
            live::validated_order(live::account_id())?,
            AccountMode::Live,
        )
        .await?;
        let approval = if approval_matches_requested_account {
            let mut replacement =
                live::approval_for_order(AccountId::from_static("U7654321"), &order);
            replacement.approval_id = ibkr_agent_gateway::testing::approval::ApprovalId::new();
            db.append_approval(&replacement).await?;
            replacement
        } else {
            approval
        };
        db.set_live_kill_switch(&KillSwitch::open(
            LocalUserId::from_static("operator"),
            "test account binding",
        ))
        .await?;
        let key = IdempotencyKey::new("wrong-cli-account")?;
        let result = submit_live(&db, &fixtures.backend, "U7654321", &approval, key.as_str()).await;
        error(result, ErrorCode::InputUnauthorizedAccount);
        assert!(db.pending_live_orders().await?.is_empty());
        assert_unreserved(&db, &key, approval).await?;
    }
    Ok(())
}

#[tokio::test]
async fn cli_live_submit_rejects_a_paper_preview_before_reading_quotes() -> TestResult {
    let db = audit_db().await?;
    let account = live::account_id();
    let (_, approval) = persist_approved(
        &db,
        live::validated_order(account.clone())?,
        AccountMode::Paper,
    )
    .await?;
    assert_eq!(approval.purpose.account_mode(), AccountMode::Live);
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/no-quotes"));
    db.set_live_kill_switch(&KillSwitch::open(
        LocalUserId::from_static("operator"),
        "test preview mode",
    ))
    .await?;
    let key = IdempotencyKey::new("wrong-cli-live-mode")?;
    let result = submit_live(&db, &backend, account.as_str(), &approval, key.as_str()).await;
    error(result, ErrorCode::ApprovalPreviewMismatch);
    assert_unreserved(&db, &key, approval).await
}

#[tokio::test]
async fn cli_paper_approval_and_submit_reject_a_live_preview() -> TestResult {
    use ibkr_agent_gateway::cli::commands::{approvals, orders_paper};
    let db = audit_db().await?;
    let account = AccountId::from_static("DU1234567");
    let (order, approval) = persist_approved(
        &db,
        live::validated_order(account.clone())?,
        AccountMode::Live,
    )
    .await?;
    assert_eq!(approval.purpose.account_mode(), AccountMode::Paper);
    error(
        approvals::create(
            &db,
            account.as_str(),
            &order.preview_id.as_uuid().to_string(),
            300,
            true,
        )
        .await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    let key = IdempotencyKey::new("wrong-cli-paper-mode")?;
    error(
        orders_paper::submit(
            &db,
            account.as_str(),
            &approval.approval_id.as_uuid().to_string(),
            key.as_str(),
            true,
            true,
        )
        .await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    assert_unreserved(&db, &key, approval).await
}

#[tokio::test]
async fn cli_legacy_preview_can_only_replay_an_existing_live_receipt() -> TestResult {
    let url = format!(
        "sqlite:file:legacy-preview-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let db =
        SqliteAuditWriter::connect(&url, std::sync::Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let fixtures = live::fresh_live_fixtures()?;
    let account = live::account_id();
    let (order, approval) = persist_approved(
        &db,
        live::validated_order(account.clone())?,
        AccountMode::Live,
    )
    .await?;
    db.set_live_kill_switch(&KillSwitch::open(
        LocalUserId::from_static("operator"),
        "test replay",
    ))
    .await?;
    let completed = "legacy-completed";
    submit_live(
        &db,
        &fixtures.backend,
        account.as_str(),
        &approval,
        completed,
    )
    .await?;
    // Reconstruct the persisted JSON layout predating preview mode binding.
    sqlx_core::query::query("UPDATE order_preview_records SET payload_json = json_remove(payload_json, '$.account_mode')")
        .execute(&pool).await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/no-quotes"));
    submit_live(&db, &backend, account.as_str(), &approval, completed).await?;
    let fresh = live::approval_for_order(account.clone(), &order);
    db.append_approval(&fresh).await?;
    let key = IdempotencyKey::new("legacy-new")?;
    error(
        submit_live(&db, &backend, account.as_str(), &fresh, key.as_str()).await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    assert_unreserved(&db, &key, fresh).await?;
    assert_eq!(db.pending_live_orders().await?.len(), 1);
    Ok(())
}
