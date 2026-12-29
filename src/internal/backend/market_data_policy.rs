//! Market-data stale/delayed policy application.

use crate::internal::domain::{
    ErrorCode, GatewayError, MarketDataPolicy, MarketDataStatus, OptionGreeks, StalePolicy,
};

/// Validates market-data status against local policy.
pub fn apply_market_data_policy(
    policy: &MarketDataPolicy,
    status: MarketDataStatus,
) -> Result<(), GatewayError> {
    match status {
        MarketDataStatus::Live => Ok(()),
        MarketDataStatus::Delayed if policy.allow_delayed => Ok(()),
        MarketDataStatus::Delayed => Err(GatewayError::new(
            ErrorCode::MarketDataDelayed,
            "Delayed market data is disabled",
            false,
            Some("Enable delayed data or use live market data".to_string()),
        )),
        MarketDataStatus::Stale if matches!(policy.stale_policy, StalePolicy::Warn) => Ok(()),
        MarketDataStatus::Stale => Err(GatewayError::new(
            ErrorCode::MarketDataStale,
            "Market data is stale",
            false,
            Some("Refresh market data or adjust stale policy".to_string()),
        )),
        MarketDataStatus::Unavailable => Err(GatewayError::new(
            ErrorCode::MarketDataUnavailable,
            "Market data is unavailable",
            true,
            Some("Check market data permissions or retry".to_string()),
        )),
    }
}

fn invalid_timestamp() -> GatewayError {
    GatewayError::new(
        ErrorCode::MarketDataIncomplete,
        "Market data timestamps are in the future or out of order",
        false,
        Some("Check host clock synchronization and request a new quote".to_string()),
    )
}

pub(crate) fn checked_greeks_status(
    quote: &OptionGreeks,
    policy: &MarketDataPolicy,
    now: time::OffsetDateTime,
) -> Result<MarketDataStatus, GatewayError> {
    apply_market_data_policy(policy, quote.data_status)?;
    if quote.timestamp > now {
        return Err(invalid_timestamp());
    }
    let age =
        u64::try_from((now - quote.timestamp).whole_seconds()).map_err(|_| invalid_timestamp())?;
    if age > policy.max_snapshot_age_seconds {
        apply_market_data_policy(policy, MarketDataStatus::Stale)?;
        return Ok(MarketDataStatus::Stale);
    }
    Ok(quote.data_status)
}

/// Applies freshness and delayed-data rules to a returned snapshot.
pub fn apply_snapshot_policy(
    policy: &MarketDataPolicy,
    snapshot: &mut crate::internal::domain::MarketSnapshot,
    now: time::OffsetDateTime,
) -> Result<(), GatewayError> {
    apply_market_data_policy(policy, snapshot.data_status)?;
    if snapshot.source_timestamp > now
        || snapshot.received_at > now
        || snapshot.source_timestamp > snapshot.received_at
    {
        return Err(invalid_timestamp());
    }
    let age = u64::try_from((now - snapshot.source_timestamp).whole_seconds()).unwrap_or(u64::MAX);
    snapshot.staleness_seconds = snapshot.staleness_seconds.max(age);
    if snapshot.staleness_seconds > policy.max_snapshot_age_seconds
        || snapshot.data_status == MarketDataStatus::Stale
    {
        snapshot.data_status = MarketDataStatus::Stale;
        apply_market_data_policy(policy, MarketDataStatus::Stale)?;
        const WARNING: &str = "Market data exceeds the configured maximum snapshot age";
        if !snapshot.warnings.iter().any(|value| value == WARNING) {
            snapshot.warnings.push(WARNING.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use crate::internal::domain::MarketSnapshot;

    #[test]
    fn delayed_permissions_do_not_override_missing_or_stale_quotes()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = MarketDataPolicy {
            allow_delayed: true,
            ..Default::default()
        };
        apply_market_data_policy(&policy, MarketDataStatus::Delayed)?;
        let err = apply_market_data_policy(&policy, MarketDataStatus::Unavailable);
        assert!(
            matches!(err,Err(error) if error.code == ErrorCode::MarketDataUnavailable && error.retryable)
        );
        let mut quote: MarketSnapshot = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cpapi/market_snapshot_live.json"
        ))?;
        let now = quote.received_at;
        quote.data_status = MarketDataStatus::Stale;
        apply_snapshot_policy(&policy, &mut quote, now)?;
        assert_eq!(quote.data_status, MarketDataStatus::Stale);
        assert_eq!(quote.warnings.len(), 1);
        Ok(())
    }

    #[test]
    fn greeks_check_delay_and_clock_before_allowing_fresh_quotes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut quote: OptionGreeks = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cpapi/option_greeks.json"
        ))?;
        let policy = MarketDataPolicy {
            allow_delayed: false,
            ..Default::default()
        };
        let now = quote.timestamp;
        assert_eq!(
            checked_greeks_status(&quote, &policy, now)?,
            MarketDataStatus::Live
        );
        quote.data_status = MarketDataStatus::Delayed;
        assert_eq!(
            checked_greeks_status(&quote, &policy, now)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::MarketDataDelayed)
        );
        quote.data_status = MarketDataStatus::Live;
        quote.timestamp += time::Duration::SECOND;
        assert_eq!(
            checked_greeks_status(&quote, &policy, now)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::MarketDataIncomplete)
        );
        Ok(())
    }

    #[test]
    fn a_one_second_clock_skew_is_rejected_with_recovery_guidance()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut quote: MarketSnapshot = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cpapi/market_snapshot_live.json"
        ))?;
        let now = quote.received_at;
        quote.source_timestamp = now + time::Duration::SECOND;
        let error = apply_snapshot_policy(&MarketDataPolicy::default(), &mut quote, now)
            .err()
            .ok_or("future quote accepted")?;
        assert_eq!(error.code, ErrorCode::MarketDataIncomplete);
        assert!(
            error
                .user_action
                .is_some_and(|action| action.contains("clock"))
        );
        Ok(())
    }

    #[test]
    fn a_live_label_does_not_bypass_the_configured_maximum_age()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut quote: MarketSnapshot = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cpapi/market_snapshot_live.json"
        ))?;
        let policy = MarketDataPolicy {
            stale_policy: StalePolicy::Refuse,
            ..Default::default()
        };
        let now = quote.source_timestamp + time::Duration::seconds(901);
        assert_eq!(
            apply_snapshot_policy(&policy, &mut quote, now)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::MarketDataStale)
        );
        Ok(())
    }
    #[test]
    fn stale_warning_mode_relabels_data_and_keeps_a_warning()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut quote: MarketSnapshot = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cpapi/market_snapshot_live.json"
        ))?;
        let now = quote.source_timestamp + time::Duration::seconds(901);
        apply_snapshot_policy(&MarketDataPolicy::default(), &mut quote, now)?;
        assert_eq!(quote.data_status, MarketDataStatus::Stale);
        assert_eq!(quote.staleness_seconds, 901);
        assert!(!quote.warnings.is_empty());
        let once = quote.clone();
        apply_snapshot_policy(&MarketDataPolicy::default(), &mut quote, now)?;
        assert_eq!(
            quote, once,
            "relay and local policy must not duplicate warnings"
        );
        Ok(())
    }
}
