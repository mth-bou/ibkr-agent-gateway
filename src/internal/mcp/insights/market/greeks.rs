//! Sensitivities of a caller-supplied basket. No account lookup or currency conversion.
use super::{PARALLEL_READS, Result, contracts, decimal, incomplete, invalid};
use crate::internal::{
    backend::{IbkrBackend, apply_market_data_policy},
    cpapi::ClientPortalClient,
    domain::{ContractId, CurrencyCode, MarketDataPolicy, MarketDataStatus, OptionGreeks},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

fn checked_status(
    quote: &OptionGreeks,
    policy: &MarketDataPolicy,
    now: OffsetDateTime,
) -> Result<MarketDataStatus> {
    apply_market_data_policy(policy, quote.data_status)?;
    if quote.timestamp > now {
        return Err(incomplete());
    }
    let age = u64::try_from((now - quote.timestamp).whole_seconds()).map_err(|_| incomplete())?;
    if age > policy.max_snapshot_age_seconds {
        apply_market_data_policy(policy, MarketDataStatus::Stale)?;
        return Ok(MarketDataStatus::Stale);
    }
    Ok(quote.data_status)
}

struct Position {
    quantity: Decimal,
    multiplier: Decimal,
    units: Decimal,
}

// Delta and gamma are sensitivities to one underlying. Equal currencies alone
// cannot make changes in the prices of different underlyings interchangeable.
fn common_underlying(quotes: &[OptionGreeks]) -> Result<&ContractId> {
    let underlying = quotes
        .first()
        .and_then(|quote| quote.underlying_contract_id.as_ref())
        .ok_or_else(incomplete)?;
    for quote in quotes {
        let id = quote
            .underlying_contract_id
            .as_ref()
            .ok_or_else(incomplete)?;
        if id == &quote.contract_id || !ClientPortalClient::valid_conid(id.as_str()) {
            return Err(incomplete());
        }
        if id != underlying {
            return Err(invalid(
                "Group options by underlying contract before aggregating sensitivities",
            ));
        }
    }
    Ok(underlying)
}

impl Position {
    fn parse(item: &Value, currency: &CurrencyCode) -> Result<Self> {
        if item["currency"].as_str() != Some(currency.as_str()) {
            return Err(invalid("Use one uppercase currency for every option"));
        }
        let quantity = decimal(
            &item["quantity"],
            "Specify quantity as a signed decimal string",
        )?;
        let multiplier = decimal(
            &item["multiplier"],
            "Specify multiplier as a decimal string",
        )?;
        if quantity.is_zero() || multiplier <= Decimal::ZERO {
            return Err(invalid(
                "Provide a nonzero quantity and a positive multiplier",
            ));
        }
        let units = quantity
            .checked_mul(multiplier)
            .filter(|n| !n.is_zero())
            .ok_or_else(|| invalid("Quantity times multiplier exceeds decimal precision"))?;
        Ok(Self {
            quantity,
            multiplier,
            units,
        })
    }
}

pub(super) async fn execute(backend: &dyn IbkrBackend, args: &Value) -> Result<Value> {
    let (ids, items) = contracts(args, "positions")?;
    let currency = items[0]["currency"]
        .as_str()
        .and_then(CurrencyCode::new)
        .ok_or_else(|| invalid("Specify a three-letter currency"))?;
    let weights = items
        .iter()
        .map(|item| Position::parse(item, &currency))
        .collect::<Result<Vec<_>>>()?;
    let portal = backend.portal_client();
    let quotes = if let Some(client) = portal {
        client
            .grouped_option_greeks(&ids)
            .await?
            .into_iter()
            .zip(&weights)
            .map(|((quote, actual_currency, actual_multiplier), position)| {
                if currency != actual_currency || position.multiplier != actual_multiplier {
                    return Err(invalid(
                        "Check option currency and multiplier against contract details",
                    ));
                }
                Ok(quote)
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        stream::iter(&ids)
            .map(|id| backend.option_greeks(id))
            .buffered(PARALLEL_READS)
            .try_collect::<Vec<_>>()
            .await?
    };
    let underlying = common_underlying(&quotes)?.clone();
    let policy = backend.market_policy().copied().unwrap_or_default();
    let now = OffsetDateTime::now_utc();
    let mut totals = [Decimal::ZERO; 4];
    let mut positions = Vec::with_capacity(ids.len());
    for ((id, quote), position) in ids.into_iter().zip(quotes).zip(weights) {
        if id != quote.contract_id {
            return Err(incomplete());
        }
        let status = checked_status(&quote, &policy, now)?;
        let mut scaled = [Decimal::ZERO; 4];
        for (index, value) in [quote.delta, quote.gamma, quote.theta, quote.vega]
            .into_iter()
            .enumerate()
        {
            scaled[index] = value
                .and_then(|n| {
                    n.checked_mul(position.units)
                        .filter(|v| n.is_zero() || !v.is_zero())
                })
                .ok_or_else(incomplete)?;
            totals[index] = totals[index]
                .checked_add(scaled[index])
                .ok_or_else(incomplete)?;
        }
        positions.push(json!({
            "contract_id":id,"quantity":position.quantity,"multiplier":position.multiplier,
            "data_status":status,"timestamp":quote.timestamp.format(&Rfc3339).map_err(|_|incomplete())?,
            "sensitivities":sensitivities(scaled)
        }));
    }
    Ok(json!({
        "positions":positions, "underlying_contract_id":underlying, "currency":currency, "totals":sensitivities(totals),
        "metadata_source":if portal.is_some() {"broker_checked"} else {"caller"},
    }))
}

fn sensitivities([delta, gamma, theta, vega]: [Decimal; 4]) -> Value {
    json!({"delta":delta,"gamma":gamma,"theta":theta,"vega":vega})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitivities_require_a_known_common_underlying()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let call: OptionGreeks = serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/cpapi/option_greeks.json"
        ))?;
        let mut put: OptionGreeks = serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/cpapi/option_greeks_put.json"
        ))?;
        for id in [
            None,
            Some("0"),
            Some("unknown"),
            Some("700002"),
            Some("8314"),
        ] {
            put.underlying_contract_id = id.map(ContractId::from_static);
            assert!(common_underlying(&[call.clone(), put.clone()]).is_err());
        }
        Ok(())
    }
}
