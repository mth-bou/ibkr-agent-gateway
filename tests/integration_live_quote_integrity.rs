#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::domain::{ContractId, CurrencyCode, MarketDataStatus};
use ibkr_agent_gateway::testing::risk::{RiskDecision, evaluate_live_limits};
use rust_decimal::Decimal;
use time::{Duration, OffsetDateTime};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn refused(decision: RiskDecision, code: &str) {
    assert!(
        matches!(decision, RiskDecision::Refuse { refusals } if refusals.iter().any(|r| r.code == code)),
        "expected {code}"
    );
}

#[test]
fn source_timestamp_age_is_checked_even_when_reported_staleness_is_zero() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    let snapshot = context.market_snapshot.as_mut().ok_or("missing quote")?;
    snapshot.source_timestamp = OffsetDateTime::now_utc() - Duration::minutes(10);
    snapshot.staleness_seconds = 0;
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_STALE_QUOTE",
    );
    Ok(())
}

#[test]
fn quotes_do_not_become_timeless_when_price_collar_is_enabled_without_age_configuration()
-> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut policy = live::live_limit_policy()?;
    policy.max_quote_age_seconds = None;
    let mut context = live::live_limit_context()?;
    let snapshot = context.market_snapshot.as_mut().ok_or("missing quote")?;
    snapshot.source_timestamp = OffsetDateTime::now_utc() - Duration::minutes(10);
    snapshot.staleness_seconds = 0;
    refused(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_STALE_QUOTE",
    );
    Ok(())
}

#[test]
fn future_and_inconsistent_quote_timestamps_are_refused() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    for future_source in [true, false] {
        let mut context = live::live_limit_context()?;
        let snapshot = context.market_snapshot.as_mut().ok_or("missing quote")?;
        if future_source {
            snapshot.source_timestamp = OffsetDateTime::now_utc() + Duration::minutes(1);
        } else {
            snapshot.received_at = OffsetDateTime::now_utc() + Duration::minutes(1);
        }
        refused(
            evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
            "LIVE_QUOTE_TIMESTAMP_INVALID",
        );
    }
    let mut context = live::live_limit_context()?;
    let snapshot = context.market_snapshot.as_mut().ok_or("missing quote")?;
    snapshot.received_at = snapshot.source_timestamp - Duration::seconds(1);
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_QUOTE_TIMESTAMP_INVALID",
    );
    Ok(())
}

#[test]
fn non_live_quotes_are_refused_even_when_age_and_price_are_valid() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    for status in [MarketDataStatus::Delayed, MarketDataStatus::Stale] {
        let mut context = live::live_limit_context()?;
        context
            .market_snapshot
            .as_mut()
            .ok_or("missing quote")?
            .data_status = status;
        refused(
            evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
            "LIVE_MARKET_DATA_NOT_LIVE",
        );
    }
    Ok(())
}

#[test]
fn quote_must_belong_to_the_order_contract_even_if_price_matches() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    context
        .market_snapshot
        .as_mut()
        .ok_or("missing quote")?
        .contract_id = ContractId::from_static("999999");
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_MARKET_CONTRACT_MISMATCH",
    );
    Ok(())
}

#[test]
fn mixed_quote_currencies_and_invalid_prices_cannot_fall_back_to_last_price() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    for invalid_currency in [true, false] {
        let mut context = live::live_limit_context()?;
        let bid = context
            .market_snapshot
            .as_mut()
            .ok_or("missing quote")?
            .bid
            .as_mut()
            .ok_or("missing bid")?;
        if invalid_currency {
            bid.currency = CurrencyCode::new("EUR").ok_or("invalid test currency")?;
        } else {
            bid.amount = -Decimal::ONE;
        }
        refused(
            evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
            "LIVE_MARKET_SNAPSHOT_INVALID",
        );
    }
    Ok(())
}

#[test]
fn crossed_bid_ask_is_refused() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    context
        .market_snapshot
        .as_mut()
        .ok_or("missing quote")?
        .bid
        .as_mut()
        .ok_or("missing bid")?
        .amount = Decimal::from(102);
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_MARKET_SNAPSHOT_INVALID",
    );
    Ok(())
}

#[test]
fn fresh_matching_live_quote_allows_order() -> TestResult {
    assert!(matches!(
        evaluate_live_limits(
            &live::validated_order(live::account_id())?,
            &live::live_limit_policy()?,
            &live::live_limit_context()?
        ),
        RiskDecision::Allow { .. }
    ));
    Ok(())
}

#[test]
fn disabling_price_guards_does_not_authorize_a_different_contract_quote() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    context
        .market_snapshot
        .as_mut()
        .ok_or("missing quote")?
        .contract_id = ContractId::from_static("999999");
    let mut policy = live::live_limit_policy()?;
    policy.max_quote_age_seconds = None;
    policy.max_price_deviation_bps = None;
    refused(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_MARKET_CONTRACT_MISMATCH",
    );
    Ok(())
}
