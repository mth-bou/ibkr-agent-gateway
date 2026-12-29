//! Applies operator read policies uniformly across backend implementations.
use super::{BackendResult, IbkrBackend};
use crate::internal::domain::*;
use async_trait::async_trait;
pub(crate) struct PolicyBackend {
    pub inner: Box<dyn IbkrBackend>,
    pub policy: MarketDataPolicy,
    pub(super) paper_accounts: Vec<AccountId>,
    pub(super) live_accounts: Vec<AccountId>,
}

impl PolicyBackend {
    pub(crate) fn set_preview_accounts(&mut self, paper: &[AccountId], live: &[AccountId]) {
        self.paper_accounts = paper.to_vec();
        self.live_accounts = live.to_vec();
    }
}
#[async_trait]
impl IbkrBackend for PolicyBackend {
    fn kind(&self) -> BrokerBackendKind {
        self.inner.kind()
    }
    fn portal_client(&self) -> Option<&crate::internal::cpapi::ClientPortalClient> {
        self.inner.portal_client()
    }
    fn market_policy(&self) -> Option<&MarketDataPolicy> {
        Some(&self.policy)
    }
    async fn session_status(&self) -> BackendResult<BrokerSessionStatus> {
        self.inner.session_status().await
    }
    async fn keepalive(&self) -> BackendResult<BrokerSessionStatus> {
        self.inner.keepalive().await
    }
    async fn list_accounts(&self) -> BackendResult<Vec<BrokerAccount>> {
        self.inner.list_accounts().await
    }
    fn configured_account_mode(&self, account: &AccountId) -> Option<AccountMode> {
        match (
            self.paper_accounts.contains(account),
            self.live_accounts.contains(account),
        ) {
            (true, false) => Some(AccountMode::Paper),
            (false, true) => Some(AccountMode::Live),
            (true, true) => Some(AccountMode::Unknown),
            (false, false) => None,
        }
    }
    async fn account_summary(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        self.inner.account_summary(account_id).await
    }
    async fn portfolio_snapshot(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        self.inner.portfolio_snapshot(account_id).await
    }
    async fn positions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        self.inner.positions(account_id).await
    }
    async fn search_contracts(&self, query: &str) -> BackendResult<Vec<ContractCandidate>> {
        self.inner.search_contracts(query).await
    }
    async fn resolve_contract(&self, query: &str) -> BackendResult<ContractCandidate> {
        self.inner.resolve_contract(query).await
    }
    async fn market_snapshot(&self, contract_id: &ContractId) -> BackendResult<MarketSnapshot> {
        let mut snapshot = self.inner.market_snapshot(contract_id).await?;
        super::market_data_policy::apply_snapshot_policy(
            &self.policy,
            &mut snapshot,
            time::OffsetDateTime::now_utc(),
        )?;
        Ok(snapshot)
    }
    async fn historical_bars(
        &self,
        request: &HistoricalBarsRequest,
    ) -> BackendResult<Vec<HistoricalBar>> {
        self.inner.historical_bars(request).await
    }
    /// Whether a status lookup already fetches the complete account order list.
    fn prefers_order_snapshot(&self) -> bool {
        self.inner.prefers_order_snapshot()
    }

    async fn orders(&self, account_id: &AccountId) -> BackendResult<Vec<ReadOnlyOrderRecord>> {
        self.inner.orders(account_id).await
    }
    async fn order_status(
        &self,
        account_id: &AccountId,
        order_lookup_id: &str,
    ) -> BackendResult<ReadOnlyOrderRecord> {
        self.inner.order_status(account_id, order_lookup_id).await
    }
    async fn executions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        self.inner.executions(account_id).await
    }
    async fn pnl_daily(&self, account_id: &AccountId) -> BackendResult<PnlSnapshot> {
        self.inner.pnl_daily(account_id).await
    }
    async fn pnl_realtime(&self, account_id: &AccountId) -> BackendResult<PnlRealtime> {
        self.inner.pnl_realtime(account_id).await
    }
    async fn orders_history(&self, request: &OrdersHistoryRequest) -> BackendResult<OrdersHistory> {
        self.inner.orders_history(request).await
    }
    async fn account_metadata(
        &self,
        account_id: &AccountId,
    ) -> BackendResult<AccountCapabilityProfile> {
        self.inner.account_metadata(account_id).await
    }
    async fn options_chain(&self, symbol: &str) -> BackendResult<OptionChain> {
        self.inner.options_chain(symbol).await
    }
    async fn option_greeks(&self, contract_id: &ContractId) -> BackendResult<OptionGreeks> {
        let mut quote = self.inner.option_greeks(contract_id).await?;
        quote.data_status = super::market_data_policy::checked_greeks_status(
            &quote,
            &self.policy,
            time::OffsetDateTime::now_utc(),
        )?;
        Ok(quote)
    }
    async fn market_depth(&self, contract_id: &ContractId) -> BackendResult<MarketDepth> {
        self.inner.market_depth(contract_id).await
    }
    async fn scanner_run(&self, scanner_code: &str) -> BackendResult<ScannerRun> {
        self.inner.scanner_run(scanner_code).await
    }
    async fn news_list(&self, symbol: &str) -> BackendResult<NewsList> {
        self.inner.news_list(symbol).await
    }
    async fn news_article(&self, article_id: &str) -> BackendResult<NewsArticle> {
        self.inner.news_article(article_id).await
    }
    async fn fundamentals_get(&self, symbol: &str) -> BackendResult<FundamentalsReport> {
        self.inner.fundamentals_get(symbol).await
    }
    async fn market_session(&self, exchange: &str) -> BackendResult<MarketSession> {
        self.inner.market_session(exchange).await
    }
    async fn market_holidays(&self, exchange: &str) -> BackendResult<MarketHolidays> {
        self.inner.market_holidays(exchange).await
    }
    async fn currency_rate(&self, base: &str, quote: &str) -> BackendResult<CurrencyRate> {
        self.inner.currency_rate(base, quote).await
    }
    async fn transfer_history(&self, account_id: &AccountId) -> BackendResult<TransferHistory> {
        self.inner.transfer_history(account_id).await
    }
}

#[tokio::test]
async fn individual_greeks_enforce_the_configured_freshness_policy() -> BackendResult<()> {
    let contract = ContractId::from_static("700001");
    let mut backend = super::factory::create_demo_backend(MarketDataPolicy::default())?;
    let quote = backend.option_greeks(&contract).await?;
    assert_eq!(quote.data_status, MarketDataStatus::Stale);
    backend.policy.stale_policy = StalePolicy::Refuse;
    assert_eq!(
        backend.option_greeks(&contract).await.err().map(|e| e.code),
        Some(ErrorCode::MarketDataStale)
    );
    Ok(())
}
