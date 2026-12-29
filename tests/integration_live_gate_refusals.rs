#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::approval::ApprovalStatus;
use ibkr_agent_gateway::testing::domain::{ErrorCode, GatewayError};
use ibkr_agent_gateway::testing::orders::{
    IdempotencyStore, LocalCandidateLiveWriter, submit_live_order,
};
use ibkr_agent_gateway::testing::risk::{
    LiveLimitPolicy, LivePolicyRegistry, StaticPolicyRegistry,
};
use rust_decimal::Decimal;
use time::{Duration, OffsetDateTime};

struct TestPolicyRegistry {
    policy: LiveLimitPolicy,
    available_at: OffsetDateTime,
}

#[async_trait::async_trait]
impl LivePolicyRegistry for TestPolicyRegistry {
    async fn load_policy(&self, _: &str) -> Result<LiveLimitPolicy, GatewayError> {
        while OffsetDateTime::now_utc() < self.available_at {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        Ok(self.policy.clone())
    }
}

#[tokio::test]
async fn live_submit_rechecks_preview_expiry_after_loading_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    let mut store = IdempotencyStore::default();
    request.order.expires_at = OffsetDateTime::now_utc() + Duration::milliseconds(25);
    let registry = TestPolicyRegistry {
        policy: live::live_limit_policy()?,
        available_at: request.order.expires_at,
    };
    let error = submit_live_order(request, &LocalCandidateLiveWriter, &registry, &mut store)
        .await
        .err()
        .ok_or("preview expired while loading the policy")?;
    assert_eq!(error.code, ErrorCode::LiveGateMissing);
    assert!(error.message.contains("LIVE_PREVIEW_EXPIRED"));
    assert!(store.is_empty());
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_a_registry_returning_another_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let request = live::live_submit_request()?;
    let mut store = IdempotencyStore::default();
    let registry = TestPolicyRegistry {
        policy: LiveLimitPolicy {
            policy_id: "another-policy".to_string(),
            ..live::live_limit_policy()?
        },
        available_at: OffsetDateTime::now_utc(),
    };
    let error = submit_live_order(request, &LocalCandidateLiveWriter, &registry, &mut store)
        .await
        .err()
        .ok_or("registry returned a policy unrelated to the configured id")?;
    assert_eq!(error.code, ErrorCode::LivePolicyUnknown);
    assert!(store.is_empty());
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_when_feature_is_disabled() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.live_config.enabled = false;

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("disabled live config must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveTradingDisabled);
    assert!(error.message.contains("LIVE_FEATURE_DISABLED"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_missing_live_scope() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.live_scope_granted = false;

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("missing live scope must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveGateMissing);
    assert!(error.message.contains("LIVE_SCOPE_MISSING"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_limit_policy_failure() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.live_limit_context.symbol = "MSFT".to_string();

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("symbol limit failure must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_SYMBOL_REFUSED"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_unknown_server_side_policy() -> Result<(), Box<dyn std::error::Error>>
{
    let mut request = live::live_submit_request()?;
    request.live_config.risk_policy_id = Some("missing-policy".to_string());

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = StaticPolicyRegistry::default();
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("unknown live policy id must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LivePolicyUnknown);
    Ok(())
}

#[tokio::test]
async fn live_submit_uses_server_side_policy_limits() -> Result<(), Box<dyn std::error::Error>> {
    let request = live::live_submit_request()?;
    let mut strict_policy = live::live_limit_policy()?;
    strict_policy.max_quantity = Some(ibkr_agent_gateway::testing::domain::Quantity::new(
        Decimal::ZERO,
    ));
    let policy_registry = StaticPolicyRegistry::single(strict_policy);

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("server-side strict policy must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_QUANTITY_LIMIT_REFUSED"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_limit_price_outside_market_collar()
-> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    let Some(limit_price) = &mut request.order.limit_price else {
        return Err("live test order must have a limit price".into());
    };
    limit_price.amount = Decimal::new(110, 0);

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("price collar must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_PRICE_COLLAR_REFUSED"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_stale_quote() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    let Some(snapshot) = &mut request.live_limit_context.market_snapshot else {
        return Err("live test context must have a market snapshot".into());
    };
    snapshot.staleness_seconds = 60;

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("stale quote must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_STALE_QUOTE"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_missing_market_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.live_limit_context.market_snapshot = None;

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("missing market snapshot must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_MARKET_SNAPSHOT_MISSING"));
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_mismatched_preview_id() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.approval.preview_id = ibkr_agent_gateway::testing::domain::OrderPreviewId::new();

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("mismatched approval preview id must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::ApprovalPreviewMismatch);
    Ok(())
}

#[tokio::test]
async fn live_submit_refuses_consumed_approval() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = live::live_submit_request()?;
    request.approval.status = ApprovalStatus::Consumed;

    let mut idempotency_store = IdempotencyStore::default();
    let writer = LocalCandidateLiveWriter;
    let policy_registry = live::live_policy_registry()?;
    let error = submit_live_order(request, &writer, &policy_registry, &mut idempotency_store).await;
    let Err(error) = error else {
        return Err("consumed approval must refuse".into());
    };

    assert_eq!(error.code, ErrorCode::ApprovalConsumed);
    Ok(())
}
