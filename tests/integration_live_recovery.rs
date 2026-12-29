#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    audit::{
        AuditHmacKey, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
        OrderIdempotencyWorkflow, SqliteAuditWriter,
    },
    backend::{FakeBackend, FakeFixtureStore},
    domain::{AccountMode, AuditEventId, CurrencyCode},
    orders::{IdempotencyKey, create_order_preview, recover_pending_order_idempotency},
};
use std::sync::Arc;

#[tokio::test]
async fn recovered_submit_charges_only_the_verified_approved_notional()
-> Result<(), Box<dyn std::error::Error>> {
    for mismatch in [false, true] {
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let account = live::account_id();
        let mut order = live::validated_order(account.clone())?;
        if mismatch {
            order.quantity.value += rust_decimal::Decimal::ONE;
        }
        let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
        audit
            .append_order_preview_for_mode(&preview, &order, AccountMode::Live)
            .await?;
        let approval = live::approval_for_order(account.clone(), &order);
        audit.append_approval(&approval).await?;
        let context = OrderIdempotencyRecoveryContext {
            workflow: OrderIdempotencyWorkflow::Live,
            operation: OrderIdempotencyOperation::Submit,
            account_id: account.clone(),
            broker_order_id: None,
        };
        let key = IdempotencyKey::new("lost-reply")?;
        audit
            .insert_order_pending_with_approvals(&key, "request", Some(&context), &[approval])
            .await?;
        let broker = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/recovery"));
        let report = recover_pending_order_idempotency(&audit, &broker).await?;
        assert_eq!(report.completed, 1);
        assert_eq!(
            audit.reserved_approvals(&key).await?[0].status,
            ibkr_agent_gateway::testing::approval::ApprovalStatus::Consumed
        );
        let currency = CurrencyCode::new("USD").ok_or("USD")?;
        let counts = audit
            .live_rate_counts_with_session_currency(&account, None, Some(&currency))
            .await;
        if mismatch {
            assert!(counts.is_err());
        } else {
            let counts = counts?;
            assert_eq!(counts.submitted_in_session, 1);
            assert_eq!(counts.session_notional, order.limit_price);
        }
    }
    Ok(())
}
