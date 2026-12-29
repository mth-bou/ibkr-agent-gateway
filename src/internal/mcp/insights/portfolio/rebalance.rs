//! Compare target and current gross weights. Deltas are percentage points only.
use super::{
    BTreeMap, Book, Decimal, Result, Value, contract, contract_schema, gross, invalid, json,
    object_schema, overflow, percentage, weight,
};
use std::collections::BTreeSet;

const MAX_TARGETS: usize = 100;
type Targets = BTreeMap<String, BTreeMap<String, Decimal>>;

pub(super) fn schema() -> Value {
    let mut target = object_schema(&["contract_id", "currency", "target_pct"]);
    target["properties"]["contract_id"] = contract_schema();
    target["properties"]["target_pct"] = json!({
        "type":"string","pattern":r"^(?:100(?:\.0{1,4})?|[0-9]{1,2}(?:\.[0-9]{1,4})?)$"
    });
    let mut input = object_schema(&["account_id", "targets"]);
    input["properties"]["targets"] = json!({
        "type":"array","minItems":1,"maxItems":MAX_TARGETS,"items":target,
        "description":"Gross weights must total 100 percent per selected currency. Omitted positions in those currencies have zero target weight."
    });
    input
}

pub(super) fn targets(input: &Value) -> Result<Targets> {
    let rows = input
        .as_array()
        .filter(|v| (1..=MAX_TARGETS).contains(&v.len()))
        .ok_or_else(|| invalid("Supply between 1 and 100 target weights"))?;
    let mut targets = Targets::new();
    let mut seen = BTreeSet::new();
    for row in rows {
        let id = contract(&row["contract_id"])
            .ok_or_else(|| invalid("Supply a valid contract ID for every target"))?;
        if !seen.insert(id.clone()) {
            return Err(invalid("Use one target per contract"));
        }
        let currency = row["currency"]
            .as_str()
            .ok_or_else(|| invalid("Supply a currency for every target"))?;
        let amount = percentage(&row["target_pct"], Decimal::ZERO)?;
        targets
            .entry(currency.to_owned())
            .or_default()
            .insert(id, amount);
    }
    for bucket in targets.values() {
        // At most 100 terms, each bounded to four decimal places and [0, 100].
        if bucket.values().sum::<Decimal>() != Decimal::ONE_HUNDRED {
            return Err(invalid(
                "Target weights must sum to 100 percent in each selected currency",
            ));
        }
    }
    Ok(targets)
}

pub(super) fn compare(book: &Book, targets: &Targets) -> Result<Value> {
    let mut currencies = Vec::new();
    for (currency, bucket) in targets {
        let holdings = book
            .get(currency)
            .ok_or_else(|| invalid("Target currency has no current holdings"))?;
        let total = gross(holdings)?;
        if total.is_zero() {
            return Err(invalid(
                "Cannot compare weights for a currency with zero gross value",
            ));
        }
        let ids = holdings
            .keys()
            .chain(bucket.keys())
            .collect::<BTreeSet<_>>();
        let mut lines = Vec::new();
        for id in ids {
            let current = holdings.get(id);
            if current.is_none() && book.values().any(|rows| rows.contains_key(id)) {
                return Err(invalid("Use the existing currency of the target contract"));
            }
            let value = current.map_or(Decimal::ZERO, |h| h.value);
            let actual = weight(value, total).ok_or_else(overflow)?;
            let target = bucket.get(id).copied().unwrap_or_default();
            lines.push(
                json!({"contract_id":id,"current_pct":actual,"target_pct":target,
                "delta_percentage_points":(target-actual).normalize()}),
            );
        }
        currencies.push(json!({"currency":currency,"positions":lines}));
    }
    Ok(json!({
        "simulation":true,"currencies":currencies,
        "basis":"target minus current gross weight per selected currency, excluding cash",
        "freshness":"unverified"
    }))
}
