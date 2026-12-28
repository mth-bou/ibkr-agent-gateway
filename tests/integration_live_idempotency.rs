#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::domain::{BrokerOrderId, ErrorCode, LocalUserId};
use ibkr_agent_gateway::testing::orders::{
    IdempotencyKey, IdempotencyStore, KillSwitch, LiveCancelRequest, LocalCandidateLiveWriter,
    PaperToLiveMigrationChecklist, cancel_live_order, submit_live_order,
};

#[tokio::test]
async fn live_submit_replays_same_request_and_rejects_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let request = live::live_submit_request()?;
    let mut idempotency_store = IdempotencyStore::default();
    let writer = CountingWriter(std::sync::atomic::AtomicUsize::new(0), None);
    let policy_registry = live::live_policy_registry()?;

    let mut legacy = serde_json::to_value(&request.approval)?;
    legacy
        .as_object_mut()
        .ok_or("approval object")?
        .remove("purpose");
    let mut wrong = request.clone();
    wrong.approval = serde_json::from_value(legacy)?;
    assert!(
        submit_live_order(wrong, &writer, &policy_registry, &mut idempotency_store)
            .await
            .is_err()
    );
    assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    let first = submit_live_order(
        request.clone(),
        &writer,
        &policy_registry,
        &mut idempotency_store,
    )
    .await?;
    let replayed = submit_live_order(
        request.clone(),
        &writer,
        &policy_registry,
        &mut idempotency_store,
    )
    .await?;
    assert_eq!(first.idempotency_key, replayed.idempotency_key);
    assert_eq!(
        first.lifecycle.broker_order_id,
        replayed.lifecycle.broker_order_id
    );

    assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 1);

    let mut conflict = request;
    conflict.order = live::validated_order(live::account_id())?;
    conflict.approval.preview_id = conflict.order.preview_id.clone();
    let Err(error) =
        submit_live_order(conflict, &writer, &policy_registry, &mut idempotency_store).await
    else {
        return Err("conflicting live submit idempotency key should be rejected".into());
    };
    assert_eq!(error.code, ErrorCode::PaperIdempotencyConflict);
    Ok(())
}

#[tokio::test]
async fn live_cancel_replays_same_request_and_rejects_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let account_id = live::account_id();
    let request = LiveCancelRequest {
        account_id: account_id.clone(),
        broker_order_id: BrokerOrderId::from_static("live-order-local"),
        idempotency_key: IdempotencyKey::new("live-cancel-key")?,
        live_config: live::live_config(account_id),
        live_scope_granted: true,
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "test open"),
        audit_available: true,
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    };
    let mut idempotency_store = IdempotencyStore::default();
    let writer = CountingWriter(std::sync::atomic::AtomicUsize::new(0), None);

    let first = cancel_live_order(request.clone(), &writer, &mut idempotency_store).await?;
    let replayed = cancel_live_order(request.clone(), &writer, &mut idempotency_store).await?;
    assert_eq!(first.idempotency_key, replayed.idempotency_key);
    assert_eq!(
        first.lifecycle.broker_order_id,
        replayed.lifecycle.broker_order_id
    );

    assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 1);

    let mut conflict = request;
    conflict.broker_order_id = BrokerOrderId::from_static("different-live-order");
    let Err(error) = cancel_live_order(conflict, &writer, &mut idempotency_store).await else {
        return Err("conflicting live cancel idempotency key should be rejected".into());
    };
    assert_eq!(error.code, ErrorCode::PaperIdempotencyConflict);
    Ok(())
}

struct CountingWriter(std::sync::atomic::AtomicUsize, Option<&'static str>);

#[async_trait::async_trait]
impl ibkr_agent_gateway::testing::orders::LiveOrderWriter for CountingWriter {
    async fn submit_live(
        &self,
        order: &ibkr_agent_gateway::prelude::ValidatedOrder,
        key: &IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::LiveSubmitReceipt,
        ibkr_agent_gateway::prelude::GatewayError,
    > {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut receipt = ibkr_agent_gateway::testing::orders::LiveOrderWriter::submit_live(
            &LocalCandidateLiveWriter,
            order,
            key,
        )
        .await?;
        receipt.broker_status = self.1.map(str::to_string);
        Ok(receipt)
    }
    async fn cancel_live(
        &self,
        account: &ibkr_agent_gateway::prelude::AccountId,
        order: &BrokerOrderId,
        key: &IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::LiveCancelReceipt,
        ibkr_agent_gateway::prelude::GatewayError,
    > {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ibkr_agent_gateway::testing::orders::LiveOrderWriter::cancel_live(
            &LocalCandidateLiveWriter,
            account,
            order,
            key,
        )
        .await
    }
    async fn modify_live(
        &self,
        account: &ibkr_agent_gateway::prelude::ValidatedOrder,
        order: &BrokerOrderId,
        changes: &ibkr_agent_gateway::testing::orders::OrderModifyFields,
        key: &IdempotencyKey,
    ) -> Result<
        ibkr_agent_gateway::testing::orders::LiveModifyReceipt,
        ibkr_agent_gateway::prelude::GatewayError,
    > {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ibkr_agent_gateway::testing::orders::LiveOrderWriter::modify_live(
            &LocalCandidateLiveWriter,
            account,
            order,
            changes,
            key,
        )
        .await
    }
}

#[tokio::test]
async fn sdk_replay_returns_original_receipt_without_second_broker_write()
-> Result<(), Box<dyn std::error::Error>> {
    let request = live::live_submit_request()?;
    let mut store = IdempotencyStore::default();
    let writer = CountingWriter(std::sync::atomic::AtomicUsize::new(0), None);
    let policy = live::live_policy_registry()?;
    let first = submit_live_order(request.clone(), &writer, &policy, &mut store).await?;
    let replayed = submit_live_order(request, &writer, &policy, &mut store).await?;
    assert_eq!(first, replayed);
    assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn live_submit_preserves_broker_terminal_status_and_replays_original_result()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::orders::LiveOrderLifecycleStatus as Status;
    for (broker_status, expected_status, has_notional) in [
        (Some("Rejected"), Status::Refused, false),
        (Some("Inactive"), Status::Refused, false),
        (Some("Refused"), Status::Refused, false),
        (Some("Filled"), Status::Filled, true),
        (Some("Cancelled"), Status::Cancelled, false),
        (Some("Canceled"), Status::Cancelled, false),
        (Some("PreSubmitted"), Status::Submitted, true),
        (Some("LocalCandidate"), Status::Submitted, true),
        (Some("UnknownBrokerStatus"), Status::Submitted, true),
        (None, Status::Submitted, true),
    ] {
        let writer = CountingWriter(std::sync::atomic::AtomicUsize::new(0), broker_status);
        let request = live::live_submit_request()?;
        let policy = live::live_policy_registry()?;
        let mut store = IdempotencyStore::default();
        let first = submit_live_order(request.clone(), &writer, &policy, &mut store).await?;
        assert_eq!(
            first.lifecycle.status, expected_status,
            "broker status {broker_status:?}"
        );
        assert_eq!(
            first.lifecycle.notional.is_some(),
            has_notional,
            "broker status {broker_status:?}"
        );
        let replayed = submit_live_order(request, &writer, &policy, &mut store).await?;
        assert_eq!(first, replayed);
        assert_eq!(writer.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    Ok(())
}
