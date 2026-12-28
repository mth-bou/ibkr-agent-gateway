use ibkr_agent_gateway::testing::domain::ErrorCode;
use ibkr_agent_gateway::testing::orders::{IdempotencyDecision, IdempotencyKey, IdempotencyStore};
use time::Duration;

#[test]
fn same_idempotency_key_replays_same_request() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = IdempotencyStore::default();
    let key = IdempotencyKey::new("paper-submit-key")?;

    let first = store.record_or_replay(key.clone(), "request-hash")?;
    let second = store.record_or_replay(key, "request-hash")?;

    assert_eq!(first, IdempotencyDecision::New);
    assert_eq!(second, IdempotencyDecision::Replayed);
    Ok(())
}

#[test]
fn same_idempotency_key_rejects_different_request() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = IdempotencyStore::default();
    let key = IdempotencyKey::new("paper-submit-key")?;

    store.record_or_replay(key.clone(), "request-hash")?;
    let Err(error) = store.record_or_replay(key, "different-request-hash") else {
        return Err("different request hash unexpectedly replayed".into());
    };

    assert_eq!(error.code, ErrorCode::PaperIdempotencyConflict);
    Ok(())
}

#[test]
fn idempotency_store_evicts_when_capacity_is_reached() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = IdempotencyStore::bounded(2, Duration::hours(1));

    store.record_or_replay(IdempotencyKey::new("first")?, "request-1")?;
    store.record_or_replay(IdempotencyKey::new("second")?, "request-2")?;
    store.record_or_replay(IdempotencyKey::new("third")?, "request-3")?;

    assert_eq!(store.len(), 2);
    Ok(())
}

#[path = "common/live.rs"]
mod live;

#[tokio::test]
async fn paper_receipt_replay_does_not_reach_the_broker_twice()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{config::PaperTradingConfig, orders::*};
    let mut live = live::live_submit_request()?;
    live.approval.purpose = ibkr_agent_gateway::testing::approval::ApprovalPurpose::Paper;
    let request = PaperSubmitRequest {
        paper_config: PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![live.order.account_id.clone()],
        },
        order: live.order,
        approval: live.approval,
        idempotency_key: live.idempotency_key,
    };
    let mut store = IdempotencyStore::default();
    let writer = LocalCandidatePaperWriter;
    let first = submit_paper_order(request.clone(), &writer, &mut store).await?;
    let second = submit_paper_order(request, &writer, &mut store).await?;
    assert_eq!(
        first, second,
        "replay must retain the original receipt timestamp"
    );
    Ok(())
}
