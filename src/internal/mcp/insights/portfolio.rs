//! Position-only analytics. No cash, FX conversion, order generation or assumed returns.
mod changes;
mod rebalance;

use crate::internal::{
    backend::IbkrBackend,
    cpapi::mapper::wire_id,
    domain::{AccountId, CurrencyCode, ErrorCode, GatewayError},
    mcp::schemas::{object_schema, object_schema_with_optional},
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_POSITIONS: usize = 500;
const EXPOSURE: &str = "ibkr_portfolio_exposure";
const STRESS: &str = "ibkr_portfolio_stress_test";
const REBALANCE: &str = "ibkr_portfolio_rebalance";
const CHANGES: &str = "ibkr_portfolio_changes";
type Result<T> = std::result::Result<T, GatewayError>;
type Holdings = BTreeMap<String, Holding>; // contract id -> holding
type Book = BTreeMap<String, Holdings>; // currency -> holdings

pub(crate) fn schema(name: &str) -> Value {
    match name {
        EXPOSURE => {
            let mut input = object_schema_with_optional(&["account_id"], &["alert_above_pct"]);
            input["properties"]["alert_above_pct"] = percentage_schema();
            input["properties"]["alert_above_pct"]["description"] = json!(
                "Flag each position whose gross weight within its currency exceeds this percentage. Evaluated on this call only."
            );
            input
        }
        CHANGES => changes::schema(),
        REBALANCE => rebalance::schema(),
        STRESS => {
            let mut input = object_schema_with_optional(
                &["account_id", "shock_pct"],
                &["contract_id", "currency"],
            );
            input["properties"]["contract_id"] = contract_schema();
            input["properties"]["shock_pct"] = json!({
                "type":"string","pattern":r"^[+-]?(?:100(?:\.0{1,4})?|[0-9]{1,2}(?:\.[0-9]{1,4})?)$",
                "description":"Uniform change to signed market values, -100 to 100 percent. Optional contract and currency filters apply together."
            });
            input
        }
        _ => Value::Bool(false),
    }
}

pub(crate) async fn execute(
    backend: &dyn IbkrBackend,
    name: &str,
    account: &AccountId,
    args: &Value,
) -> Result<Value> {
    match name {
        EXPOSURE => {
            let threshold = args
                .get("alert_above_pct")
                .map(|value| percentage(value, Decimal::ZERO))
                .transpose()?;
            exposure(account, &positions(backend, account).await?, threshold)
        }
        CHANGES => {
            let previous = changes::previous(&args["previous"], account)?;
            changes::compare(&previous, &positions(backend, account).await?)
        }
        REBALANCE => {
            let targets = rebalance::targets(&args["targets"])?;
            rebalance::compare(&positions(backend, account).await?, &targets)
        }
        STRESS => {
            let shock = percentage(&args["shock_pct"], -Decimal::ONE_HUNDRED)?;
            stress(&positions(backend, account).await?, shock, args)
        }
        _ => Err(invalid("Unknown portfolio analysis")),
    }
}

fn contract_schema() -> Value {
    json!({"type":"string","pattern":"^[1-9][0-9]{0,18}$"})
}

fn percentage_schema() -> Value {
    json!({"type":"string","pattern":r"^(?:100(?:\.0{1,4})?|[0-9]{1,2}(?:\.[0-9]{1,4})?)$"})
}

fn percentage(value: &Value, minimum: Decimal) -> Result<Decimal> {
    value.as_str().and_then(|v| Decimal::from_str_exact(v).ok())
        .filter(|pct| pct.scale() <= 4 && *pct >= minimum && *pct <= Decimal::ONE_HUNDRED)
        .ok_or_else(|| invalid("Supply a percentage string within the allowed range with at most four decimal places"))
}

fn stress(book: &Book, shock: Decimal, args: &Value) -> Result<Value> {
    let contract = args["contract_id"].as_str();
    let currency = args["currency"].as_str();
    let factor = shock
        .checked_div(Decimal::ONE_HUNDRED)
        .ok_or_else(overflow)?;
    let mut currencies = Vec::new();
    for (code, holdings) in book {
        if currency.is_some_and(|c| c != code) {
            continue;
        }
        let mut lines = Vec::new();
        let mut impact = Decimal::ZERO;
        for (id, h) in holdings {
            if contract.is_some_and(|c| c != id) {
                continue;
            }
            let change = h.value.checked_mul(factor).ok_or_else(overflow)?;
            let after = h.value.checked_add(change).ok_or_else(overflow)?;
            impact = impact.checked_add(change).ok_or_else(overflow)?;
            lines.push(json!({"contract_id":id,"market_value":h.value,"change":change.normalize(),"shocked_market_value":after.normalize()}));
        }
        if !lines.is_empty() {
            currencies.push(json!({"currency":code,"change":impact.normalize(),"positions":lines}));
        }
    }
    if currencies.is_empty() {
        return Err(invalid("No positions match the stress scenario"));
    }
    Ok(json!({
        "simulation":true,"shock_pct":shock,"currencies":currencies,
        "basis":"linear change in selected position values, excluding cash, FX, margin and derivative repricing",
        "freshness":"unverified"
    }))
}

fn invalid(message: &'static str) -> GatewayError {
    GatewayError::new(ErrorCode::ConfigInvalid, message, false, None)
}

fn incomplete() -> GatewayError {
    GatewayError::new(
        ErrorCode::MarketDataIncomplete,
        "Expected at most 500 distinct positions for one account with contract, quantity, market value and currency",
        false,
        Some("Check the position data before calculating portfolio metrics".into()),
    )
}

fn overflow() -> GatewayError {
    GatewayError::new(
        ErrorCode::MarketDataIncomplete,
        "Portfolio calculation exceeds decimal limits",
        false,
        None,
    )
}

#[derive(Debug)]
struct Holding {
    quantity: Decimal,
    value: Decimal,
    symbol: Option<String>,
    asset_class: String,
    sector: String,
    country: String,
}

fn label(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 80 && !s.chars().any(char::is_control))
        .map(str::to_owned)
}

