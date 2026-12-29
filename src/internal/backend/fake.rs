//! Fake backend fixture loading support.

use super::r#trait::{BackendResult, IbkrBackend};
use crate::internal::domain::{
    AccountCapabilityProfile, AccountId, BrokerAccount, BrokerSessionStatus, ContractCandidate,
    ContractId, HistoricalBar, HistoricalBarsRequest, MarketSnapshot, OrdersHistory,
    OrdersHistoryRequest, PnlRealtime, PnlSnapshot, ReadOnlyOrderRecord,
};
use crate::internal::domain::{
    CurrencyRate, ErrorCode, FundamentalsReport, GatewayError, MarketDepth, MarketHolidays,
    MarketSession, NewsArticle, NewsList, OptionChain, OptionGreeks, ScannerRun, TransferHistory,
};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Filesystem-backed fake broker fixtures.
#[derive(Clone, Debug)]
pub struct FakeFixtureStore {
    root: PathBuf,
    cache: Arc<RwLock<BTreeMap<String, Arc<serde_json::Value>>>>,
}

impl FakeFixtureStore {
    /// Creates a fixture store rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Returns the fixture root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Loads and deserializes one JSON fixture.
    pub async fn load_json<T: DeserializeOwned>(
        &self,
        relative_path: &str,
    ) -> Result<T, GatewayError> {
        let value = self.load_value(relative_path).await?;
        serde_json::from_value((*value).clone()).map_err(|_| {
            GatewayError::new(
                ErrorCode::BrokerResponseInvalid,
                "Invalid fake backend fixture JSON shape",
                true,
                Some("Check the fixture JSON structure under broker.fixture_root".into()),
            )
        })
    }

    async fn load_value(
        &self,
        relative_path: &str,
    ) -> Result<Arc<serde_json::Value>, GatewayError> {
        if let Some(value) = self.cached(relative_path) {
            return Ok(value);
        }

        let path = safe_join(&self.root, relative_path)?;
        let raw = tokio::fs::read_to_string(&path).await.map_err(|err| {
            tracing::error!(
                target: "backend.fake",
                error_kind = ?err.kind(),
                "fake backend fixture is missing or unreadable"
            );
            GatewayError::new(
                ErrorCode::BrokerBackendUnavailable,
                "Missing or unreadable fake backend fixture",
                true,
                Some("Check broker.fixture_root and the fixture file permissions".into()),
            )
        })?;

        let value = serde_json::from_str::<serde_json::Value>(&raw).map_err(|err| {
            tracing::error!(
                target: "backend.fake",
                category = ?err.classify(),
                line = err.line(),
                column = err.column(),
                "fake backend fixture JSON is invalid"
            );
            GatewayError::new(
                ErrorCode::BrokerResponseInvalid,
                "Invalid fake backend fixture JSON",
                true,
                Some("Correct the fixture JSON syntax under broker.fixture_root".into()),
            )
        })?;
        let value = Arc::new(value);
        self.cache_value(relative_path, value.clone());
        Ok(value)
    }

    fn cached(&self, relative_path: &str) -> Option<Arc<serde_json::Value>> {
        let cache = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.get(relative_path).cloned()
    }

    fn cache_value(&self, relative_path: &str, value: Arc<serde_json::Value>) {
        let mut cache = self
            .cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(relative_path.to_string(), value);
    }
}

impl PartialEq for FakeFixtureStore {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root
    }
}

impl Eq for FakeFixtureStore {}

#[derive(Clone, Debug, Eq, PartialEq)]
enum FixtureSource {
    Embedded,
    Directory(FakeFixtureStore),
}

/// Fake backend for offline validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FakeBackend {
    fixtures: FixtureSource,
}

impl FakeBackend {
    /// Creates a fake backend rooted at `fixtures`.
    #[must_use]
    pub const fn new(fixtures: FakeFixtureStore) -> Self {
        Self {
            fixtures: FixtureSource::Directory(fixtures),
        }
    }

    /// The CLI demo has no filesystem dependency on a source checkout.
    pub(super) const fn embedded() -> Self {
        Self {
            fixtures: FixtureSource::Embedded,
        }
    }

