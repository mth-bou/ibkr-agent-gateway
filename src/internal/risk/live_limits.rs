//! Live trading hard-limit policies.

use super::policy::{RiskDecision, RiskRefusal};
use crate::internal::domain::{
    AccountId, AssetClass, ErrorCode, GatewayError, MarketDataStatus, MarketSnapshot, Money,
    Quantity, ValidatedOrder,
};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

/// Frequency limit for live submissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveFrequencyLimit {
    /// Maximum order count.
    pub max_orders: u32,
    /// Window size in seconds.
    pub window_seconds: u64,
}

/// Session limit for live submissions.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveSessionLimit {
    /// Start a new order budget at midnight UTC. Defaults to all retained history.
    #[serde(default)]
    pub reset_daily_utc: bool,
    /// Maximum order count in the current session.
    pub max_orders_per_session: u32,
    /// Maximum session notional.
    pub max_session_notional: Option<Money>,
}

/// Deterministic hard limits for live trading.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveLimitPolicy {
    /// Stable policy id.
    pub policy_id: String,
    /// Whether the live policy is enabled.
    pub enabled: bool,
    /// Maximum notional for a single order.
    pub max_notional: Option<Money>,
    /// Maximum quantity for a single order.
    pub max_quantity: Option<Quantity>,
    /// Allowed symbols.
    pub allowed_symbols: Vec<String>,
    /// Allowed asset classes.
    pub allowed_asset_classes: Vec<AssetClass>,
    /// Frequency limit.
    pub frequency_limit: Option<LiveFrequencyLimit>,
    /// Session limit.
    pub session_limit: Option<LiveSessionLimit>,
    /// Maximum allowed limit-price deviation from the market reference in bps.
    pub max_price_deviation_bps: Option<u32>,
    /// Maximum allowed quote age in seconds. With a price collar and no explicit
    /// age limit, the default 30-second bound still applies.
    pub max_quote_age_seconds: Option<u32>,
}

impl Default for LiveLimitPolicy {
    fn default() -> Self {
        Self {
            policy_id: "default-live-disabled".to_string(),
            enabled: false,
            max_notional: None,
            max_quantity: None,
            allowed_symbols: Vec::new(),
            allowed_asset_classes: Vec::new(),
            frequency_limit: None,
            session_limit: None,
            max_price_deviation_bps: Some(500),
            max_quote_age_seconds: Some(30),
        }
    }
}

/// Context needed to evaluate live limits that are not present on the order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveLimitContext {
    /// Resolved trading symbol.
    pub symbol: String,
    /// Resolved asset class.
    pub asset_class: AssetClass,
    /// Number of orders already submitted in the active frequency window.
    pub submitted_in_window: u32,
    /// Number of orders already submitted in the active session.
    pub submitted_in_session: u32,
    /// Session notional before the candidate order, tracked only when a
    /// deterministic limit price is available.
    pub session_notional: Option<Money>,
    /// Latest market snapshot for the order contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_snapshot: Option<MarketSnapshot>,
}

/// Read-only status for live limit counters and remaining budget.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LimitsStatus {
    /// Account id.
    pub account_id: AccountId,
    /// Policy id used for this status.
    pub policy_id: String,
    /// Submitted live orders inside the active frequency window.
    pub submitted_in_window: u32,
    /// Submitted live orders in the current local session history.
    pub submitted_in_session: u32,
    /// Submitted live notional in the policy currency when known. Market,
    /// stop, and trailing-stop orders without `limit_price` do not contribute
    /// to this deterministic limit-price exposure counter.
    pub session_notional: Option<Money>,
    /// Remaining orders in the frequency window when configured.
    pub remaining_window_orders: Option<u32>,
    /// Remaining orders in the local session when configured.
    pub remaining_session_orders: Option<u32>,
    /// Remaining session notional when configured and currency matches.
    pub remaining_session_notional: Option<Money>,
    /// Status timestamp.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub timestamp: OffsetDateTime,
}

