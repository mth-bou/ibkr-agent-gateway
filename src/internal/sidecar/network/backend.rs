//! Read-only broker adapter for a remote MCP gateway.
use super::{http::WireClient, protocol::ReadRequest};
use crate::internal::{
    backend::{BackendResult, IbkrBackend},
    domain::*,
};
use async_trait::async_trait;
use serde::de::DeserializeOwned;

/// Pooled authenticated relay backend. It has no writer implementation.
pub struct RelayBackend {
    client: WireClient,
}
impl RelayBackend {
    /// Builds an adapter; token never appears in Debug or serialized state.
    pub fn new(url: url::Url, token: &str) -> Result<Self, GatewayError> {
        Ok(Self {
            client: WireClient::new(url, token)?,
        })
    }
    async fn call<T: DeserializeOwned>(&self, request: ReadRequest) -> BackendResult<T> {
        request.validate()?;
        let value: serde_json::Value = self.client.post("v1/broker", &request).await?;
        // A remote relay may use a different redaction policy or an older protocol.
        let (value, _) = crate::internal::audit::redaction::scrub_json(value);
        serde_json::from_value(value).map_err(|_| super::invalid())
    }
}
#[async_trait]
impl IbkrBackend for RelayBackend {
    fn kind(&self) -> crate::internal::domain::BrokerBackendKind {
        crate::internal::domain::BrokerBackendKind::SidecarRelay
    }
    async fn session_status(&self) -> BackendResult<BrokerSessionStatus> {
        self.call(ReadRequest::SessionStatus {}).await
    }
    async fn keepalive(&self) -> BackendResult<BrokerSessionStatus> {
        self.call(ReadRequest::Keepalive {}).await
    }
    async fn list_accounts(&self) -> BackendResult<Vec<BrokerAccount>> {
        self.call(ReadRequest::ListAccounts {}).await
    }
    async fn account_summary(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        self.call(ReadRequest::AccountSummary {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn portfolio_snapshot(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        self.call(ReadRequest::PortfolioSnapshot {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn positions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        self.call(ReadRequest::Positions {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn search_contracts(&self, query: &str) -> BackendResult<Vec<ContractCandidate>> {
        self.call(ReadRequest::SearchContracts {
            query: query.to_string(),
        })
        .await
    }
    async fn resolve_contract(&self, query: &str) -> BackendResult<ContractCandidate> {
        self.call(ReadRequest::ResolveContract {
            query: query.to_string(),
        })
        .await
    }
    async fn market_snapshot(&self, contract_id: &ContractId) -> BackendResult<MarketSnapshot> {
        self.call(ReadRequest::MarketSnapshot {
            contract_id: contract_id.clone(),
        })
        .await
    }
    async fn historical_bars(
        &self,
        request: &HistoricalBarsRequest,
    ) -> BackendResult<Vec<HistoricalBar>> {
        self.call(ReadRequest::HistoricalBars {
            request: request.clone(),
        })
        .await
    }
    async fn orders(&self, account_id: &AccountId) -> BackendResult<Vec<ReadOnlyOrderRecord>> {
        self.call(ReadRequest::Orders {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn order_status(
        &self,
        account_id: &AccountId,
        order_lookup_id: &str,
    ) -> BackendResult<ReadOnlyOrderRecord> {
        self.call(ReadRequest::OrderStatus {
            account_id: account_id.clone(),
            order_lookup_id: order_lookup_id.to_string(),
        })
        .await
    }
    async fn executions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        self.call(ReadRequest::Executions {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn pnl_daily(&self, account_id: &AccountId) -> BackendResult<PnlSnapshot> {
        self.call(ReadRequest::PnlDaily {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn pnl_realtime(&self, account_id: &AccountId) -> BackendResult<PnlRealtime> {
        self.call(ReadRequest::PnlRealtime {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn orders_history(&self, request: &OrdersHistoryRequest) -> BackendResult<OrdersHistory> {
        self.call(ReadRequest::OrdersHistory {
            request: request.clone(),
        })
        .await
    }
    async fn account_metadata(
        &self,
        account_id: &AccountId,
    ) -> BackendResult<AccountCapabilityProfile> {
        self.call(ReadRequest::AccountMetadata {
            account_id: account_id.clone(),
        })
        .await
    }
    async fn options_chain(&self, symbol: &str) -> BackendResult<OptionChain> {
        self.call(ReadRequest::OptionsChain {
            symbol: symbol.to_string(),
        })
        .await
    }
    async fn option_greeks(&self, contract_id: &ContractId) -> BackendResult<OptionGreeks> {
        self.call(ReadRequest::OptionGreeks {
            contract_id: contract_id.clone(),
        })
        .await
    }
    async fn market_depth(&self, contract_id: &ContractId) -> BackendResult<MarketDepth> {
        self.call(ReadRequest::MarketDepth {
            contract_id: contract_id.clone(),
        })
        .await
    }
    async fn scanner_run(&self, scanner_code: &str) -> BackendResult<ScannerRun> {
        self.call(ReadRequest::ScannerRun {
            scanner_code: scanner_code.to_string(),
        })
        .await
    }
    async fn news_list(&self, symbol: &str) -> BackendResult<NewsList> {
        self.call(ReadRequest::NewsList {
            symbol: symbol.to_string(),
        })
        .await
    }
    async fn news_article(&self, article_id: &str) -> BackendResult<NewsArticle> {
        self.call(ReadRequest::NewsArticle {
            article_id: article_id.to_string(),
        })
        .await
    }
    async fn fundamentals_get(&self, symbol: &str) -> BackendResult<FundamentalsReport> {
        self.call(ReadRequest::FundamentalsGet {
            symbol: symbol.to_string(),
        })
        .await
    }
    async fn market_session(&self, exchange: &str) -> BackendResult<MarketSession> {
        self.call(ReadRequest::MarketSession {
            exchange: exchange.to_string(),
        })
        .await
    }
    async fn market_holidays(&self, exchange: &str) -> BackendResult<MarketHolidays> {
        self.call(ReadRequest::MarketHolidays {
            exchange: exchange.to_string(),
        })
        .await
    }
    async fn currency_rate(&self, base: &str, quote: &str) -> BackendResult<CurrencyRate> {
        self.call(ReadRequest::CurrencyRate {
            base: base.to_string(),
            quote: quote.to_string(),
        })
        .await
    }
    async fn transfer_history(&self, account_id: &AccountId) -> BackendResult<TransferHistory> {
        self.call(ReadRequest::TransferHistory {
            account_id: account_id.clone(),
        })
        .await
    }
}
