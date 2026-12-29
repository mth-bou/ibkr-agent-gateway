//! Pairwise correlation of simple returns across common observation times.
use super::{Result, contracts, invalid};
use crate::internal::{
    backend::IbkrBackend,
    domain::{ErrorCode, GatewayError, HistoricalBar, HistoricalBarsRequest},
    mcp::schemas::object_schema,
};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use time::OffsetDateTime;

// Subset of the IBKR Web API "Historical Market Data" step-size table.
// A period must also allow at least three closing observations.
const STEP_SIZES: &[(&str, &[&str])] = &[
    ("1d", &["1min", "5min", "15min", "30min", "1h"]),
    ("1w", &["15min", "30min", "1h", "1d"]),
    ("1m", &["1h", "1d"]),
    ("3m", &["1d"]),
    ("6m", &["1d"]),
    ("1y", &["1d"]),
];

pub(super) fn schema(contract: Value) -> Value {
    let mut input = object_schema(&["contract_ids", "duration", "bar_size"]);
    input["properties"]["contract_ids"] = json!({
        "type":"array","minItems":2,"maxItems":2,"uniqueItems":true,"items":contract
    });
    let mut durations = Vec::new();
    let mut bars = Vec::new();
    let mut conditions = Vec::new();
    let mut hints = Vec::new();
    for &(duration, sizes) in STEP_SIZES {
        durations.push(duration);
        for &size in sizes {
            if !bars.contains(&size) {
                bars.push(size);
            }
        }
        conditions.push(json!({
            "if":{"properties":{"duration":{"const":duration}}},
            "then":{"properties":{"bar_size":{"enum":sizes}}}
        }));
        hints.push(format!("For {duration} use {}", sizes.join(", ")));
    }
    input["properties"]["duration"] = json!({"type":"string","enum":durations});
    input["properties"]["bar_size"] = json!({
        "type":"string","enum":bars,"description":hints.join(". ")
    });
    input["allOf"] = Value::Array(conditions);
    input
}

fn interval(args: &Value) -> Result<(&str, &str)> {
    let duration = args["duration"].as_str().unwrap_or_default();
    let size = args["bar_size"].as_str().unwrap_or_default();
    if STEP_SIZES
        .iter()
        .any(|&(period, sizes)| period == duration && sizes.contains(&size))
    {
        return Ok((duration, size));
    }
    Err(GatewayError::new(
        ErrorCode::InputInvalidTimeRange,
        "Unsupported duration and bar_size combination for correlation",
        false,
        Some("Choose a pair from tools/list, for example duration 1m and bar_size 1d.".into()),
    ))
}

pub(super) async fn execute(backend: &dyn IbkrBackend, args: &Value) -> Result<Value> {
    let (ids, _) = contracts(args, "contract_ids")?;
    let [left, right] = ids.as_slice() else {
        return Err(invalid(
            "Correlation requires exactly two distinct contract IDs",
        ));
    };
    let (duration, bar_size) = interval(args)?;
    let request = |contract_id| HistoricalBarsRequest {
        contract_id,
        duration: duration.into(),
        bar_size: bar_size.into(),
        outside_regular_trading_hours: false,
    };
    let a = request(left.clone());
    let b = request(right.clone());
    let (a, b) = tokio::try_join!(backend.historical_bars(&a), backend.historical_bars(&b))?;
    let (correlation, aligned) = calculate(&a, &b)?;
    Ok(json!({
        "contract_ids":ids, "duration":duration,"bar_size":bar_size,
        "method":"pearson_simple_returns","aligned_bars":aligned,
        "return_pairs":aligned-1, "correlation":correlation,
        "bars_received":[a.len(),b.len()],
        "currencies":[a[0].currency,b[0].currency],
    }))
}

fn unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::HistoricalBarsUnavailable,
        "Correlation requires at least three shared timestamps and nonconstant returns for both contracts",
        false,
        Some("Check historical bars and choose a different duration or bar_size.".into()),
    )
}