/// Builds live limit context from the persisted preview order metadata.
pub fn live_limit_context_for_order(
    order: &ValidatedOrder,
    market_snapshot: Option<MarketSnapshot>,
) -> Result<LiveLimitContext, GatewayError> {
    let symbol = order
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|symbol| !symbol.is_empty())
        .ok_or_else(|| missing_live_instrument_context("symbol"))?
        .to_string();
    let asset_class = order
        .asset_class
        .ok_or_else(|| missing_live_instrument_context("asset class"))?;
    let session_notional = order.limit_price.as_ref().map(|limit_price| Money {
        amount: Decimal::ZERO,
        currency: limit_price.currency.clone(),
    });

    Ok(LiveLimitContext {
        symbol,
        asset_class,
        submitted_in_window: 0,
        submitted_in_session: 0,
        session_notional,
        market_snapshot,
    })
}

/// Evaluates live hard limits for an already validated order.
#[must_use]
pub fn evaluate_live_limits(
    order: &ValidatedOrder,
    policy: &LiveLimitPolicy,
    context: &LiveLimitContext,
) -> RiskDecision {
    let mut refusals = Vec::new();

    if !policy.enabled {
        refusals.push(refusal(
            "LIVE_LIMIT_POLICY_DISABLED",
            "Live risk policy is disabled",
            "Enable an explicit live risk policy",
        ));
    }

    if order.symbol.as_deref().map(str::trim) != Some(context.symbol.as_str())
        || context.symbol.is_empty()
        || !policy.allowed_symbols.contains(&context.symbol)
    {
        refusals.push(refusal(
            "LIVE_SYMBOL_REFUSED",
            "Symbol is not allowed by live policy",
            "Use a symbol from the live allowlist",
        ));
    }

    if order.asset_class != Some(context.asset_class)
        || !policy.allowed_asset_classes.contains(&context.asset_class)
    {
        refusals.push(refusal(
            "LIVE_ASSET_CLASS_REFUSED",
            "Asset class is not allowed by live policy",
            "Use an allowed live asset class",
        ));
    }

    if let Some(max_quantity) = &policy.max_quantity
        && order.quantity.value > max_quantity.value
    {
        refusals.push(refusal(
            "LIVE_QUANTITY_LIMIT_REFUSED",
            "Quantity exceeds live policy maximum",
            "Reduce the requested quantity",
        ));
    }

    if order.quantity.value <= Decimal::ZERO {
        refusals.push(refusal(
            "LIVE_QUANTITY_INVALID",
            "Quantity must be positive",
            "Correct the order quantity",
        ));
    }
    let mut price_currency = None;
    for price in [
        &order.limit_price,
        &order.stop_price,
        &order.trailing_amount,
    ]
    .into_iter()
    .flatten()
    {
        if price.amount <= Decimal::ZERO {
            refusals.push(refusal(
                "LIVE_PRICE_INVALID",
                "Order prices must be positive",
                "Correct order prices",
            ));
        }
        if price_currency.is_some_and(|currency| currency != &price.currency) {
            refusals.push(refusal(
                "LIVE_CURRENCY_MISMATCH",
                "Order currencies do not match",
                "Use consistent trading currencies",
            ));
        }
        price_currency = Some(&price.currency);
    }
    if order
        .trailing_percent
        .is_some_and(|percent| percent <= Decimal::ZERO || percent >= Decimal::from(100))
    {
        refusals.push(refusal(
            "LIVE_PRICE_INVALID",
            "Trailing percent must be greater than zero and less than 100",
            "Correct the trailing offset",
        ));
    }
    // Also cover tickets persisted before preview validation rejected this combination.
    if order.order_type.is_unbounded_stop() && order.limit_price.is_some() {
        refusals.push(refusal(
            "LIVE_LIMIT_PRICE_INCOMPATIBLE",
            "The broker ignores limit prices on stop and trailing stop orders",
            "Create a fresh preview with a compatible order type",
        ));
    }
    let candidate_notional = order.limit_price.as_ref().and_then(|price| {
        let notional = price.amount.checked_mul(order.quantity.value);
        if notional.is_none() {
            refusals.push(refusal(
                "LIVE_NOTIONAL_OVERFLOW",
                "Order notional exceeds decimal precision",
                "Reduce quantity or price",
            ));
        }
        notional
    });
    if let Some(max_notional) = &policy.max_notional {
        match (&order.limit_price, candidate_notional) {
            (Some(price), Some(notional)) => {
                if price.currency != max_notional.currency {
                    refusals.push(refusal(
                        "LIVE_CURRENCY_MISMATCH",
                        "Notional policy currency differs from order currency",
                        "Use a policy in the trading currency",
                    ));
                } else if notional > max_notional.amount {
                    refusals.push(refusal(
                        "LIVE_NOTIONAL_LIMIT_REFUSED",
                        "Estimated notional exceeds live policy maximum",
                        "Reduce quantity or price",
                    ));
                }
            }
            (None, _) => refusals.push(refusal(
                "LIVE_NOTIONAL_UNAVAILABLE",
                "Configured notional limit requires a limit price",
                "Use a limit or stop-limit order",
            )),
            _ => {}
        }
    }

    evaluate_market_snapshot_limits(order, policy, context, &mut refusals);

    if let Some(limit) = policy.frequency_limit
        && context.submitted_in_window >= limit.max_orders
    {
        refusals.push(refusal(
            "LIVE_FREQUENCY_LIMIT_REFUSED",
            "Live order frequency limit has been reached",
            "Wait for the live frequency window to reset",
        ));
    }

    if let Some(limit) = &policy.session_limit {
        if context.submitted_in_session >= limit.max_orders_per_session {
            refusals.push(refusal(
                "LIVE_SESSION_ORDER_LIMIT_REFUSED",
                "Live session order limit has been reached",
                "Stop trading or start a new approved session",
            ));
        }

        if let Some(session_limit) = &limit.max_session_notional {
            match (
                &context.session_notional,
                &order.limit_price,
                candidate_notional,
            ) {
                (Some(session_notional), Some(price), Some(candidate)) => {
                    if session_notional.currency != session_limit.currency
                        || price.currency != session_limit.currency
                    {
                        refusals.push(refusal(
                            "LIVE_CURRENCY_MISMATCH",
                            "Session exposure, limit and order currencies must match",
                            "Use consistent trading currencies",
                        ));
                    } else if session_notional.amount < Decimal::ZERO {
                        refusals.push(refusal(
                            "LIVE_NOTIONAL_UNAVAILABLE",
                            "Session exposure must not be negative",
                            "Refresh session exposure",
                        ));
                    } else {
                        match session_notional.amount.checked_add(candidate) {
                            Some(total) if total > session_limit.amount => refusals.push(refusal(
                                "LIVE_SESSION_NOTIONAL_LIMIT_REFUSED",
                                "Live session notional limit would be exceeded",
                                "Reduce order size or stop trading for the session",
                            )),
                            None => refusals.push(refusal(
                                "LIVE_NOTIONAL_OVERFLOW",
                                "Session notional exceeds decimal precision",
                                "Reduce order size or stop trading for the session",
                            )),
                            _ => {}
                        }
                    }
                }
                (None, _, _) | (_, None, _) => refusals.push(refusal(
                    "LIVE_NOTIONAL_UNAVAILABLE",
                    "Session notional limit requires known exposure and limit price",
                    "Refresh session exposure and use a limit order",
                )),
                _ => {}
            }
        }
    }

    if refusals.is_empty() {
        RiskDecision::Allow {
            warnings: Vec::new(),
        }
    } else {
        RiskDecision::Refuse { refusals }
    }
}

