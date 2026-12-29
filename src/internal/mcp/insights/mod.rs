//! Read-only MCP extensions. One catalog binds discovery to the corresponding handler.
mod market;
mod orders;
mod portfolio;
mod reports;

use super::{
    ToolSchema, enforce_scope,
    schemas::{object_schema, safe_output_schema},
};
use crate::internal::{
    audit::SqliteAuditWriter,
    auth::{
        MARKETDATA_READ, OPTIONS_READ, ORDERS_PREVIEW, ORDERS_READ, PORTFOLIO_READ, POSITIONS_READ,
        ScopeSet, TRANSACTIONS_READ,
    },
    backend::IbkrBackend,
    cpapi::client::events,
    domain::{AccountId, BrokerBackendKind, ErrorCode, GatewayError},
};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Handler {
    Report,
    Portfolio,
    Market,
    Calendar,
    Impact,
    Reconciliation,
}

pub(crate) struct Insight {
    name: &'static str,
    scope: &'static str,
    handler: Handler,
    pub description: &'static str,
}

const fn tool(
    name: &'static str,
    scope: &'static str,
    handler: Handler,
    description: &'static str,
) -> Insight {
    Insight {
        name,
        scope,
        handler,
        description,
    }
}

const TOOLS: &[Insight] = &[
    tool(
        "ibkr_portfolio_performance",
        PORTFOLIO_READ,
        Handler::Report,
        "Read reported cumulative performance and NAV for one account. Optional benchmark_contract_id compares aligned closing prices and requires market data access.",
    ),
    tool(
        "ibkr_portfolio_risk",
        PORTFOLIO_READ,
        Handler::Report,
        "Measure daily sample volatility, maximum drawdown and worst day from the account’s time-weighted returns.",
    ),
    tool(
        "ibkr_cash_balances",
        PORTFOLIO_READ,
        Handler::Report,
        "Read cash and settled cash by currency. The BASE total is separate and must not be added again.",
    ),
    tool(
        "ibkr_portfolio_exposure",
        POSITIONS_READ,
        Handler::Portfolio,
        "Group gross position weights by currency and classification. Optional alert_above_pct flags concentration on this call. Reuse snapshot with portfolio_changes.",
    ),
    tool(
        "ibkr_portfolio_changes",
        POSITIONS_READ,
        Handler::Portfolio,
        "Compare positions to a complete previous snapshot from ibkr_portfolio_exposure, for the same account. Value changes include trades.",
    ),
    tool(
        "ibkr_portfolio_stress_test",
        POSITIONS_READ,
        Handler::Portfolio,
        "Apply a hypothetical percentage shock to signed market values, optionally filtered by contract or currency. No derivative repricing or orders.",
    ),
    tool(
        "ibkr_portfolio_rebalance",
        POSITIONS_READ,
        Handler::Portfolio,
        "Compare gross position weights with target percentages by currency. Omitted lines have zero target. No orders are created.",
    ),
    tool(
        "ibkr_transactions_history",
        TRANSACTIONS_READ,
        Handler::Report,
        "List transactions returned for one account, instrument and requested currency over 1–365 days.",
    ),
    tool(
        "ibkr_dividends",
        TRANSACTIONS_READ,
        Handler::Report,
        "Report dividend transactions for one instrument and total declared amounts by currency for the selected window.",
    ),
    tool(
        "ibkr_market_snapshots",
        MARKETDATA_READ,
        Handler::Market,
        "Get bounded quotes for 1–20 distinct contract IDs. Prefer this to repeated single quotes.",
    ),
    tool(
        "ibkr_instrument_details",
        MARKETDATA_READ,
        Handler::Market,
        "Get contract metadata by numeric contract ID before comparing instruments or preparing a preview.",
    ),
    tool(
        "ibkr_watchlist",
        MARKETDATA_READ,
        Handler::Market,
        "Check latest prices and optional above/below thresholds for up to 20 instruments now. Does not schedule notifications.",
    ),
    tool(
        "ibkr_market_correlation",
        MARKETDATA_READ,
        Handler::Market,
        "Calculate correlation between two instruments’ simple returns on aligned closing bars.",
    ),
    tool(
        "ibkr_event_calendar",
        MARKETDATA_READ,
        Handler::Calendar,
        "Read upcoming stock earnings and corporate event dates for one contract. Requires Wall Street Horizon data on Client Portal.",
    ),
    tool(
        "ibkr_portfolio_greeks",
        OPTIONS_READ,
        Handler::Market,
        "Aggregate option sensitivities for one underlying and currency. Supply signed quantities and positive multipliers.",
    ),
    tool(
        "ibkr_order_reconciliation",
        ORDERS_READ,
        Handler::Reconciliation,
        "Inspect a prior order attempt by account and idempotency key. A missing match is inconclusive. Never retries an order.",
    ),
    tool(
        "ibkr_order_impact",
        ORDERS_PREVIEW,
        Handler::Impact,
        "Estimate commission and margin changes for an unexpired account-bound preview. Requires market data. Does not approve or submit an order.",
    ),
];

pub(crate) fn find(name: &str) -> Option<&'static Insight> {
    TOOLS.iter().find(|t| t.name == name)
}

pub(crate) fn extra_scope(name: &str, args: &Value) -> Option<&'static str> {
    (name == "ibkr_order_impact"
        || (name == "ibkr_portfolio_performance" && args.get("benchmark_contract_id").is_some()))
    .then_some(MARKETDATA_READ)
}

