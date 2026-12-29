//! Bounded, account-bound read reports. Never relay an arbitrary broker response.
use crate::internal::{
    backend::IbkrBackend,
    cpapi::{
        ClientPortalClient,
        mapper::{invalid_wire_response as invalid, wire_decimal, wire_id},
    },
    domain::{AccountId, BrokerBackendKind, CurrencyCode, ErrorCode, GatewayError},
    mcp::schemas::{object_schema, object_schema_with_optional},
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod performance;

type Result<T> = std::result::Result<T, GatewayError>;
const DEMO_ACCOUNT: &str = "DU1234567";
const MAX_ROWS: usize = 500;

/// Resolve the data provider and its response label together, before any reads.
#[derive(Clone, Copy)]
enum ReportSource<'a> {
    Demo,
    ClientPortal(&'a ClientPortalClient),
}

impl<'a> ReportSource<'a> {
    fn resolve(
        kind: BrokerBackendKind,
        client: Option<&'a ClientPortalClient>,
        account: &AccountId,
    ) -> Result<Self> {
        match (kind, client) {
            (BrokerBackendKind::ClientPortalGateway, Some(client)) => {
                Ok(Self::ClientPortal(client))
            }
            (BrokerBackendKind::Fake, None) if account.as_str() == DEMO_ACCOUNT => Ok(Self::Demo),
            _ => Err(unavailable()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Demo => "demo",
            Self::ClientPortal(_) => "client_portal",
        }
    }
}

pub(crate) fn schema(name: &str) -> Value {
    match name {
        "ibkr_portfolio_performance" | "ibkr_portfolio_risk" => {
            performance::schema(name == "ibkr_portfolio_risk")
        }
        "ibkr_cash_balances" => object_schema(&["account_id"]),
        "ibkr_transactions_history" | "ibkr_dividends" => {
            let mut s =
                object_schema_with_optional(&["account_id", "contract_id", "currency"], &["days"]);
            s["properties"]["contract_id"] = contract_schema();
            s["properties"]["days"] =
                json!({"type":"integer","minimum":1,"maximum":365,"default":90});
            s
        }
        _ => Value::Bool(false),
    }
}

fn contract_schema() -> Value {
    json!({"type":"string","pattern":"^[1-9][0-9]{0,17}$"})
}

fn unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerCapabilityUnavailable,
        "No statement available for this account or instrument",
        false,
        Some("Check the selected account, broker permissions and reporting period".into()),
    )
}

fn currency(value: &Value) -> Result<String> {
    value
        .as_str()
        .and_then(CurrencyCode::new)
        .map(|c| c.as_str().to_owned())
        .ok_or_else(invalid)
}

pub(crate) async fn execute(
    backend: &dyn IbkrBackend,
    name: &str,
    account: &AccountId,
    args: &Value,
) -> Result<Value> {
    let source = ReportSource::resolve(backend.kind(), backend.portal_client(), account)?;
    let mut report = match name {
        "ibkr_portfolio_performance" | "ibkr_portfolio_risk" => {
            performance::report(
                backend,
                source,
                account,
                args,
                name == "ibkr_portfolio_risk",
            )
            .await?
        }
        "ibkr_cash_balances" => cash(backend, source, account).await?,
        "ibkr_transactions_history" | "ibkr_dividends" => {
            transactions(source, account, args, name == "ibkr_dividends").await?
        }
        _ => return Err(unavailable()),
    };
    report["source"] = json!(source.label());
    report["account_id"] = json!(account.as_str());
    Ok(report)
}

async fn cash(
    backend: &dyn IbkrBackend,
    source: ReportSource<'_>,
    account: &AccountId,
) -> Result<Value> {
    let ReportSource::ClientPortal(client) = source else {
        let snapshot = backend.portfolio_snapshot(account).await?;
        if snapshot["account_id"] != account.as_str() {
            return Err(invalid());
        }
        let mut balances = BTreeMap::new();
        for row in snapshot["cash_balances"]
            .as_array()
            .filter(|v| v.len() <= 128)
            .ok_or_else(invalid)?
        {
            let amount = wire_decimal(&row["amount"])?;
            if balances
                .insert(
                    currency(&row["currency"])?,
                    json!({"cash":amount,"settled_cash":null}),
                )
                .is_some()
            {
                return Err(invalid());
            }
        }
        if balances.is_empty() {
            return Err(unavailable());
        }
        let as_of = match &snapshot["as_of"] {
            Value::Null => None,
            Value::String(stamp) => {
                let format = time::format_description::well_known::Rfc3339;
                Some(
                    time::OffsetDateTime::parse(stamp, &format)
                        .map_err(|_| invalid())?
                        .format(&format)
                        .map_err(|_| invalid())?,
                )
            }
            _ => return Err(invalid()),
        };
        return Ok(json!({"balances":balances, "base_total":null,"as_of":as_of}));
    };
    let rows = client.ledger(account).await?;
    ledger(account, &rows)
}