    async fn load<T: DeserializeOwned>(
        &self,
        filename: &'static str,
        embedded: &'static str,
    ) -> BackendResult<T> {
        match &self.fixtures {
            FixtureSource::Directory(store) => {
                store.load_json(filename).await.map_err(|mut error| {
                    // Only this compile-time filename is safe to show to clients.
                    error.message = format!("{}: {filename}", error.message);
                    error
                })
            }
            FixtureSource::Embedded => serde_json::from_str(embedded).map_err(|_| {
                GatewayError::new(
                    ErrorCode::BrokerResponseInvalid,
                    format!("Invalid embedded demo fixture: {filename}"),
                    false,
                    None,
                )
            }),
        }
    }
}

// One literal selects both the configured file and its compile-time demo copy.
macro_rules! fixture {
    ($backend:expr, $filename:literal) => {
        $backend
            .load(
                $filename,
                include_str!(concat!("../../../tests/fixtures/cpapi/", $filename)),
            )
            .await
    };
}

#[async_trait]
impl IbkrBackend for FakeBackend {
    async fn session_status(&self) -> BackendResult<BrokerSessionStatus> {
        fixture!(self, "session_status_usable.json")
    }

    async fn keepalive(&self) -> BackendResult<BrokerSessionStatus> {
        fixture!(self, "tickle_success.json")
    }

    async fn list_accounts(&self) -> BackendResult<Vec<BrokerAccount>> {
        fixture!(self, "accounts_success.json")
    }

    async fn account_summary(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        validate_account_id(account_id)?;
        fixture!(self, "portfolio_snapshot.json")
    }

    async fn portfolio_snapshot(&self, account_id: &AccountId) -> BackendResult<serde_json::Value> {
        validate_account_id(account_id)?;
        fixture!(self, "portfolio_snapshot.json")
    }

