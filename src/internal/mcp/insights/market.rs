//! Bounded, read-only market observations and derived metrics.
mod correlation;
mod greeks;

use crate::internal::{
    backend::{IbkrBackend, market_data_policy::apply_snapshot_policy},
    cpapi::ClientPortalClient,
    domain::{AssetClass, BrokerBackendKind, ContractId, ErrorCode, GatewayError, MarketSnapshot},
    mcp::schemas::{object_schema, object_schema_with_optional},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::HashSet;
use time::OffsetDateTime;

const SNAPSHOTS: &str = "ibkr_market_snapshots";
const DETAILS: &str = "ibkr_instrument_details";
const WATCHLIST: &str = "ibkr_watchlist";
const CORRELATION: &str = "ibkr_market_correlation";
const GREEKS: &str = "ibkr_portfolio_greeks";
const MAX_CONTRACTS: usize = ClientPortalClient::MAX_SNAPSHOT_CONTRACTS;
const PARALLEL_READS: usize = 4;
type Result<T> = std::result::Result<T, GatewayError>;

pub(crate) fn schema(name: &str) -> Value {
    let contract = json!({"type":"string","pattern":"^[1-9][0-9]{0,17}$"});
    let decimal = json!({"type":"string","maxLength":28,"pattern":r"^[0-9]+(\.[0-9]+)?$"});
    let collection = |key: &str, item: Value| {
        let mut input = object_schema(&[key]);
        input["properties"][key] = json!({
            "type":"array","minItems":1,"maxItems":MAX_CONTRACTS,
            "uniqueItems":true,"items":item,
            "description":"Use a distinct contract ID for each item."
        });
        input
    };
    match name {
        SNAPSHOTS => collection("contract_ids", contract),
        DETAILS => {
            let mut input = object_schema(&["contract_id"]);
            input["properties"]["contract_id"] = contract;
            input
        }
        WATCHLIST => {
            let mut item = object_schema_with_optional(&["contract_id"], &["above", "below"]);
            item["properties"]["contract_id"] = contract;
            for key in ["above", "below"] {
                item["properties"][key] = decimal.clone();
                item["properties"][key]["description"] = json!(
                    "Positive price in contract currency, compared strictly against last at call time."
                );
            }
            collection("items", item)
        }
        CORRELATION => correlation::schema(contract),
        GREEKS => {
            let mut item = object_schema(&["contract_id", "quantity", "multiplier", "currency"]);
            item["properties"]["contract_id"] = contract;
            item["properties"]["quantity"] = json!({
                "type":"string","maxLength":28,"pattern":r"^[+-]?[0-9]+(\.[0-9]+)?$",
                "description":"Nonzero signed option quantity. Use a negative quantity for shorts."
            });
            item["properties"]["multiplier"] = decimal;
            item["properties"]["multiplier"]["description"] =
                json!("Positive contract multiplier.");
            collection("positions", item)
        }
        _ => Value::Bool(false),
    }
}

pub(crate) async fn execute(backend: &dyn IbkrBackend, name: &str, args: &Value) -> Result<Value> {
    match name {
        SNAPSHOTS => {
            let (ids, _) = contracts(args, "contract_ids")?;
            Ok(json!({"snapshots":snapshots(backend, &ids).await?}))
        }
        DETAILS => instrument_details(backend, contract_id(&args["contract_id"])?).await,
        WATCHLIST => watchlist(backend, args).await,
        CORRELATION => correlation::execute(backend, args).await,
        GREEKS => greeks::execute(backend, args).await,
        _ => Err(invalid("Unknown market tool")),
    }
}

fn invalid(message: &'static str) -> GatewayError {
    GatewayError::new(ErrorCode::InputInvalidContract, message, false, None)
}

fn incomplete() -> GatewayError {
    GatewayError::new(
        ErrorCode::MarketDataIncomplete,
        "Missing or inconsistent market data",
        false,
        Some("Check contract IDs and market data permissions, then refresh quotes.".into()),
    )
}

fn contract_id(value: &Value) -> Result<ContractId> {
    value
        .as_str()
        .filter(|s| ClientPortalClient::valid_conid(s))
        .and_then(ContractId::new)
        .ok_or_else(|| invalid("Provide a positive numeric contract ID of at most 18 digits"))
}

fn contracts<'a>(args: &'a Value, key: &str) -> Result<(Vec<ContractId>, &'a [Value])> {
    let items = args[key]
        .as_array()
        .filter(|items| (1..=MAX_CONTRACTS).contains(&items.len()))
        .ok_or_else(|| invalid("Provide between 1 and 20 contracts"))?;
    let mut seen = HashSet::new();
    let ids = items
        .iter()
        .map(|item| {
            let id = contract_id(if key == "contract_ids" {
                item
            } else {
                &item["contract_id"]
            })?;
            if !seen.insert(id.clone()) {
                return Err(invalid("Use each contract ID only once"));
            }
            Ok(id)
        })
        .collect::<Result<_>>()?;
    Ok((ids, items))
}

