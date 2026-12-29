//! Position-only analytics. No cash, FX conversion, order generation or assumed returns.
use crate::internal::{
    backend::IbkrBackend,
    cpapi::mapper::wire_id,
    domain::{AccountId, CurrencyCode, ErrorCode, GatewayError},
    mcp::schemas::object_schema,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_POSITIONS: usize = 500;
const EXPOSURE: &str = "ibkr_portfolio_exposure";
type Result<T> = std::result::Result<T, GatewayError>;
type Holdings = BTreeMap<String, Holding>; // contract id -> holding
type Book = BTreeMap<String, Holdings>; // currency -> holdings

pub(crate) fn schema(name: &str) -> Value {
    match name {
        EXPOSURE => object_schema(&["account_id"]),
        _ => Value::Bool(false),
    }
}

pub(crate) async fn execute(
    backend: &dyn IbkrBackend,
    name: &str,
    account: &AccountId,
    _args: &Value,
) -> Result<Value> {
    match name {
        EXPOSURE => exposure(account, &positions(backend, account).await?),
        _ => Err(invalid("Unknown portfolio analysis")),
    }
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
        .map(|w| w.round_dp(6).normalize())
}

fn exposure(account: &AccountId, book: &Book) -> Result<Value> {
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
            lines.push(
                json!({"contract_id":id,"symbol":h.symbol,"market_value":h.value,
                "gross_weight_pct":weight(h.value,total)}),
            );
            snapshot.push(json!({"contract_id":id,"currency":currency,"quantity":h.quantity,"market_value":h.value}));
        }
        let [classes, sectors, countries] = groups.map(|group| {
            group.into_iter().map(|(name,amount)| {
            json!({"name":name,"gross_market_value":amount,"gross_weight_pct":weight(amount,total)})
        }).collect::<Vec<_>>()
        });
        currencies.push(json!({"currency":currency,"gross_market_value":total,"net_market_value":net,
            "positions":lines,"by_asset_class":classes,"by_sector":sectors,"by_trading_country":countries}));
    }
    Ok(json!({
        "basis":"absolute position market values within each currency, excluding cash",
        "freshness":"unverified", "currencies":currencies,
        "snapshot":{"account_id":account,"positions":snapshot}
    }))
}

#[cfg(test)]
mod tests;