    async fn positions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        validate_account_id(account_id)?;
        fixture!(self, "positions_list.json")
    }

    async fn search_contracts(&self, query: &str) -> BackendResult<Vec<ContractCandidate>> {
        if query == "8314" || query.eq_ignore_ascii_case("IBM") {
            return fixture!(self, "contract_ibm.json");
        }
        if query.eq_ignore_ascii_case("AMBIG") {
            return fixture!(self, "contracts_ambiguous.json");
        }
        fixture!(self, "contracts_search_stock_etf.json")
    }

    async fn resolve_contract(&self, query: &str) -> BackendResult<ContractCandidate> {
        let candidates = self.search_contracts(query).await?;
        super::resolve_unique_contract(candidates)
    }

    async fn market_snapshot(&self, contract_id: &ContractId) -> BackendResult<MarketSnapshot> {
        if contract_id.as_str() == "8314" {
            return fixture!(self, "market_snapshot_ibm.json");
        }
        fixture!(self, "market_snapshot_live.json")
    }

    async fn historical_bars(
        &self,
        request: &HistoricalBarsRequest,
    ) -> BackendResult<Vec<HistoricalBar>> {
        if matches!(request.duration.as_str(), "1m" | "3m" | "2y") && request.bar_size == "1d" {
            match request.contract_id.as_str() {
                "265598" => return fixture!(self, "history_aapl_daily.json"),
                "8314" => return fixture!(self, "history_ibm_daily.json"),
                _ => {}
            }
        }
        fixture!(self, "historical_bars.json")
    }

    async fn orders(&self, account_id: &AccountId) -> BackendResult<Vec<ReadOnlyOrderRecord>> {
        validate_account_id(account_id)?;
        fixture!(self, "orders_list.json")
    }

    async fn order_status(
        &self,
        account_id: &AccountId,
        _order_lookup_id: &str,
    ) -> BackendResult<ReadOnlyOrderRecord> {
        validate_account_id(account_id)?;
        fixture!(self, "order_status.json")
    }

    async fn executions(&self, account_id: &AccountId) -> BackendResult<Vec<serde_json::Value>> {
        validate_account_id(account_id)?;
        fixture!(self, "executions_list.json")
    }

    async fn pnl_daily(&self, account_id: &AccountId) -> BackendResult<PnlSnapshot> {
        validate_account_id(account_id)?;
        fixture!(self, "pnl_daily.json")
    }

    async fn pnl_realtime(&self, account_id: &AccountId) -> BackendResult<PnlRealtime> {
        validate_account_id(account_id)?;
        fixture!(self, "pnl_realtime.json")
    }

    async fn orders_history(&self, request: &OrdersHistoryRequest) -> BackendResult<OrdersHistory> {
        validate_account_id(&request.account_id)?;
        fixture!(self, "orders_history.json")
    }

    async fn account_metadata(
        &self,
        account_id: &AccountId,
    ) -> BackendResult<AccountCapabilityProfile> {
        validate_account_id(account_id)?;
        fixture!(self, "account_metadata.json")
    }

    async fn options_chain(&self, symbol: &str) -> BackendResult<OptionChain> {
        validate_text("symbol", symbol)?;
        fixture!(self, "options_chain.json")
    }

    async fn option_greeks(&self, contract_id: &ContractId) -> BackendResult<OptionGreeks> {
        if contract_id.as_str() == "700002" {
            return fixture!(self, "option_greeks_put.json");
        }
        fixture!(self, "option_greeks.json")
    }

    async fn market_depth(&self, _contract_id: &ContractId) -> BackendResult<MarketDepth> {
        fixture!(self, "market_depth.json")
    }

    async fn scanner_run(&self, scanner_code: &str) -> BackendResult<ScannerRun> {
        validate_text("scanner_code", scanner_code)?;
        fixture!(self, "scanner_run.json")
    }

    async fn news_list(&self, symbol: &str) -> BackendResult<NewsList> {
        validate_text("symbol", symbol)?;
        fixture!(self, "news_list.json")
    }

    async fn news_article(&self, article_id: &str) -> BackendResult<NewsArticle> {
        validate_text("article_id", article_id)?;
        fixture!(self, "news_article.json")
    }

    async fn fundamentals_get(&self, symbol: &str) -> BackendResult<FundamentalsReport> {
        validate_text("symbol", symbol)?;
        fixture!(self, "fundamentals_get.json")
    }

    async fn market_session(&self, exchange: &str) -> BackendResult<MarketSession> {
        validate_text("exchange", exchange)?;
        fixture!(self, "market_session.json")
    }

    async fn market_holidays(&self, exchange: &str) -> BackendResult<MarketHolidays> {
        validate_text("exchange", exchange)?;
        fixture!(self, "market_holidays.json")
    }

    async fn currency_rate(&self, base: &str, quote: &str) -> BackendResult<CurrencyRate> {
        validate_text("base", base)?;
        validate_text("quote", quote)?;
        fixture!(self, "currency_rate.json")
    }

    async fn transfer_history(&self, account_id: &AccountId) -> BackendResult<TransferHistory> {
        validate_account_id(account_id)?;
        fixture!(self, "transfer_history.json")
    }
}

fn validate_account_id(account_id: &AccountId) -> Result<(), GatewayError> {
    if account_id.as_str().is_empty() {
        Err(GatewayError::new(
            ErrorCode::InputMissingAccount,
            "Account id is required",
            false,
            Some("Select one account explicitly".to_string()),
        ))
    } else {
        Ok(())
    }
}

fn validate_text(label: &str, value: &str) -> Result<(), GatewayError> {
    if value.trim().is_empty() {
        Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            format!("{label} is required"),
            false,
            Some("Provide a non-empty MCP argument".to_string()),
        ))
    } else {
        Ok(())
    }
}