fn decimal(value: &Value, message: &'static str) -> Result<Decimal> {
    value
        .as_str()
        .filter(|s| s.len() <= 28)
        .and_then(|s| Decimal::from_str_exact(s).ok())
        .ok_or_else(|| invalid(message))
}

async fn instrument_details(backend: &dyn IbkrBackend, id: ContractId) -> Result<Value> {
    if let Some(client) = backend.portal_client() {
        return client.instrument_details(&id).await;
    }
    if backend.kind() != BrokerBackendKind::Fake {
        return Err(GatewayError::new(
            ErrorCode::BrokerCapabilityUnavailable,
            "Instrument details require a direct Client Portal connection or a demo fixture",
            false,
            None,
        ));
    }
    let candidate = backend.resolve_contract(id.as_str()).await?;
    if candidate.contract_id != id {
        return Err(invalid("No fixture for this contract ID"));
    }
    let kind = match candidate.asset_class {
        AssetClass::Stock => "STK",
        AssetClass::Etf => "ETF",
    };
    Ok(
        json!({"contract_id":id,"currency":candidate.currency,"symbol":candidate.symbol,
        "instrument_type":kind,"exchange":candidate.exchange,"company_name":candidate.description}),
    )
}

async fn snapshots(backend: &dyn IbkrBackend, ids: &[ContractId]) -> Result<Vec<MarketSnapshot>> {
    let portal = backend.portal_client();
    let mut quotes = if let Some(client) = portal {
        client.grouped_market_quotes(ids).await?
    } else {
        stream::iter(ids)
            .map(|id| backend.market_snapshot(id))
            .buffered(PARALLEL_READS)
            .try_collect::<Vec<_>>()
            .await?
    };
    let now = OffsetDateTime::now_utc();
    let policy = backend.market_policy().copied().unwrap_or_default();
    for (id, quote) in ids.iter().zip(&mut quotes) {
        if id != &quote.contract_id
            || [&quote.last, &quote.bid, &quote.ask]
                .into_iter()
                .flatten()
                .any(|money| money.currency != quote.currency)
        {
            return Err(incomplete());
        }
        // Only the ordinary PolicyBackend::market_snapshot path has already applied this policy.
        if portal.is_some() || backend.market_policy().is_none() {
            apply_snapshot_policy(&policy, quote, now)?;
        }
    }
    Ok(quotes)
}

async fn watchlist(backend: &dyn IbkrBackend, args: &Value) -> Result<Value> {
    let (ids, items) = contracts(args, "items")?;
    let thresholds = items
        .iter()
        .map(|item| {
            let threshold = |key: &str| {
                item.get(key)
                    .map(|v| decimal(v, "Use decimal strings for above and below"))
                    .transpose()
            };
            let above = threshold("above")?;
            let below = threshold("below")?;
            if [above, below]
                .into_iter()
                .flatten()
                .any(|price| price <= Decimal::ZERO)
                || above.zip(below).is_some_and(|(hi, lo)| hi <= lo)
            {
                return Err(invalid(
                    "Use positive prices with below strictly less than above",
                ));
            }
            Ok((above, below))
        })
        .collect::<Result<Vec<_>>>()?;
    let items: Vec<_> = snapshots(backend, &ids)
        .await?
        .into_iter()
        .zip(thresholds)
        .map(|(quote, (above, below))| {
            let triggered = quote.last.as_ref().map(|last| {
                let mut hits = Vec::new();
                if above.is_some_and(|hi| last.amount > hi) {
                    hits.push("above");
                }
                if below.is_some_and(|lo| last.amount < lo) {
                    hits.push("below");
                }
                hits
            });
            // A missing last trade cannot be interpreted as a negative threshold result.
            json!({"snapshot":quote,"above":above,"below":below,"triggered":triggered})
        })
        .collect();
    Ok(json!({"items":items, "evaluation":"on_demand"}))
}

#[cfg(test)]
mod tests;
