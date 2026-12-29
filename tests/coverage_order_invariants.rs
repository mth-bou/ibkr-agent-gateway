#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    domain::{AssetClass, ErrorCode},
    orders::{IdempotencyStore, LocalCandidateLiveWriter, submit_live_order},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn stale_limit_context_cannot_authorize_a_different_instrument() -> TestResult {
    let registry = live::live_policy_registry()?;
    for (symbol, class, expected) in [
        (Some("MSFT"), Some(AssetClass::Stock), "LIVE_SYMBOL_REFUSED"),
        (None, Some(AssetClass::Stock), "LIVE_SYMBOL_REFUSED"),
        (
            Some("AAPL"),
            Some(AssetClass::Etf),
            "LIVE_ASSET_CLASS_REFUSED",
        ),
        (Some("AAPL"), None, "LIVE_ASSET_CLASS_REFUSED"),
    ] {
        let mut request = live::live_submit_request()?;
        request.order.symbol = symbol.map(str::to_owned);
        request.order.asset_class = class;
        let mut store = IdempotencyStore::default();
        let error = submit_live_order(request, &LocalCandidateLiveWriter, &registry, &mut store)
            .await
            .err()
            .ok_or("accepted an order outside the allowlist")?;
        assert_eq!(error.code, ErrorCode::LiveLimitRefused);
        assert!(error.message.contains(expected));
        assert!(store.is_empty());
    }
    Ok(())
}