pub(super) fn enforce_extra_scopes(
    name: &str,
    args: &Value,
    scopes: &ScopeSet,
) -> Result<(), GatewayError> {
    if let Some(scope) = extra_scope(name, args) {
        enforce_scope(scopes, scope)?;
    }
    Ok(())
}

fn contract_schema() -> Value {
    json!({"type":"string","pattern":"^[1-9][0-9]{0,17}$"})
}

pub(crate) fn schemas() -> impl Iterator<Item = ToolSchema> {
    TOOLS.iter().map(|t| {
        let input_schema = match t.handler {
            Handler::Report => reports::schema(t.name),
            Handler::Portfolio => portfolio::schema(t.name),
            Handler::Market => market::schema(t.name),
            Handler::Calendar => {
                let mut input = object_schema(&["contract_id"]);
                input["properties"]["contract_id"] = contract_schema();
                input
            }
            Handler::Impact => object_schema(&["account_id", "preview_id"]),
            Handler::Reconciliation => object_schema(&["account_id", "idempotency_key"]),
        };
        ToolSchema {
            name: t.name.into(),
            scope: t.scope.into(),
            input_schema,
            output_schema: safe_output_schema(),
        }
    })
}

impl Insight {
    pub(crate) fn supported(&self, backend: BrokerBackendKind) -> bool {
        backend != BrokerBackendKind::SidecarRelay
            || match self.handler {
                Handler::Report | Handler::Impact | Handler::Calendar | Handler::Reconciliation => {
                    false
                }
                Handler::Market => !matches!(
                    self.name,
                    "ibkr_instrument_details" | "ibkr_portfolio_greeks"
                ),
                Handler::Portfolio => true,
            }
    }

    pub(crate) async fn execute(
        &self,
        backend: &dyn IbkrBackend,
        audit: &SqliteAuditWriter,
        scopes: &ScopeSet,
        args: &Value,
    ) -> Result<Value, GatewayError> {
        enforce_extra_scopes(self.name, args, scopes)?;
        if !self.supported(backend.kind()) {
            return Err(GatewayError::new(
                ErrorCode::BrokerCapabilityUnavailable,
                "This report is unavailable through the selected backend",
                false,
                None,
            ));
        }
        let string = |key: &str| {
            args[key].as_str().ok_or_else(|| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Required tool argument missing",
                    false,
                    None,
                )
            })
        };
        let account = || {
            AccountId::new(string("account_id")?).ok_or_else(|| {
                GatewayError::new(
                    ErrorCode::InputMissingAccount,
                    "Choose one account",
                    false,
                    None,
                )
            })
        };
        let mut result = match self.handler {
            Handler::Report => reports::execute(backend, self.name, &account()?, args).await?,
            Handler::Portfolio => portfolio::execute(backend, self.name, &account()?, args).await?,
            Handler::Market => market::execute(backend, self.name, args).await?,
            Handler::Calendar => events::calendar(backend, string("contract_id")?).await?,
            Handler::Impact => {
                orders::impact(backend, audit, &account()?, string("preview_id")?).await?
            }
            Handler::Reconciliation => {
                orders::reconcile(backend, audit, &account()?, string("idempotency_key")?).await?
            }
        };
        result["backend"] = json!(backend.kind());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        audit::AuditHmacKey, backend::factory::create_demo_backend,
        sidecar::network::backend::RelayBackend,
    };
    use std::sync::Arc;

    #[tokio::test]
    async fn report_dispatch_rejects_missing_accounts_and_unsupported_relay_operations()
    -> Result<(), Box<dyn std::error::Error>> {
        let demo = create_demo_backend(Default::default())?;
        let relay = RelayBackend::new(
            "http://127.0.0.1:1/".parse()?,
            "synthetic-gateway-test-credential-only",
        )?;
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let scopes = ScopeSet::read_only([PORTFOLIO_READ, MARKETDATA_READ])?;
        let report = find("ibkr_cash_balances").ok_or("report missing")?;
        for (args, code) in [
            (json!({}), ErrorCode::ConfigInvalid),
            (json!({"account_id":" "}), ErrorCode::InputMissingAccount),
        ] {
            let denied = report.execute(&*demo, &audit, &scopes, &args).await;
            assert_eq!(denied.err().map(|e| e.code), Some(code));
        }
        let details = find("ibkr_instrument_details").ok_or("details missing")?;
        let args = json!({"contract_id":"265598"});
        for result in [
            details.execute(&relay, &audit, &scopes, &args).await,
            market::execute(&relay, details.name, &args).await,
        ] {
            assert_eq!(
                result.err().map(|e| e.code),
                Some(ErrorCode::BrokerCapabilityUnavailable)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn unregistered_report_and_market_handlers_have_no_fallback_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let demo = create_demo_backend(Default::default())?;
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let scopes = ScopeSet::read_only([PORTFOLIO_READ, MARKETDATA_READ])?;
        for unknown in [
            tool("unknown_report", PORTFOLIO_READ, Handler::Report, ""),
            tool("unknown_market", MARKETDATA_READ, Handler::Market, ""),
        ] {
            assert!(find(unknown.name).is_none());
            assert_eq!(reports::schema(unknown.name), Value::Bool(false));
            assert_eq!(market::schema(unknown.name), Value::Bool(false));
            let args = json!({"account_id":"DU1234567","contract_id":"265598"});
            assert!(
                unknown
                    .execute(&*demo, &audit, &scopes, &args)
                    .await
                    .is_err()
            );
        }
        Ok(())
    }
}