fn evaluate_market_snapshot_limits(
    order: &ValidatedOrder,
    policy: &LiveLimitPolicy,
    context: &LiveLimitContext,
    refusals: &mut Vec<RiskRefusal>,
) {
    if let Some(snapshot) = &context.market_snapshot
        && snapshot.contract_id != order.contract_id
    {
        refusals.push(refusal(
            "LIVE_MARKET_CONTRACT_MISMATCH",
            "Market snapshot does not match the order contract",
            "Fetch market data for the order contract",
        ));
        return;
    }
    let snapshot_required =
        policy.max_price_deviation_bps.is_some() || policy.max_quote_age_seconds.is_some();
    if !snapshot_required {
        return;
    }

    let Some(snapshot) = &context.market_snapshot else {
        refusals.push(refusal(
            "LIVE_MARKET_SNAPSHOT_MISSING",
            "Live price guard requires a market snapshot",
            "Refresh market data before live submit",
        ));
        return;
    };

    if snapshot.data_status == MarketDataStatus::Unavailable {
        refusals.push(refusal(
            "LIVE_MARKET_SNAPSHOT_MISSING",
            "Live price guard requires an available market snapshot",
            "Refresh market data before live submit",
        ));
        return;
    }
    if snapshot.data_status != MarketDataStatus::Live {
        refusals.push(refusal(
            "LIVE_MARKET_DATA_NOT_LIVE",
            "Live execution requires live market data",
            "Refresh live market data before live submit",
        ));
    }
    let now = OffsetDateTime::now_utc();
    if snapshot.source_timestamp > now
        || snapshot.received_at > now
        || snapshot.source_timestamp > snapshot.received_at
    {
        refusals.push(refusal(
            "LIVE_QUOTE_TIMESTAMP_INVALID",
            "Market snapshot timestamps are in the future or inconsistent",
            "Refresh market data and verify source clocks",
        ));
    }
    // A price collar must never compare against a timeless quote. Preserve the
    // default 30-second freshness bound when only the collar is configured.
    let max_age = policy.max_quote_age_seconds.unwrap_or(30);
    if now - snapshot.source_timestamp > Duration::seconds(i64::from(max_age))
        || now - snapshot.received_at > Duration::seconds(i64::from(max_age))
        || snapshot.staleness_seconds > u64::from(max_age)
    {
        refusals.push(refusal(
            "LIVE_STALE_QUOTE",
            "Market snapshot is too old for live submit",
            "Refresh market data before live submit",
        ));
    }
    let invalid_price = [&snapshot.bid, &snapshot.ask, &snapshot.last]
        .into_iter()
        .flatten()
        .any(|price| price.currency != snapshot.currency || price.amount <= Decimal::ZERO);
    let crossed_market =
        matches!((&snapshot.bid, &snapshot.ask), (Some(bid), Some(ask)) if bid.amount > ask.amount);
    let mismatched_order_currency = [
        &order.limit_price,
        &order.stop_price,
        &order.trailing_amount,
    ]
    .into_iter()
    .flatten()
    .any(|price| price.currency != snapshot.currency);
    if invalid_price || crossed_market || mismatched_order_currency {
        refusals.push(refusal(
            "LIVE_MARKET_SNAPSHOT_INVALID",
            "Market snapshot prices or currencies are inconsistent",
            "Refresh coherent positive market prices in the trading currency",
        ));
        return;
    }

    let Some(max_deviation_bps) = policy.max_price_deviation_bps else {
        return;
    };
    let Some(limit_price) = &order.limit_price else {
        return;
    };
    let Some(reference_price) = reference_price(snapshot) else {
        refusals.push(refusal(
            "LIVE_MARKET_SNAPSHOT_MISSING",
            "Live price guard requires bid/ask or last price",
            "Refresh market data before live submit",
        ));
        return;
    };
    if limit_price.currency != snapshot.currency || reference_price <= Decimal::ZERO {
        refusals.push(refusal(
            "LIVE_MARKET_SNAPSHOT_MISSING",
            "Live price guard requires a valid market reference price",
            "Refresh market data before live submit",
        ));
        return;
    }

    let Some(deviation_bps) = limit_price
        .amount
        .checked_sub(reference_price)
        .and_then(|difference| difference.abs().checked_div(reference_price))
        .and_then(|ratio| ratio.checked_mul(Decimal::from(10_000_u32)))
    else {
        refusals.push(refusal(
            "LIVE_PRICE_CALCULATION_OVERFLOW",
            "Market price comparison exceeds decimal precision",
            "Refresh prices or reduce order price",
        ));
        return;
    };
    if deviation_bps > Decimal::from(max_deviation_bps) {
        refusals.push(refusal(
            "LIVE_PRICE_COLLAR_REFUSED",
            "Limit price deviates too far from market reference",
            "Review limit price against current bid/ask",
        ));
    }
}

fn reference_price(snapshot: &MarketSnapshot) -> Option<Decimal> {
    match (&snapshot.bid, &snapshot.ask, &snapshot.last) {
        (Some(bid), Some(ask), _)
            if bid.currency == snapshot.currency && ask.currency == snapshot.currency =>
        {
            bid.amount
                .checked_add(ask.amount)?
                .checked_div(Decimal::from(2_u32))
        }
        (_, _, Some(last)) if last.currency == snapshot.currency => Some(last.amount),
        _ => None,
    }
}

fn refusal(code: &str, message: &str, user_action: &str) -> RiskRefusal {
    RiskRefusal {
        code: code.to_string(),
        message: message.to_string(),
        user_action: Some(user_action.to_string()),
    }
}

fn missing_live_instrument_context(field: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        format!("Validated order is missing live policy {field} context"),
        false,
        Some("Create a fresh order preview before live submit".to_string()),
    )
}
