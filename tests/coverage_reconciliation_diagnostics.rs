#![cfg(feature = "unstable-internal-test-support")]
// Keep the tracing subscriber isolated from tests installing other dispatchers.
#[path = "common/diagnostics.rs"]
mod diagnostics;
use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    backend::{FakeBackend, FakeFixtureStore},
    domain::{AccountId, BrokerOrderId},
    orders::{LiveOrderLifecycleRecord, LiveOrderLifecycleStatus, reconcile_live_orders_once},
};
use std::sync::Arc;
use time::OffsetDateTime;

#[tokio::test]
async fn reconciliation_diagnostics_redact_broker_ids() -> Result<(), Box<dyn std::error::Error>> {
    use tracing::instrument::WithSubscriber;
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let sensitive = "sensitive-broker-order";
    writer
        .upsert_live_order_pending(&LiveOrderLifecycleRecord {
            account_id: AccountId::from_static("DU1234567"),
            broker_order_id: BrokerOrderId::from_static(sensitive),
            status: LiveOrderLifecycleStatus::Submitted,
            notional: None,
            execution_correlation: None,
            updated_at: OffsetDateTime::now_utc(),
        })
        .await?;
    for root in ["tests/fixtures/missing-order", "tests/fixtures/cpapi"] {
        let fixture = FakeBackend::new(FakeFixtureStore::new(root));
        let (sender, receiver) = std::sync::mpsc::channel();
        let report = reconcile_live_orders_once(&writer, &fixture)
            .with_subscriber(diagnostics::Diagnostics(sender))
            .await?;
        assert_eq!(report.unresolved, 1);
        let event = receiver
            .try_iter()
            .find(|line| line.contains("orders.reconciler"))
            .ok_or("missing reconciliation warning")?;
        assert!(!event.contains(sensitive));
        assert!(!event.contains("broker_order_id"));
    }
    Ok(())
}