fn contract(value: &Value) -> Option<String> {
    wire_id(value).filter(|id| {
        id.len() <= 19 && !id.starts_with('0') && id.bytes().all(|c| c.is_ascii_digit())
    })
}

fn decimal(value: &Value) -> Option<Decimal> {
    match value {
        Value::Number(number) => Decimal::from_str_exact(&number.to_string()).ok(),
        Value::String(number) => Decimal::from_str_exact(number).ok(),
        _ => None,
    }
}

async fn positions(backend: &dyn IbkrBackend, account: &AccountId) -> Result<Book> {
    parse(&backend.positions(account).await?, account)
}

/// Normalize the fixture and CPAPI /portfolio/{accountId}/positions/{pageId} shapes.
/// Reject duplicate contracts within a currency instead of hiding partial page overlap.
fn parse(rows: &[Value], account: &AccountId) -> Result<Book> {
    if rows.len() > MAX_POSITIONS {
        return Err(incomplete());
    }
    let mut book = Book::new();
    for row in rows {
        if ["acctId", "accountId", "account_id"]
            .iter()
            .filter_map(|field| row.get(field))
            .any(|id| id.as_str() != Some(account.as_str()))
        {
            return Err(incomplete());
        }
        let field = |name: &str, alias: &str| row.get(name).unwrap_or(&row[alias]);
        let id = contract(field("conid", "contract_id")).ok_or_else(incomplete)?;
        let currency = row["currency"]
            .as_str()
            .and_then(CurrencyCode::new)
            .ok_or_else(incomplete)?;
        let holding = Holding {
            quantity: decimal(field("position", "quantity")).ok_or_else(incomplete)?,
            value: decimal(field("mktValue", "market_value")).ok_or_else(incomplete)?,
            symbol: label(field("ticker", "symbol")),
            asset_class: label(field("assetClass", "asset_class"))
                .unwrap_or_else(|| "unknown".into()),
            sector: label(&row["sector"]).unwrap_or_else(|| "unknown".into()),
            country: label(field("countryCode", "country_code"))
                .unwrap_or_else(|| "unknown".into()),
        };
        let bucket = book.entry(currency.as_str().to_owned()).or_default();
        if bucket.insert(id, holding).is_some() {
            return Err(incomplete());
        }
    }
    Ok(book)
}

fn gross(holdings: &Holdings) -> Result<Decimal> {
    holdings.values().try_fold(Decimal::ZERO, |sum, h| {
        sum.checked_add(h.value.abs()).ok_or_else(overflow)
    })
}

fn weight(value: Decimal, total: Decimal) -> Option<Decimal> {
    value
        .abs()
        .checked_div(total)?
        .checked_mul(Decimal::ONE_HUNDRED)
}

fn displayed_pct(value: Decimal) -> Decimal {
    value.round_dp(6).normalize()
}

fn exposure(account: &AccountId, book: &Book, threshold: Option<Decimal>) -> Result<Value> {
    let mut snapshot = Vec::new();
    let mut currencies = Vec::new();
    for (currency, holdings) in book {
        let total = gross(holdings)?;
        let mut net = Decimal::ZERO;
        let mut lines = Vec::new();
        let mut groups = [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
        for (id, h) in holdings {
            net = net.checked_add(h.value).ok_or_else(overflow)?;
            for (bucket, key) in groups
                .iter_mut()
                .zip([&h.asset_class, &h.sector, &h.country])
            {
                let sum = bucket.entry(key).or_insert(Decimal::ZERO);
                *sum = sum.checked_add(h.value.abs()).ok_or_else(overflow)?;
            }
            let pct = weight(h.value, total);
            let above = pct.zip(threshold).map(|(value, limit)| value > limit);
            lines.push(
                json!({"contract_id":id,"symbol":h.symbol,"market_value":h.value,
                "gross_weight_pct":pct.map(displayed_pct),"above_threshold":above}),
            );
            snapshot.push(json!({"contract_id":id,"currency":currency,"quantity":h.quantity,"market_value":h.value}));
        }
        let [classes, sectors, countries] = groups.map(|group| {
            group
                .into_iter()
                .map(|(name, amount)| {
                    json!({"name":name,"gross_market_value":amount,
                    "gross_weight_pct":weight(amount,total).map(displayed_pct)})
                })
                .collect::<Vec<_>>()
        });
        currencies.push(json!({"currency":currency,"gross_market_value":total,"net_market_value":net,
            "positions":lines,"by_asset_class":classes,"by_sector":sectors,"by_trading_country":countries}));
    }
    Ok(json!({
        "basis":"absolute position market values within each currency, excluding cash",
        "freshness":"unverified", "currencies":currencies, "alert_above_pct":threshold,
        "snapshot":{"account_id":account,"positions":snapshot}
    }))
}

#[cfg(test)]
mod tests;