fn ledger(account: &AccountId, rows: &Value) -> Result<Value> {
    let mut balances = BTreeMap::new();
    let mut base_total = Value::Null;
    let rows = rows
        .as_object()
        .filter(|v| v.len() <= 128)
        .ok_or_else(invalid)?;
    for (code, row) in rows {
        if row.get("acctcode").is_some_and(|id| id != account.as_str()) {
            return Err(invalid());
        }
        let amount = wire_decimal(&row["cashbalance"])?;
        let settled = row
            .get("settledcash")
            .filter(|v| !v.is_null())
            .map(wire_decimal)
            .transpose()?;
        let balance = json!({"cash":amount,"settled_cash":settled});
        if code == "BASE" {
            base_total = balance;
        } else {
            if CurrencyCode::new(code).is_none_or(|c| c.as_str() != code)
                || row.get("currency").is_some_and(|id| id != code)
            {
                return Err(invalid());
            }
            balances.insert(code, balance);
        }
    }
    if balances.is_empty() && base_total.is_null() {
        return Err(unavailable());
    }
    Ok(json!({"balances":balances,"base_total":base_total,"as_of":null}))
}

async fn transactions(
    source: ReportSource<'_>,
    account: &AccountId,
    args: &Value,
    dividends: bool,
) -> Result<Value> {
    let id = args["contract_id"]
        .as_str()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(invalid)?;
    let display = currency(&args["currency"])?;
    let days = args["days"].as_u64().unwrap_or(90);
    let response: Value = if let ReportSource::ClientPortal(client) = source {
        client
            .post_json(
                &["pa", "transactions"],
                &json!({
                    "acctIds":[account.as_str()], "conids":[id], "currency":display, "days":days
                }),
            )
            .await?
    } else {
        if id != 265598 || display != "USD" {
            return Err(unavailable());
        }
        let mut rows = vec![
            json!({"date":"2026-05-14","acctid":DEMO_ACCOUNT,"conid":id,"type":"Dividend","cur":"USD","amt":"2.50"}),
        ];
        if days >= 7 {
            rows.push(json!({"date":"2026-05-08","acctid":DEMO_ACCOUNT,"conid":id,"type":"Buy","cur":"USD","qty":"10","amt":"-1850","pr":"185"}));
        }
        json!({"rc":0,"transactions":rows,"includesRealTime":false})
    };
    let mut result = transaction_rows(&response, account, id, dividends)?;
    result["days"] = json!(days);
    result["contract_id"] = json!(id.to_string());
    result["requested_currency"] = json!(display);
    Ok(result)
}

fn transaction_rows(
    response: &Value,
    account: &AccountId,
    id: u64,
    dividends: bool,
) -> Result<Value> {
    if response["rc"] != 0 {
        return Err(unavailable());
    }
    let rows = response["transactions"]
        .as_array()
        .filter(|r| r.len() <= MAX_ROWS)
        .ok_or_else(invalid)?;
    let mut result = Vec::new();
    let mut totals: BTreeMap<String, Decimal> = BTreeMap::new();
    for row in rows {
        if row["acctid"] != account.as_str()
            || wire_id(&row["conid"]).as_deref() != Some(&id.to_string())
        {
            return Err(invalid());
        }
        let kind = row["type"]
            .as_str()
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 48
                    && v.chars()
                        .all(|c| c.is_ascii_alphabetic() || " -_".contains(c))
            })
            .ok_or_else(invalid)?;
        let is_dividend = matches!(
            kind.to_ascii_lowercase().as_str(),
            "dividend" | "dividends" | "div" | "cash dividend" | "cash dividends"
        );
        if dividends && !is_dividend {
            continue;
        }
        let date = row["date"]
            .as_str()
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 64
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || " :+-/.".contains(c))
            })
            .ok_or_else(invalid)?;
        let cur = currency(&row["cur"])?;
        let amount = wire_decimal(&row["amt"])?;
        if dividends {
            let total = totals.entry(cur.clone()).or_default();
            *total = total.checked_add(amount).ok_or_else(invalid)?;
        }
        let optional = |key: &str| {
            row.get(key)
                .filter(|v| !v.is_null())
                .map(wire_decimal)
                .transpose()
        };
        result.push(json!({"date":date,"type":kind,"currency":cur,"amount":amount,"quantity":optional("qty")?,
            "price":optional("pr")?,"commission":optional("commission")?}));
    }
    let mut output =
        json!({"transactions":result, "includes_real_time":response["includesRealTime"].as_bool()});
    if dividends {
        output["dividends_by_currency"] = json!(totals);
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
