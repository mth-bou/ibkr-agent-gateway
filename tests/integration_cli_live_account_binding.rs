#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    domain::{AuditEventId, ErrorCode, GatewayError, LocalUserId},
    orders::create_order_preview,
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
    mut order: ibkr_agent_gateway::testing::domain::ValidatedOrder,
) -> Result<
    (
        ibkr_agent_gateway::testing::domain::ValidatedOrder,
        ibkr_agent_gateway::testing::approval::ApprovalRecord,
    ),
    GatewayError,
> {
    if let Some(price) = &mut order.limit_price {
        price.amount = Decimal::from(200);
    }
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview(&preview, &order).await?;
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    db.append_approval(&approval).await?;
    Ok((order, approval))
}
fn error<T>(result: Result<T, GatewayError>, code: ErrorCode) {
    assert_eq!(result.err().map(|error| error.code), Some(code));
}

#[tokio::test]
async fn cli_live_submit_must_not_execute_an_approved_order_for_a_different_requested_account()
-> TestResult {
    use ibkr_agent_gateway::cli::commands::orders_live::{
        self, LiveCommandGates, LiveOrderCommandRuntime,
    };
    use ibkr_agent_gateway::testing::orders::{KillSwitch, LocalCandidateLiveWriter};
    for approval_matches_requested_account in [false, true] {
        let db = audit_db().await?;
        let fixtures = live::fresh_live_fixtures()?;
        let (order, approval) =
            persist_approved(&db, live::validated_order(live::account_id())?).await?;
        let approval = if approval_matches_requested_account {
            let mut replacement = live::approval_for_order(
                ibkr_agent_gateway::testing::domain::AccountId::from_static("U7654321"),
                &order,
            );
            replacement.approval_id = ibkr_agent_gateway::testing::approval::ApprovalId::new();
            db.append_approval(&replacement).await?;
            replacement
        } else {
            approval
        };
        let config = live::live_config(order.account_id.clone());
        let policy = live::live_limit_policy()?;
        db.set_live_kill_switch(&KillSwitch::open(
            LocalUserId::from_static("operator"),
            "test account binding",
        ))
        .await?;
        let result = orders_live::submit(
            LiveOrderCommandRuntime {
                audit_writer: &db,
                backend: &fixtures.backend,
                writer: &LocalCandidateLiveWriter,
                live_config: &config,
                live_policy: Some(&policy),
            },
            "U7654321",
            &approval.approval_id.as_uuid().to_string(),
            "wrong-cli-account",
            LiveCommandGates {
                enable_live: true,
                live_scope: true,
                open_kill_switch: false,
                acknowledge_migration: true,
            },
            true,
        )
        .await;
        error(result, ErrorCode::InputUnauthorizedAccount);
        assert!(db.pending_live_orders().await?.is_empty());
        assert_eq!(
            db.load_approval(&approval.approval_id).await?,
            Some(approval)
        );
    }
    Ok(())
}