/// Joins a fixture-relative path onto `root`, refusing absolute paths,
/// drive-relative paths, and any path component that would escape the root.
///
/// Mitigates review finding H-2 (2026-05-17): the fixture root is supplied via
/// configuration and may contain attacker-controlled relative segments.
fn safe_join(root: &Path, relative_path: &str) -> Result<PathBuf, GatewayError> {
    let candidate = Path::new(relative_path);
    for component in candidate.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GatewayError::new(
                    ErrorCode::BrokerResponseInvalid,
                    "Fake backend fixture path must be relative and within the root",
                    false,
                    Some(
                        "Use a fixture name without absolute prefixes or parent segments"
                            .to_string(),
                    ),
                ));
            }
        }
    }
    Ok(root.join(candidate))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn demo_distinguishes_contracts_while_preserving_the_default_history()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{ContractId, FakeBackend, HistoricalBarsRequest, IbkrBackend};
        let demo = FakeBackend::embedded();
        let ibm = ContractId::from_static("8314");
        assert_eq!(demo.resolve_contract("IBM").await?.contract_id, ibm);
        assert_eq!(demo.market_snapshot(&ibm).await?.contract_id, ibm);
        let option = ContractId::from_static("700002");
        assert_eq!(demo.option_greeks(&option).await?.contract_id, option);
        let mut request = HistoricalBarsRequest {
            contract_id: ibm,
            duration: "1m".into(),
            bar_size: "1d".into(),
            outside_regular_trading_hours: false,
        };
        let ibm_bars = demo.historical_bars(&request).await?;
        request.contract_id = ContractId::from_static("265598");
        assert_ne!(demo.historical_bars(&request).await?, ibm_bars);
        request.bar_size = "1min".into();
        assert_eq!(demo.historical_bars(&request).await?.len(), 1);
        Ok(())
    }

    use super::safe_join;
    use crate::internal::domain::ErrorCode;
    use std::path::Path;

    #[tokio::test]
    async fn malformed_embedded_fixtures_do_not_leak_input_and_ambiguous_searches_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{FakeBackend, IbkrBackend};
        let demo = FakeBackend::embedded();
        assert!(demo.market_policy().is_none());
        let err = demo
            .load::<u32>("sample.json", "private-bad-json")
            .await
            .err()
            .ok_or("invalid fixture accepted")?;
        assert_eq!(err.code, ErrorCode::BrokerResponseInvalid);
        assert!(err.message.contains("sample.json"));
        assert!(!format!("{err:?}").contains("private-"));
        let first = demo.resolve_contract("AAPL").await?;
        let second = demo.resolve_contract("IBM").await?;
        let result = crate::internal::backend::resolve_unique_contract([first, second]);
        assert!(matches!(result,Err(error) if error.code == ErrorCode::InputAmbiguousContract));
        Ok(())
    }

    #[test]
    fn rejects_parent_dir_components() {
        assert!(
            matches!(safe_join(Path::new("/srv/fixtures"), "../../etc/passwd"), Err(e) if e.code == ErrorCode::BrokerResponseInvalid)
        );
    }

    #[test]
    fn rejects_absolute_relative_path() {
        assert!(
            matches!(safe_join(Path::new("/srv/fixtures"), "/etc/passwd"), Err(e) if e.code == ErrorCode::BrokerResponseInvalid)
        );
    }

    #[test]
    fn accepts_simple_filename() {
        let joined = safe_join(Path::new("/srv/fixtures"), "accounts_success.json");
        assert!(joined.is_ok());
    }

    #[test]
    fn accepts_nested_normal_components() {
        let joined = safe_join(Path::new("/srv/fixtures"), "v1/accounts.json");
        assert!(joined.is_ok());
    }

    #[test]
    fn rejects_embedded_parent_segment() {
        assert!(
            matches!(safe_join(Path::new("/srv/fixtures"), "v1/../../../etc/passwd"), Err(e) if e.code == ErrorCode::BrokerResponseInvalid)
        );
    }

    #[test]
    #[allow(clippy::panic)] // Test deliberately poisons the lock via panic.
    fn fixture_cache_survives_lock_poisoning() {
        use super::FakeFixtureStore;
        use std::sync::Arc;
        use std::thread;

        let store = FakeFixtureStore::new("/tmp/ibkr-agent-gateway/fixtures");

        // Pre-populate the cache so we can observe survival across the poison.
        store.cache_value("pre-poison.json", Arc::new(serde_json::Value::Bool(true)));

        // Deliberately poison the RwLock by panicking while holding the
        // write guard from another thread. `JoinHandle::join` returns `Err`
        // when the thread panicked; we ignore that.
        let poisoner_store = store.clone();
        let _ = thread::spawn(move || {
            let _guard = poisoner_store
                .cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("intentional poison for test");
        })
        .join();

        // Both read and write paths must still work after poisoning.
        let cached = store.cached("pre-poison.json");
        assert!(cached.is_some(), "cached entry must survive poison");

        store.cache_value("post-poison.json", Arc::new(serde_json::Value::Bool(false)));
        let cached_after = store.cached("post-poison.json");
        assert!(cached_after.is_some(), "writes must succeed after poison");
    }
}
