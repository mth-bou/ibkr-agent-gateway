//! Closed read protocol: never accepts URLs, HTTP methods, headers or executable tools.
use crate::internal::{backend::IbkrBackend, domain::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Only read operations may cross the relay boundary.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadRequest {
    /// Typed `session_status` operation.
    SessionStatus {},
    /// Typed `keepalive` operation.
    Keepalive {},
    /// Typed `list_accounts` operation.
    ListAccounts {},
    /// Typed `account_summary` operation.
    AccountSummary { account_id: AccountId },
    /// Typed `portfolio_snapshot` operation.
    PortfolioSnapshot { account_id: AccountId },
    /// Typed `positions` operation.
    Positions { account_id: AccountId },
    /// Typed `search_contracts` operation.
    SearchContracts { query: String },
    /// Typed `resolve_contract` operation.
    ResolveContract { query: String },
    /// Typed `market_snapshot` operation.
    MarketSnapshot { contract_id: ContractId },
    /// Typed `historical_bars` operation.
    HistoricalBars { request: HistoricalBarsRequest },
    /// Typed `orders` operation.
    Orders { account_id: AccountId },
    /// Typed `order_status` operation.
    OrderStatus {
        account_id: AccountId,
        order_lookup_id: String,
    },
    /// Typed `executions` operation.
    Executions { account_id: AccountId },
    /// Typed `pnl_daily` operation.
    PnlDaily { account_id: AccountId },
    /// Typed `pnl_realtime` operation.
    PnlRealtime { account_id: AccountId },
    /// Typed `orders_history` operation.
    OrdersHistory { request: OrdersHistoryRequest },
    /// Typed `account_metadata` operation.
    AccountMetadata { account_id: AccountId },
    /// Typed `options_chain` operation.
    OptionsChain { symbol: String },
    /// Typed `option_greeks` operation.
    OptionGreeks { contract_id: ContractId },
    /// Typed `market_depth` operation.
    MarketDepth { contract_id: ContractId },
    /// Typed `scanner_run` operation.
    ScannerRun { scanner_code: String },
    /// Typed `news_list` operation.
    NewsList { symbol: String },
    /// Typed `news_article` operation.
    NewsArticle { article_id: String },
    /// Typed `fundamentals_get` operation.
    FundamentalsGet { symbol: String },
    /// Typed `market_session` operation.
    MarketSession { exchange: String },
    /// Typed `market_holidays` operation.
    MarketHolidays { exchange: String },
    /// Typed `currency_rate` operation.
    CurrencyRate { base: String, quote: String },
    /// Typed `transfer_history` operation.
    TransferHistory { account_id: AccountId },
}
impl ReadRequest {
    /// Refuses secret-like payloads and unbounded strings before queueing.
    pub fn validate(&self) -> Result<(), GatewayError> {
        let value = serde_json::to_value(self).map_err(|_| super::invalid())?;
        if crate::internal::audit::redaction::contains_sensitive_json(&value) {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "Sensitive material is forbidden in relay requests",
                false,
                None,
            ));
        }
        fn bounded(value: &Value) -> bool {
            match value {
                Value::String(value) => !value.trim().is_empty() && value.len() <= 1024,
                Value::Object(fields) => fields.values().all(bounded),
                Value::Array(values) => values.len() <= 128 && values.iter().all(bounded),
                _ => true,
            }
        }
        if !bounded(&value) {
            return Err(super::invalid());
        }
        Ok(())
    }
    /// Executes against the local read backend after checking manual login.
    pub async fn execute(&self, backend: &dyn IbkrBackend) -> Result<Value, GatewayError> {
        self.validate()?;
        if !matches!(self, Self::SessionStatus {} | Self::Keepalive {})
            && backend.session_status().await?.status != BrokerSessionVisibility::Usable
        {
            return Err(GatewayError::new(
                ErrorCode::BrokerSessionRequired,
                "Manual IBKR login is required on the local sidecar host",
                false,
                Some("Log in to Client Portal Gateway locally".to_string()),
            ));
        }
        let value = match self {
            Self::SessionStatus {} => serde_json::to_value(backend.session_status().await?),
            Self::Keepalive {} => serde_json::to_value(backend.keepalive().await?),
            Self::ListAccounts {} => serde_json::to_value(backend.list_accounts().await?),
            Self::AccountSummary { account_id } => {
                serde_json::to_value(backend.account_summary(account_id).await?)
            }
            Self::PortfolioSnapshot { account_id } => {
                serde_json::to_value(backend.portfolio_snapshot(account_id).await?)
            }
            Self::Positions { account_id } => {
                serde_json::to_value(backend.positions(account_id).await?)
            }
            Self::SearchContracts { query } => {
                serde_json::to_value(backend.search_contracts(query).await?)
            }
            Self::ResolveContract { query } => {
                serde_json::to_value(backend.resolve_contract(query).await?)
            }
            Self::MarketSnapshot { contract_id } => {
                serde_json::to_value(backend.market_snapshot(contract_id).await?)
            }
            Self::HistoricalBars { request } => {
                serde_json::to_value(backend.historical_bars(request).await?)
            }
            Self::Orders { account_id } => serde_json::to_value(backend.orders(account_id).await?),
            Self::OrderStatus {
                account_id,
                order_lookup_id,
            } => serde_json::to_value(backend.order_status(account_id, order_lookup_id).await?),
            Self::Executions { account_id } => {
                serde_json::to_value(backend.executions(account_id).await?)
            }
            Self::PnlDaily { account_id } => {
                serde_json::to_value(backend.pnl_daily(account_id).await?)
            }
            Self::PnlRealtime { account_id } => {
                serde_json::to_value(backend.pnl_realtime(account_id).await?)
            }
            Self::OrdersHistory { request } => {
                serde_json::to_value(backend.orders_history(request).await?)
            }
            Self::AccountMetadata { account_id } => {
                serde_json::to_value(backend.account_metadata(account_id).await?)
            }
            Self::OptionsChain { symbol } => {
                serde_json::to_value(backend.options_chain(symbol).await?)
            }
            Self::OptionGreeks { contract_id } => {
                serde_json::to_value(backend.option_greeks(contract_id).await?)
            }
            Self::MarketDepth { contract_id } => {
                serde_json::to_value(backend.market_depth(contract_id).await?)
            }
            Self::ScannerRun { scanner_code } => {
                serde_json::to_value(backend.scanner_run(scanner_code).await?)
            }
            Self::NewsList { symbol } => serde_json::to_value(backend.news_list(symbol).await?),
            Self::NewsArticle { article_id } => {
                serde_json::to_value(backend.news_article(article_id).await?)
            }
            Self::FundamentalsGet { symbol } => {
                serde_json::to_value(backend.fundamentals_get(symbol).await?)
            }
            Self::MarketSession { exchange } => {
                serde_json::to_value(backend.market_session(exchange).await?)
            }
            Self::MarketHolidays { exchange } => {
                serde_json::to_value(backend.market_holidays(exchange).await?)
            }
            Self::CurrencyRate { base, quote } => {
                serde_json::to_value(backend.currency_rate(base, quote).await?)
            }
            Self::TransferHistory { account_id } => {
                serde_json::to_value(backend.transfer_history(account_id).await?)
            }
        }
        .map_err(|_| super::invalid())?;
        Ok(crate::internal::audit::redaction::scrub_json(value).0)
    }
}
/// Authenticated stable pairing declaration.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub sidecar_id: String,
    pub remote_instance_id: String,
}
/// Unpredictable per-connection session binding.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProof {
    pub session_id: String,
}
/// A job is correlated independently of transport connection lifetime.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub request_id: String,
    pub request: ReadRequest,
}
/// A reply is accepted once, only from the bound unexpired session.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobReply {
    pub session_id: String,
    pub request_id: String,
    #[serde(serialize_with = "serialize_outcome")]
    pub outcome: Result<Value, GatewayError>,
}

// Successful reads are scrubbed by ReadRequest::execute. Error diagnostics
// must also be safe before any bytes leave the local host.
fn serialize_outcome<S: serde::Serializer>(
    outcome: &Result<Value, GatewayError>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    outcome
        .as_ref()
        .map_err(|error| super::redact_error(error.clone()))
        .serialize(serializer)
}

#[test]
fn broker_diagnostics_are_redacted_before_crossing_the_relay()
-> Result<(), Box<dyn std::error::Error>> {
    let reply = JobReply {
        session_id: "session".into(),
        request_id: "read".into(),
        outcome: Err(GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "Bearer private-token",
            true,
            Some("/home/private-user/file".into()),
        )),
    };
    let bytes = serde_json::to_vec(&reply)?;
    assert!(!String::from_utf8_lossy(&bytes).contains("private-"));
    let received: JobReply = serde_json::from_slice(&bytes)?;
    let error = received.outcome.err().ok_or("lost error")?;
    assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
    assert!(error.retryable);
    assert_eq!(error.message, "[REDACTED]");
    assert_eq!(error.user_action.as_deref(), Some("[REDACTED]"));
    Ok(())
}