fn closes(bars: &[HistoricalBar]) -> Result<BTreeMap<OffsetDateTime, Decimal>> {
    if !(3..=1000).contains(&bars.len()) {
        return Err(unavailable());
    }
    let mut prices = BTreeMap::new();
    for bar in bars {
        if bar.close.amount <= Decimal::ZERO
            || bar.close.currency != bar.currency
            || bar.currency != bars[0].currency
            || prices.insert(bar.timestamp, bar.close.amount).is_some()
        {
            return Err(unavailable());
        }
    }
    Ok(prices)
}

fn simple_return(previous: Decimal, current: Decimal) -> Result<f64> {
    current
        .checked_sub(previous)
        .and_then(|d| d.checked_div(previous))
        .and_then(|r| r.to_f64())
        .ok_or_else(unavailable)
}

pub(super) fn calculate(a: &[HistoricalBar], b: &[HistoricalBar]) -> Result<(f64, usize)> {
    let b = closes(b)?;
    // Align prices first. Both returns must span precisely the same interval, even across gaps.
    let common: Vec<_> = closes(a)?
        .into_iter()
        .filter_map(|(t, x)| b.get(&t).map(|&y| (x, y)))
        .collect();
    if common.len() < 3 {
        return Err(unavailable());
    }
    let (mut mean_x, mut mean_y) = (0., 0.);
    let (mut sum_xx, mut sum_yy, mut sum_xy) = (0., 0., 0.);
    for (index, pair) in common.windows(2).enumerate() {
        let x = simple_return(pair[0].0, pair[1].0)?;
        let y = simple_return(pair[0].1, pair[1].1)?;
        // Online centered sums avoid subtracting two nearly equal sums of squares.
        let dx = x - mean_x;
        let dy = y - mean_y;
        let count = (index + 1) as f64;
        mean_x += dx / count;
        mean_y += dy / count;
        sum_xx += dx * (x - mean_x);
        sum_yy += dy * (y - mean_y);
        sum_xy += dx * (y - mean_y);
    }
    if sum_xx <= 0. || sum_yy <= 0. {
        return Err(unavailable());
    }
    let r = sum_xy / (sum_xx.sqrt() * sum_yy.sqrt());
    if !r.is_finite() {
        return Err(unavailable());
    }
    Ok((r.clamp(-1., 1.), common.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::backend::{FakeBackend, FakeFixtureStore};

    #[test]
    fn schema_and_execution_enforce_the_same_step_sizes()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let validator = jsonschema::validator_for(&schema(json!({"type":"string"})))?;
        for duration in ["1d", "1w", "1m", "3m", "6m", "1y", "other"] {
            for bar in ["1min", "5min", "15min", "30min", "1h", "1d", "other"] {
                let expected = matches!(
                    (duration, bar),
                    ("1d", "1min" | "5min" | "15min" | "30min" | "1h")
                        | ("1w", "15min" | "30min" | "1h" | "1d")
                        | ("1m", "1h" | "1d")
                        | ("3m" | "6m" | "1y", "1d")
                );
                let args = json!({"contract_ids":["1","2"],"duration":duration,"bar_size":bar});
                assert_eq!(validator.is_valid(&args), expected, "{duration}/{bar}");
                assert_eq!(interval(&args).is_ok(), expected, "{duration}/{bar}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_intervals_fail_before_history_lookup() {
        // A history lookup against this empty fixture store would return a broker error.
        let backend = FakeBackend::new(FakeFixtureStore::new("missing-correlation-fixtures"));
        for (duration, bar) in [
            ("1d", "1d"),
            ("1w", "5min"),
            ("1m", "30min"),
            ("1y", "1min"),
        ] {
            let args = json!({"contract_ids":["1","2"],"duration":duration,"bar_size":bar});
            assert_eq!(
                execute(&backend, &args).await.err().map(|e| e.code),
                Some(ErrorCode::InputInvalidTimeRange)
            );
        }
    }
}
