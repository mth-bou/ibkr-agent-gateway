//! Compare two complete sets of holdings. The caller supplies the baseline explicitly.
use super::{
    AccountId, Book, MAX_POSITIONS, Result, Value, contract_schema, invalid, json, object_schema,
    overflow, parse,
};
use std::collections::BTreeSet;

pub(super) fn schema() -> Value {
    let mut row = object_schema(&["contract_id", "currency", "quantity", "market_value"]);
    row["properties"]["contract_id"] = contract_schema();
    for field in ["quantity", "market_value"] {
        row["properties"][field] =
            json!({"type":"string","maxLength":32,"pattern":r"^-?[0-9]+(?:\.[0-9]+)?$"});
    }
    let mut previous = object_schema(&["account_id", "positions"]);
    previous["description"] = json!(
        "Complete snapshot from ibkr_portfolio_exposure for the same account. Missing holdings count as zero."
    );
    previous["properties"]["positions"] =
        json!({"type":"array","maxItems":MAX_POSITIONS,"items":row});
    let mut input = object_schema(&["account_id", "previous"]);
    input["properties"]["previous"] = previous;
    input
}

pub(super) fn previous(snapshot: &Value, account: &AccountId) -> Result<Book> {
    let error = || {
        invalid(
            "Supply a complete previous snapshot for the same account from ibkr_portfolio_exposure",
        )
    };
    if snapshot["account_id"].as_str() != Some(account.as_str()) {
        return Err(error());
    }
    parse(snapshot["positions"].as_array().ok_or_else(error)?, account).map_err(|_| error())
}

pub(super) fn compare(previous: &Book, current: &Book) -> Result<Value> {
    let currencies = previous
        .keys()
        .chain(current.keys())
        .collect::<BTreeSet<_>>();
    let mut changes = Vec::new();
    let mut unchanged = 0;
    for currency in currencies {
        let before = previous.get(currency);
        let after = current.get(currency);
        let ids = before
            .into_iter()
            .chain(after)
            .flat_map(|holdings| holdings.keys())
            .collect::<BTreeSet<_>>();
        for id in ids {
            let from = before.and_then(|rows| rows.get(id));
            let to = after.and_then(|rows| rows.get(id));
            let (kind, quantity, value) = match (from, to) {
                (Some(a), Some(b)) if a.quantity == b.quantity && a.value == b.value => {
                    unchanged += 1;
                    continue;
                }
                (Some(a), Some(b)) => (
                    "changed",
                    b.quantity.checked_sub(a.quantity).ok_or_else(overflow)?,
                    b.value.checked_sub(a.value).ok_or_else(overflow)?,
                ),
                (None, Some(b)) => ("added", b.quantity, b.value),
                (Some(a), None) => ("removed", -a.quantity, -a.value),
                (None, None) => continue,
            };
            changes.push(json!({"contract_id":id,"currency":currency,"status":kind,
                "quantity_change":quantity.normalize(),"market_value_change":value.normalize()}));
        }
    }
    Ok(json!({
        "baseline":"caller_supplied_snapshot","changes":changes,"unchanged_count":unchanged,
        "basis":"current minus previous, treating absent lines as zero. Value changes include quantity changes and are not returns.",
        "freshness":"unverified"
    }))
}
