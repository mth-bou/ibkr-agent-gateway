//! Client Portal Gateway HTTP client.

#[path = "batch.rs"]
mod batch;
#[path = "events.rs"]
pub(crate) mod events;
#[path = "order_impact.rs"]
mod order_impact;

use super::models::{
    CpapiAccountsResponse, CpapiContractsResponse, CpapiExecutionsResponse,
    CpapiHistoricalBarsResponse, CpapiJsonResponse, CpapiMarketSnapshotResponse,
    CpapiOrdersHistoryResponse, CpapiOrdersResponse, CpapiPnlResponse, CpapiSessionResponse,
    CpapiTickleResponse,
};
use crate::internal::config::{validate_client_portal_url, validation::is_loopback};
use crate::internal::domain::{ErrorCode, GatewayError};
use std::path::Path;
use std::time::Duration as StdDuration;
use url::Url;

const DEFAULT_HTTP_TIMEOUT: StdDuration = StdDuration::from_secs(10);
const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;

fn local_ca_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Invalid Client Portal loopback CA file",
        false,
        Some("Set broker.local_ca_file or IBKR_CPAPI_LOCAL_CA_FILE to a readable PEM CA bundle (up to 64 KiB)".into()),
    )
}

fn with_local_ca(
    builder: reqwest::ClientBuilder,
    path: &Path,
) -> Result<reqwest::ClientBuilder, GatewayError> {
    use std::io::Read;
    const MAX_PEM_BYTES: usize = 64 * 1024;
    let file = std::fs::File::open(path).map_err(|_| local_ca_error())?;
    let mut pem = Vec::new();
    file.take((MAX_PEM_BYTES + 1) as u64)
        .read_to_end(&mut pem)
        .map_err(|_| local_ca_error())?;
    if pem.len() > MAX_PEM_BYTES {
        return Err(local_ca_error());
    }
    let roots = reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| local_ca_error())?;
    if roots.is_empty() {
        return Err(local_ca_error());
    }
    // A configured private CA replaces public roots for this loopback client only.
    Ok(roots.into_iter().fold(
        builder.tls_built_in_root_certs(false),
        reqwest::ClientBuilder::add_root_certificate,
    ))
}

/// Client Portal Gateway HTTP client.
#[derive(Clone)]
pub struct ClientPortalClient {
    base_url: Url,
    http: reqwest::Client,
    timeout: StdDuration,
    max_body_bytes: usize,
}

impl ClientPortalClient {
    /// Creates a CPAPI client.
    pub fn new(base_url: Url, verify_tls: bool) -> Result<Self, GatewayError> {
        Self::with_local_ca_file(base_url, verify_tls, None)
    }

    /// An explicit loopback CA takes precedence over the environment.
    pub(crate) fn with_local_ca_file(
        base_url: Url,
        verify_tls: bool,
        path: Option<&Path>,
    ) -> Result<Self, GatewayError> {
        Self::build(
            base_url,
            verify_tls,
            DEFAULT_HTTP_TIMEOUT,
            DEFAULT_MAX_BODY_BYTES,
            path,
        )
    }

    /// Creates a CPAPI client with an explicit request and connect timeout.
    pub fn with_timeout(
        base_url: Url,
        verify_tls: bool,
        timeout: StdDuration,
    ) -> Result<Self, GatewayError> {
        Self::with_limits(base_url, verify_tls, timeout, DEFAULT_MAX_BODY_BYTES)
    }

    /// Creates a CPAPI client with explicit timeout and response body limit.
    pub fn with_limits(
        base_url: Url,
        verify_tls: bool,
        timeout: StdDuration,
        max_body_bytes: usize,
    ) -> Result<Self, GatewayError> {
        Self::build(base_url, verify_tls, timeout, max_body_bytes, None)
    }

    fn build(
        base_url: Url,
        verify_tls: bool,
        timeout: StdDuration,
        max_body_bytes: usize,
        local_ca_file: Option<&Path>,
    ) -> Result<Self, GatewayError> {
        validate_client_portal_url(&base_url, verify_tls)?;

        let https = base_url.scheme() == "https";
        let loopback = is_loopback(&base_url);
        if local_ca_file.is_some() && !(loopback && https) {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "broker.local_ca_file requires a loopback HTTPS Client Portal Gateway",
                false,
                Some("Use a local HTTPS base URL or remove broker.local_ca_file".into()),
            ));
        }
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // A connect error must describe the first and only dispatch attempt.
            .retry(reqwest::retry::never())
            .https_only(https)
            .timeout(timeout)
            .connect_timeout(timeout);
        if loopback {
            builder = builder.no_proxy();
            if https {
                let env_file = std::env::var_os("IBKR_CPAPI_LOCAL_CA_FILE");
                if let Some(path) = local_ca_file.or_else(|| env_file.as_deref().map(Path::new)) {
                    builder = with_local_ca(builder, path)?;
                }
            }
        }
        let http = builder.build().map_err(|_| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Unable to initialize Client Portal Gateway HTTP client",
                true,
                Some("Check Client Portal Gateway HTTP client configuration".to_string()),
            )
        })?;
        Ok(Self {
            base_url,
            http,
            timeout,
            max_body_bytes,
        })
    }

    pub(super) fn ticket_namespace(&self) -> &str {
        self.base_url.as_str()
    }

    /// Calls the session status endpoint family.
    pub async fn session_status(&self) -> Result<CpapiSessionResponse, GatewayError> {
        self.post_json(&["iserver", "auth", "status"], &serde_json::json!({}))
            .await
    }

    /// Calls the keepalive endpoint family.
    pub async fn tickle(&self) -> Result<CpapiTickleResponse, GatewayError> {
        let response: serde_json::Value =
            self.post_json(&["tickle"], &serde_json::json!({})).await?;
        let status: CpapiSessionResponse = serde_json::from_value(
            response
                .pointer("/iserver/authStatus")
                .cloned()
                .ok_or_else(invalid_broker_response)?,
        )
        .map_err(map_json_error)?;
        Ok(CpapiTickleResponse {
            ok: status.authenticated
                && status.competing != Some(true)
                && status.connected != Some(false),
            message: None,
        })
    }

    /// Calls the account discovery endpoint family.
    pub async fn accounts(&self) -> Result<CpapiAccountsResponse, GatewayError> {
        let accounts = self.get_json(&["portfolio", "accounts"], &[]).await?;
        Ok(CpapiAccountsResponse { accounts })
    }

    /// The ledger requires account discovery in the same authenticated session.
    pub(crate) async fn ledger(
        &self,
        account: &crate::internal::domain::AccountId,
    ) -> Result<serde_json::Value, GatewayError> {
        if !self
            .accounts()
            .await?
            .accounts
            .iter()
            .any(|a| a.account_id == account.as_str())
        {
            return Err(GatewayError::new(
                ErrorCode::InputUnauthorizedAccount,
                "The selected account is unavailable",
                false,
                None,
            ));
        }
        self.get_json(&["portfolio", account.as_str(), "ledger"], &[])
            .await
    }

    /// Calls the account summary endpoint family.
    pub async fn account_summary(
        &self,
        account_id: &str,
    ) -> Result<CpapiJsonResponse, GatewayError> {
        let value = self
            .get_json(&["portfolio", account_id, "summary"], &[])
            .await?;
        Ok(CpapiJsonResponse { value })
    }

    /// Calls the positions endpoint family.
    pub async fn positions(&self, account_id: &str) -> Result<CpapiJsonResponse, GatewayError> {
        let mut positions = Vec::new();
        // Never silently return a truncated portfolio if the broker fails to terminate paging.
        for page in 0..100 {
            let page = page.to_string();
            let batch: Vec<serde_json::Value> = self
                .get_json(&["portfolio", account_id, "positions", &page], &[])
                .await?;
            let complete = batch.len() < 100;
            positions.extend(batch);
            if complete {
                return Ok(CpapiJsonResponse {
                    value: serde_json::Value::Array(positions),
                });
            }
        }
        Err(invalid_broker_response())
    }

    /// Calls the portfolio snapshot endpoint family.
    pub async fn portfolio_snapshot(
        &self,
        account_id: &str,
    ) -> Result<CpapiJsonResponse, GatewayError> {
        let summary = self.account_summary(account_id).await?.value;
        let positions = self.positions(account_id).await?.value;
        Ok(CpapiJsonResponse {
            value: serde_json::json!({ "account_id": account_id, "summary": summary, "positions": positions }),
        })
    }

    /// Calls the contract search endpoint family.
    pub async fn contracts_search(
        &self,
        query: &str,
    ) -> Result<CpapiContractsResponse, GatewayError> {
        tokio::time::timeout(self.timeout, self.search_with_details(query))
            .await
            .map_err(|_| {
                GatewayError::new(
                    ErrorCode::BrokerBackendUnavailable,
                    "Contract search deadline expired",
                    true,
                    None,
                )
            })?
    }

    async fn search_with_details(
        &self,
        query: &str,
    ) -> Result<CpapiContractsResponse, GatewayError> {
        use super::mapper::{invalid_wire_response, wire_id};
        use futures_util::{StreamExt, TryStreamExt, stream};
        let hits: Vec<serde_json::Value> = self
            .get_json(&["iserver", "secdef", "search"], &[("symbol", query)])
            .await?;
        if hits.len() > 50 {
            return Err(invalid_wire_response());
        }
        let mut stocks = Vec::new();
        for hit in hits {
            let stock = hit["secType"].as_str() == Some("STK")
                || hit["sections"].as_array().is_some_and(|sections| {
                    sections
                        .iter()
                        .any(|section| section["secType"].as_str() == Some("STK"))
                });
            if !stock {
                continue;
            }
            let contract_id = wire_id(&hit["conid"]).ok_or_else(invalid_wire_response)?;
            stocks.push((hit, contract_id));
        }
        // Pace detail calls, overlap slow responses, preserve search order.
        let mut cadence = tokio::time::interval(StdDuration::from_millis(125));
        cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut candidates: Vec<_> = stream::unfold(
            (stocks.into_iter(), cadence),
            |(mut stocks, mut cadence)| async move {
                let item = stocks.next()?;
                cadence.tick().await;
                Some((item, (stocks, cadence)))
            },
        )
        .map(|(hit, contract_id)| async move {
            let details = self.contract_info(&contract_id).await?;
            let currency = self.contract_currency_from(&details)?;
            Ok::<_, GatewayError>(super::models::CpapiContractCandidate {
                contract_id,
                symbol: hit["symbol"]
                    .as_str()
                    .ok_or_else(invalid_wire_response)?
                    .to_string(),
                description: hit["companyName"].as_str().map(str::to_string),
                // IBKR classifies both stocks and ETFs as STK here.
                asset_class: "stock".to_string(),
                exchange: details["exchange"].as_str().map(str::to_string),
                currency: currency.as_str().to_string(),
                is_unique_match: false,
            })
        })
        .buffered(4)
        .try_collect()
        .await?;
        if candidates.len() == 1 {
            candidates[0].is_unique_match = true;
        }
        Ok(candidates)
    }

    async fn contract_info(&self, contract_id: &str) -> Result<serde_json::Value, GatewayError> {
        let value: serde_json::Value = self
            .get_json(&["iserver", "contract", contract_id, "info"], &[])
            .await?;
        let id = value
            .get("con_id")
            .or_else(|| value.get("conid"))
            .and_then(super::mapper::wire_id);
        if id.as_deref() != Some(contract_id) {
            return Err(invalid_broker_response());
        }
        Ok(value)
    }

    fn contract_currency_from(
        &self,
        value: &serde_json::Value,
    ) -> Result<crate::internal::domain::CurrencyCode, GatewayError> {
        value["currency"]
            .as_str()
            .and_then(crate::internal::domain::CurrencyCode::new)
            .ok_or_else(invalid_broker_response)
    }

    async fn initialize_trading(&self) -> Result<serde_json::Value, GatewayError> {
        self.get_json(&["iserver", "accounts"], &[]).await
    }

    /// Requests explicit numbered quote fields and preserves broker source time.
    pub async fn market_snapshot(
        &self,
        contract_id: &str,
    ) -> Result<CpapiMarketSnapshotResponse, GatewayError> {
        self.snapshot_with_deadline(async {
            self.initialize_trading().await?;
            let details = self.contract_info(contract_id).await?;
            let currency = self.contract_currency_from(&details)?;
            let rows = self.snapshot_rows(&[contract_id], "31,84,86,6509").await?;
            let value = serde_json::Value::Array(rows);
            let snapshot = super::mapper::map_market_snapshot(&value, contract_id, currency)?;
            serde_json::to_value(snapshot).map_err(map_json_error)
        })
        .await
    }

    /// Requests historical bars during regular trading hours.
    pub async fn historical_bars(
        &self,
        contract_id: &str,
        duration: &str,
        bar_size: &str,
    ) -> Result<CpapiHistoricalBarsResponse, GatewayError> {
        self.historical_bars_with_rth(contract_id, duration, bar_size, false)
            .await
    }

    /// Requests historical bars while honoring the outside regular-hours option.
    pub async fn historical_bars_with_rth(
        &self,
        contract_id: &str,
        duration: &str,
        bar_size: &str,
        outside_rth: bool,
    ) -> Result<CpapiHistoricalBarsResponse, GatewayError> {
        self.initialize_trading().await?;
        let details = self.contract_info(contract_id).await?;
        let currency = self.contract_currency_from(&details)?;
        let duration = normalize_history_size(duration)?;
        let bar_size = normalize_history_size(bar_size)?;
        let value: serde_json::Value = self
            .get_json(
                &["iserver", "marketdata", "history"],
                &[
                    ("conid", contract_id),
                    ("period", &duration),
                    ("bar", &bar_size),
                    ("outsideRth", if outside_rth { "true" } else { "false" }),
                ],
            )
            .await?;
        let bars = super::mapper::map_historical_bars(&value, currency)?;
        serde_json::to_value(bars).map_err(map_json_error)
    }

    /// Calls the orders endpoint family.
    pub async fn orders(&self, account_id: &str) -> Result<CpapiOrdersResponse, GatewayError> {
        self.require_selected_account(account_id).await?;
        let value: serde_json::Value = self
            .get_json(&["iserver", "account", "orders"], &[])
            .await?;
        if value["snapshot"] != true {
            return Err(GatewayError::new(
                ErrorCode::BrokerCapabilityUnavailable,
                "Broker order snapshot is not ready",
                true,
                Some("Retry after the broker order pre-flight completes".to_string()),
            ));
        }
        let rows = value["orders"]
            .as_array()
            .ok_or_else(invalid_broker_response)?;
        if rows.len() >= 1000 {
            return Err(invalid_broker_response());
        }
        let mut orders = Vec::new();
        for row in rows {
            let account = row["acct"].as_str().ok_or_else(invalid_broker_response)?;
            if account == account_id {
                orders.push(super::mapper::map_order(row, account_id)?);
            }
        }
        serde_json::to_value(orders).map_err(map_json_error)
    }

    async fn require_selected_account(&self, account_id: &str) -> Result<(), GatewayError> {
        let context = self.initialize_trading().await?;
        if context["selectedAccount"].as_str() != Some(account_id) {
            return Err(GatewayError::new(ErrorCode::BrokerCapabilityUnavailable,"Requested account is not the broker's selected account",false,Some("Select this account manually in the broker session before reading orders or executions".to_string())));
        }
        Ok(())
    }

    /// Reads recent trades for the broker's selected account (today and six previous days).
    pub async fn executions(
        &self,
        account_id: &str,
    ) -> Result<CpapiExecutionsResponse, GatewayError> {
        use super::mapper::{wire_decimal, wire_id, wire_timestamp};
        self.require_selected_account(account_id).await?;
        let rows: Vec<serde_json::Value> = self
            .get_json(&["iserver", "account", "trades"], &[])
            .await?;
        let mut currencies: std::collections::HashMap<
            String,
            crate::internal::domain::CurrencyCode,
        > = std::collections::HashMap::new();
        let mut trades = Vec::new();
        for row in rows {
            let account = row["account"]
                .as_str()
                .ok_or_else(invalid_broker_response)?;
            if account != account_id {
                continue;
            }
            let conid = wire_id(&row["conid"]).ok_or_else(invalid_broker_response)?;
            let currency = if let Some(currency) = currencies.get(&conid) {
                currency.clone()
            } else {
                let currency = self.contract_currency_from(&self.contract_info(&conid).await?)?;
                currencies.insert(conid.clone(), currency.clone());
                currency
            };
            let timestamp = wire_timestamp(
                row["trade_time_r"]
                    .as_i64()
                    .ok_or_else(invalid_broker_response)?,
            )?;
            trades.push(serde_json::json!({
                "execution_id": row["execution_id"].as_str().ok_or_else(invalid_broker_response)?,
                "account_id": account_id,
                "contract_id": conid,
                "client_order_id": row["order_ref"].as_str(),
                "quantity": wire_decimal(&row["size"] )?.to_string(),
                "price": wire_decimal(&row["price"] )?.to_string(),
                "currency": currency.as_str(),
                "executed_at": timestamp.format(&time::format_description::well_known::Rfc3339).map_err(|_| invalid_broker_response())?,
            }));
        }
        Ok(serde_json::Value::Array(trades))
    }

    /// Refuses: partitioned PnL does not provide the daily realized/period contract required here.
    pub async fn pnl_daily(&self, _account_id: &str) -> Result<CpapiPnlResponse, GatewayError> {
        Err(unsupported_capability("pnl_daily"))
    }

    /// Refuses until the partitioned PnL response is explicitly mapped to the domain contract.
    pub async fn pnl_realtime(&self, _account_id: &str) -> Result<CpapiPnlResponse, GatewayError> {
        Err(unsupported_capability("pnl_realtime"))
    }

    /// Refuses: today's live-order snapshot is not arbitrary bounded order history.
    pub async fn orders_history(
        &self,
        _account_id: &str,
        _limit: u32,
        _from_unix: Option<i64>,
        _to_unix: Option<i64>,
    ) -> Result<CpapiOrdersHistoryResponse, GatewayError> {
        Err(unsupported_capability("orders_history"))
    }

    /// Calls the safe account metadata endpoint family.
    pub async fn account_metadata(
        &self,
        account_id: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        use crate::internal::domain::{
            AccountCapabilityProfile, AccountId, AccountMarginProfile, AccountMode,
        };
        let accounts = self.accounts().await?;
        if !accounts
            .accounts
            .iter()
            .any(|account| account.account_id == account_id)
        {
            return Err(invalid_broker_response());
        }
        let value: serde_json::Value = self
            .get_json(&["portfolio", account_id, "meta"], &[])
            .await?;
        if value["accountId"].as_str() != Some(account_id) {
            return Err(invalid_broker_response());
        }
        let margin_profile = match value["tradingType"].as_str() {
            Some("CASH") => AccountMarginProfile::Cash,
            Some("MARGIN" | "MARGN" | "PMRGN") => AccountMarginProfile::Margin,
            _ => AccountMarginProfile::Unknown,
        };
        let profile = AccountCapabilityProfile {
            account_id: AccountId::new(account_id).ok_or_else(invalid_broker_response)?,
            // No paper/live attestation or product/shorting permissions are provided here.
            account_mode: AccountMode::Unknown,
            base_currency: value["currency"]
                .as_str()
                .and_then(crate::internal::domain::CurrencyCode::new),
            margin_profile,
            product_permissions: Vec::new(),
            option_level: None,
            shorting_allowed: None,
            pdt_status: None,
            gfv_status: None,
            restrictions: if value["noClientTrading"] == true {
                vec!["client_trading_disabled".to_string()]
            } else {
                Vec::new()
            },
            metadata_redacted: true,
        };
        serde_json::to_value(profile).map_err(map_json_error)
    }

    /// Refuses until the search/strikes/secdef-info option discovery workflow is implemented.
    pub async fn options_chain(&self, _symbol: &str) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("options_chain"))
    }

    /// Calls an option greek snapshot endpoint family.
    pub async fn option_greeks(
        &self,
        contract_id: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        self.snapshot_with_deadline(async {
            self.initialize_trading().await?;
            let rows = self
                .snapshot_rows(&[contract_id], "7308,7309,7310,7311,7633,6509")
                .await?;
            let value = serde_json::Value::Array(rows);
            serde_json::to_value(super::mapper::map_option_greeks(&value, contract_id)?)
                .map_err(map_json_error)
        })
        .await
    }

    /// Refuses: no documented HTTP market-depth adapter is implemented.
    pub async fn market_depth(
        &self,
        _contract_id: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("market_depth"))
    }

    /// Refuses: scanner POST needs instrument/location parameters absent from this interface.
    pub async fn scanner_run(
        &self,
        _scanner_code: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("scanner_run"))
    }

    /// Refuses: no documented news-list adapter is implemented.
    pub async fn news_list(&self, _symbol: &str) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("news_list"))
    }

    /// Refuses: no documented article adapter is implemented.
    pub async fn news_article(&self, _article_id: &str) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("news_article"))
    }

    /// Refuses: no documented fundamental-report adapter is implemented.
    pub async fn fundamentals_get(&self, _symbol: &str) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("fundamentals_get"))
    }

    /// Refuses: the broker contract schedule cannot be resolved from an exchange alone.
    pub async fn market_session(&self, _exchange: &str) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("market_session"))
    }

    /// Refuses: no documented exchange-holiday adapter is implemented.
    pub async fn market_holidays(
        &self,
        _exchange: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("market_holidays"))
    }

    /// Calls a currency-rate endpoint family.
    pub async fn currency_rate(
        &self,
        base: &str,
        quote: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        use crate::internal::domain::{CurrencyCode, CurrencyRate};
        let base = CurrencyCode::new(base).ok_or_else(invalid_endpoint)?;
        let quote = CurrencyCode::new(quote).ok_or_else(invalid_endpoint)?;
        let value: serde_json::Value = self
            .get_json(
                &["iserver", "exchangerate"],
                &[("source", base.as_str()), ("target", quote.as_str())],
            )
            .await?;
        let rate = super::mapper::wire_decimal(&value["rate"])?;
        if rate <= rust_decimal::Decimal::ZERO {
            return Err(invalid_broker_response());
        }
        serde_json::to_value(CurrencyRate { base, quote, rate }).map_err(map_json_error)
    }

    /// Refuses: no documented transfer-history adapter is implemented.
    pub async fn transfer_history(
        &self,
        _account_id: &str,
    ) -> Result<serde_json::Value, GatewayError> {
        Err(unsupported_capability("transfer_history"))
    }

    /// Posts a JSON body to a path and decodes the JSON response.
    pub async fn post_json<T, B>(&self, path_segments: &[&str], body: &B) -> Result<T, GatewayError>
    where
        T: serde::de::DeserializeOwned,
        B: serde::Serialize + ?Sized,
    {
        let request = self.json_post(path_segments, body)?;
        self.send_json(request, map_transport_error).await
    }

    pub(super) async fn post_order(
        &self,
        path_segments: &[&str],
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, GatewayError> {
        let request = self.json_post(path_segments, body)?;
        self.send_json(request, map_order_send_error).await
    }

    fn json_post<B: serde::Serialize + ?Sized>(
        &self,
        path_segments: &[&str],
        body: &B,
    ) -> Result<reqwest::RequestBuilder, GatewayError> {
        let url = self.endpoint(path_segments, &[])?;
        Ok(self
            .http
            .post(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(body))
    }

    /// Deletes a path and decodes the JSON response.
    pub async fn delete_json<T>(&self, path_segments: &[&str]) -> Result<T, GatewayError>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = self.endpoint(path_segments, &[])?;
        let request = self
            .http
            .delete(url)
            .header(reqwest::header::ACCEPT, "application/json");
        self.send_json(request, map_order_send_error).await
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path_segments: &[&str],
        query_pairs: &[(&str, &str)],
    ) -> Result<T, GatewayError> {
        let url = self.endpoint(path_segments, query_pairs)?;

        self.get_json_url(url).await
    }

    async fn get_json_url<T: serde::de::DeserializeOwned>(
        &self,
        url: Url,
    ) -> Result<T, GatewayError> {
        let request = self.http.get(url);
        self.send_json(request, map_transport_error).await
    }

    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        on_send_error: fn(reqwest::Error) -> GatewayError,
    ) -> Result<T, GatewayError> {
        let mut response = request.send().await.map_err(on_send_error)?;
        if !response.status().is_success() {
            return Err(map_status_error(response.status()));
        }

        // This client never requests byte ranges. A fragment may parse as a
        // standalone JSON value but cannot establish a full snapshot or receipt.
        if response.status() == reqwest::StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE)
        {
            return Err(invalid_broker_response());
        }

        if response
            .content_length()
            .is_some_and(|length| length > self.max_body_bytes as u64)
        {
            return Err(map_body_too_large());
        }

        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_transport_error)? {
            if body.len().saturating_add(chunk.len()) > self.max_body_bytes {
                return Err(map_body_too_large());
            }
            body.extend_from_slice(&chunk);
        }

        serde_json::from_slice(&body).map_err(map_json_error)
    }

    fn endpoint(
        &self,
        path_segments: &[&str],
        query_pairs: &[(&str, &str)],
    ) -> Result<Url, GatewayError> {
        let mut url = self.base_url.clone();
        url.set_query(None);
        url.set_fragment(None);
        {
            let mut segments = url.path_segments_mut().map_err(|_| invalid_endpoint())?;
            segments.pop_if_empty();
            for segment in path_segments {
                segments.push(validate_path_segment(segment)?);
            }
        }
        if !query_pairs.is_empty() {
            let mut query = url.query_pairs_mut();
            for (key, value) in query_pairs {
                query.append_pair(validate_query_key(key)?, validate_query_value(value)?);
            }
        }
        Ok(url)
    }
}

fn unsupported_capability(capability: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerCapabilityUnavailable,
        format!("{capability} has no implemented Client Portal broker contract"),
        false,
        Some(
            "Use a supported broker capability; fake fixtures do not establish live support"
                .to_string(),
        ),
    )
}

fn normalize_history_size(value: &str) -> Result<String, GatewayError> {
    let compact: String = value
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let compact = compact.replace("mins", "min");
    if compact.is_empty()
        || !compact.chars().next().is_some_and(|ch| ch.is_ascii_digit())
        || !compact.chars().all(|ch| ch.is_ascii_alphanumeric())
    {
        return Err(invalid_endpoint());
    }
    Ok(compact)
}

fn validate_path_segment(value: &str) -> Result<&str, GatewayError> {
    if value.is_empty()
        || value.trim() != value
        || value
            .chars()
            .any(|ch| ch.is_ascii_control() || matches!(ch, '/' | '?' | '#'))
    {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

fn validate_query_key(value: &str) -> Result<&str, GatewayError> {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_ascii_control() || matches!(ch, '&' | '=' | '?' | '#'))
    {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

fn validate_query_value(value: &str) -> Result<&str, GatewayError> {
    if value.is_empty() || value.chars().any(|ch| ch.is_ascii_control()) {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

fn invalid_endpoint() -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Invalid Client Portal Gateway endpoint URL",
        false,
        Some("Use valid broker identifiers and base URL".to_string()),
    )
}

fn map_order_send_error(error: reqwest::Error) -> GatewayError {
    if error.is_connect() && !error.is_timeout() {
        return GatewayError::new(
            ErrorCode::BrokerRequestNotSent,
            "Client Portal connection failed before sending the order request",
            true,
            Some("Check Client Portal connectivity before retrying".into()),
        );
    }
    map_transport_error(error)
}

fn map_transport_error(_error: reqwest::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "Client Portal Gateway is unavailable",
        true,
        Some("Start or check Client Portal Gateway".to_string()),
    )
}

fn map_status_error(status: reqwest::StatusCode) -> GatewayError {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        GatewayError::new(
            ErrorCode::BrokerSessionRequired,
            "Broker session requires manual authentication",
            true,
            Some("Complete broker login manually".to_string()),
        )
    } else {
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "Client Portal Gateway returned an unavailable status",
            true,
            Some("Check Client Portal Gateway status".to_string()),
        )
    }
}

fn map_json_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response could not be mapped safely",
        true,
        Some("Retry or inspect broker response safely".to_string()),
    )
}

fn invalid_broker_response() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response is incomplete or invalid",
        true,
        Some("Retry or inspect broker response safely".to_string()),
    )
}

fn map_body_too_large() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response exceeded the configured size limit",
        true,
        Some("Retry or inspect broker response size safely".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::ClientPortalClient;
    use url::Url;

    fn client() -> Result<ClientPortalClient, Box<dyn std::error::Error>> {
        Ok(ClientPortalClient::new(
            Url::parse("https://localhost:5000/v1/api/")?,
            true,
        )?)
    }

    #[test]
    fn loopback_ca_requires_a_readable_bounded_certificate_bundle()
    -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("ibkr-ca-{}.pem", uuid::Uuid::new_v4()));
        let url = Url::parse("https://localhost:5000/v1/api/")?;
        let client = || ClientPortalClient::with_local_ca_file(url.clone(), true, Some(&path));
        assert!(client().is_err());
        std::fs::write(&path, "no certificates")?;
        assert!(client().is_err());
        let pem = include_bytes!("../../../tests/fixtures/loopback-ca.pem");
        std::fs::write(&path, pem.repeat(1 + 65536 / pem.len()))?;
        assert!(client().is_err());
        std::fs::write(&path, pem)?;
        client()?;
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn configured_ca_only_accepts_verified_https_loopback_connections()
    -> Result<(), Box<dyn std::error::Error>> {
        let ca =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/loopback-ca.pem");
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            let url = Url::parse(&format!("https://{host}:5000/v1/api/"))?;
            ClientPortalClient::with_local_ca_file(url.clone(), true, Some(&ca))?;
            assert!(ClientPortalClient::with_local_ca_file(url, false, Some(&ca)).is_err());
        }
        for base_url in [
            "http://localhost:5000/v1/api/",
            "https://gateway.example.invalid/v1/api/",
        ] {
            let url = Url::parse(base_url)?;
            ClientPortalClient::new(url.clone(), true)?;
            let result = ClientPortalClient::with_local_ca_file(url, true, Some(&ca));
            assert!(matches!(result, Err(error) if error.code == super::ErrorCode::ConfigInvalid));
        }
        Ok(())
    }

    #[test]
    fn endpoint_encodes_query_values_without_raw_interpolation()
    -> Result<(), Box<dyn std::error::Error>> {
        let url = client()?.endpoint(
            &["iserver", "marketdata", "history"],
            &[("conid", "265598"), ("period", "1 D"), ("bar", "5 mins")],
        )?;

        assert_eq!(
            url.as_str(),
            "https://localhost:5000/v1/api/iserver/marketdata/history?conid=265598&period=1+D&bar=5+mins"
        );
        Ok(())
    }

    #[test]
    fn endpoint_rejects_path_separator_in_path_segments() -> Result<(), Box<dyn std::error::Error>>
    {
        let error = client()?.endpoint(&["portfolio", "DU123/../other", "summary"], &[]);
        let Err(error) = error else {
            return Err("path traversal-like account ids should be rejected".into());
        };

        assert!(error.message.contains("Invalid Client Portal Gateway"));
        Ok(())
    }

    #[test]
    fn endpoint_rejects_empty_or_control_query_values() -> Result<(), Box<dyn std::error::Error>> {
        let empty = client()?.endpoint(&["iserver", "secdef", "search"], &[("symbol", "")]);
        let Err(empty) = empty else {
            return Err("empty query values should be rejected".into());
        };
        let control = client()?.endpoint(
            &["iserver", "secdef", "search"],
            &[("symbol", "AAPL\nMSFT")],
        );
        let Err(control) = control else {
            return Err("control characters should be rejected".into());
        };

        assert_eq!(empty.code, control.code);
        Ok(())
    }
    // Broker fixtures follow the official Web API v1 endpoint reference,
    // not the normalized payloads used by FakeBackend.
    async fn mock_client()
    -> Result<(wiremock::MockServer, ClientPortalClient), Box<dyn std::error::Error>> {
        let server = wiremock::MockServer::start().await;
        let client =
            ClientPortalClient::new(Url::parse(&format!("{}/v1/api/", server.uri()))?, false)?;
        Ok((server, client))
    }

    #[tokio::test]
    async fn official_session_accounts_and_portfolio_contracts()
    -> Result<(), Box<dyn std::error::Error>> {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let (server, cpapi) = mock_client().await?;
        Mock::given(method("POST"))
            .and(path("/v1/api/iserver/auth/status"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"authenticated":true,"competing":false,"connected":true}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST")).and(path("/v1/api/tickle"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session":"secret-never-exposed","iserver":{"authStatus":{"authenticated":true,"competing":false,"connected":true}}})))
            .expect(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/v1/api/portfolio/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"accountId":"DU123","accountAlias":"Paper","currency":"EUR","type":"DEMO"}])))
            .expect(1).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/DU123/summary"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"netliquidation":{"amount":123,"currency":"EUR"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert!(cpapi.session_status().await?.authenticated);
        let tickle = cpapi.tickle().await?;
        assert!(tickle.ok);
        assert!(!serde_json::to_string(&tickle)?.contains("secret-never-exposed"));
        let accounts = cpapi.accounts().await?;
        assert_eq!(accounts.accounts[0].account_id, "DU123");
        assert_eq!(accounts.accounts[0].base_currency.as_deref(), Some("EUR"));
        assert_eq!(
            cpapi.account_summary("DU123").await?.value["netliquidation"]["amount"],
            123
        );
        Ok(())
    }

    #[tokio::test]
    async fn positions_collect_all_pages_and_snapshot_composes_documented_reads()
    -> Result<(), Box<dyn std::error::Error>> {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let (server, cpapi) = mock_client().await?;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/DU123/positions/0"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(vec![json!({"conid":265598,"position":1}); 100]),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/DU123/positions/1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!([{"conid":8314,"position":2}])),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/api/portfolio/DU123/summary"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"netliquidation":{"amount":123}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            cpapi
                .positions("DU123")
                .await?
                .value
                .as_array()
                .ok_or("expected positions")?
                .len(),
            101
        );
        let portfolio = cpapi.portfolio_snapshot("DU123").await?.value;
        assert_eq!(
            portfolio["positions"]
                .as_array()
                .ok_or("expected positions")?
                .len(),
            101
        );
        assert_eq!(portfolio["summary"]["netliquidation"]["amount"], 123);
        Ok(())
    }
    #[tokio::test]
    async fn official_contract_snapshot_and_history_are_normalized()
    -> Result<(), Box<dyn std::error::Error>> {
        use serde_json::json;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        let (server, cpapi) = mock_client().await?;
        Mock::given(method("GET"))
            .and(path("/v1/api/iserver/accounts"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"accounts":["DU123"],"selectedAccount":"DU123"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/secdef/search")).and(query_param("symbol","AAPL"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"conid":"265598","symbol":"AAPL","companyName":"APPLE INC","sections":[{"secType":"STK","exchange":"NASDAQ"},{"secType":"OPT"}]}])))
            .expect(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/contract/265598/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"con_id":265598,"symbol":"AAPL","instrument_type":"STK","currency":"USD","exchange":"SMART"})))
            .mount(&server).await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/marketdata/snapshot"))
            .and(query_param("conids","265598")).and(query_param("fields","31,84,86,6509"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"conid":265598,"84":"168.41","86":"168.42","31":"168.42","6509":"RpB","_updated":1712596911593i64}])))
            .expect(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/marketdata/history"))
            .and(query_param("period","1d")).and(query_param("bar","5min")).and(query_param("outsideRth","true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"volumeFactor":100,"data":[{"t":1712596800000i64,"o":168.4,"h":169,"l":168,"c":168.42,"v":12.5}]})))
            .expect(1).mount(&server).await;
        let contracts = cpapi.contracts_search("AAPL").await?;
        assert_eq!(contracts[0].currency, "USD");
        assert_eq!(contracts[0].asset_class, "stock");
        assert!(contracts[0].is_unique_match);
        let snapshot: crate::internal::domain::MarketSnapshot =
            serde_json::from_value(cpapi.market_snapshot("265598").await?)?;
        assert_eq!(
            snapshot.source_timestamp.unix_timestamp_nanos() / 1_000_000,
            1712596911593
        );
        assert_eq!(snapshot.last.ok_or("last")?.amount.to_string(), "168.42");
        assert_eq!(
            snapshot.data_status,
            crate::internal::domain::MarketDataStatus::Live
        );
        let bars: Vec<crate::internal::domain::HistoricalBar> = serde_json::from_value(
            cpapi
                .historical_bars_with_rth("265598", "1 D", "5 mins", true)
                .await?,
        )?;
        assert_eq!(bars[0].volume.value.to_string(), "1250.0");
        assert_eq!(bars[0].timestamp.unix_timestamp(), 1712596800);
        Ok(())
    }
    #[tokio::test]
    async fn official_orders_and_trades_are_scoped_and_normalized()
    -> Result<(), Box<dyn std::error::Error>> {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let (server, cpapi) = mock_client().await?;
        Mock::given(method("GET"))
            .and(path("/v1/api/iserver/accounts"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"accounts":["DU123","DU456"],"selectedAccount":"DU123"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/account/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"snapshot":true,"orders":[{"acct":"DU123","orderId":123,"conid":265598,"cashCcy":"USD","status":"Submitted","side":"BUY","totalSize":5,"filledQuantity":2,"order_ref":"correlation","lastExecutionTime_r":1702317649000i64},{"acct":"DU456","orderId":456,"status":"Filled"}]})))
            .expect(1).mount(&server).await;
        Mock::given(method("GET")).and(path("/v1/api/iserver/account/trades"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"account":"DU123","execution_id":"exec1","conid":265598,"size":2,"price":"192.26","trade_time_r":1702317649000i64,"submitter":"private-username"},{"account":"DU456","execution_id":"other"}])))
            .expect(1).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/v1/api/iserver/contract/265598/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"con_id":265598,"currency":"USD"})),
            )
            .mount(&server)
            .await;
        let orders: Vec<crate::internal::domain::ReadOnlyOrderRecord> =
            serde_json::from_value(cpapi.orders("DU123").await?)?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].broker_order_id.as_str(), "123");
        assert_eq!(orders[0].client_order_id.as_deref(), Some("correlation"));
        assert_eq!(
            orders[0].status,
            crate::internal::domain::ReadOnlyOrderStatus::Open
        );
        assert_eq!(
            orders[0].updated_at.ok_or("updated")?.unix_timestamp(),
            1702317649
        );
        let trades = cpapi.executions("DU123").await?;
        assert_eq!(trades.as_array().ok_or("trades")?.len(), 1);
        assert_eq!(trades[0]["execution_id"], "exec1");
        assert!(!serde_json::to_string(&trades)?.contains("private-username"));
        // No orders/trades call is allowed for a different currently selected account.
        assert_eq!(
            cpapi
                .orders("DU456")
                .await
                .err()
                .ok_or("wrong selected account accepted")?
                .code,
            crate::internal::domain::ErrorCode::BrokerCapabilityUnavailable
        );
        assert_eq!(
            cpapi
                .executions("DU456")
                .await
                .err()
                .ok_or("wrong selected account accepted")?
                .code,
            crate::internal::domain::ErrorCode::BrokerCapabilityUnavailable
        );
        Ok(())
    }
}

#[cfg(test)]
mod read_failure_boundaries {
    use super::*;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    async fn setup() -> Result<(MockServer, ClientPortalClient), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        let client = ClientPortalClient::new(Url::parse(&format!("{}/", server.uri()))?, false)?;
        Ok((server, client))
    }
    async fn body(server: &MockServer, endpoint: &str, value: Value) {
        Mock::given(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .mount(server)
            .await;
    }
    fn invalid<T>(result: Result<T, GatewayError>) {
        assert_eq!(
            result.err().map(|e| e.code),
            Some(ErrorCode::BrokerResponseInvalid)
        );
    }

    #[test]
    fn endpoint_rejects_malformed_components_and_nonhierarchical_urls() -> TestResult {
        let client = ClientPortalClient::new(Url::parse("https://localhost/v1/")?, true)?;
        for segment in [
            "",
            " account",
            "account ",
            "bad?query",
            "bad#fragment",
            "bad\n",
        ] {
            assert!(client.endpoint(&[segment], &[]).is_err());
        }
        for key in ["", "bad&key", "bad=key", "bad?key", "bad#key", "bad\n"] {
            assert!(client.endpoint(&["accounts"], &[(key, "valid")]).is_err());
        }
        assert_eq!(
            client.endpoint(&["accounts"], &[])?.as_str(),
            "https://localhost/v1/accounts"
        );
        for unsafe_base in [
            "mailto:broker@example.com",
            "https://localhost/v1/?old=1",
            "https://localhost/#fragment",
            "http://broker.example/",
            "https://user:pass@broker.example/",
            "ftp://localhost",
        ] {
            assert!(ClientPortalClient::new(Url::parse(unsafe_base)?, true).is_err());
        }
        ClientPortalClient::new(Url::parse("http://[::1]:5000/")?, false)?;

        for size in ["", "days", "1/day", "2;drop"] {
            assert!(normalize_history_size(size).is_err());
        }
        assert_eq!(normalize_history_size(" 5 MINS ")?, "5min");
        Ok(())
    }

    #[tokio::test]
    async fn contract_details_share_the_search_deadline() -> TestResult {
        let server = MockServer::start().await;
        let client = ClientPortalClient::with_timeout(
            Url::parse(&server.uri())?,
            true,
            StdDuration::from_millis(200),
        )?;
        body(&server,"/iserver/secdef/search",json!([{"conid":1,"symbol":"A","secType":"STK"},{"conid":2,"symbol":"B","secType":"STK"},{"conid":3,"symbol":"C","secType":"STK"}])).await;
        for id in 1..=3 {
            body(
                &server,
                &format!("/iserver/contract/{id}/info"),
                json!({"conid":id,"currency":"USD"}),
            )
            .await;
        }
        assert_eq!(
            client.contracts_search("A").await.err().map(|e| e.code),
            Some(ErrorCode::BrokerBackendUnavailable)
        );
        assert!(server.received_requests().await.ok_or("requests")?.len() < 4);
        Ok(())
    }

    #[tokio::test]
    async fn distributed_gateway_bases_preserve_the_standard_api_prefix() -> TestResult {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/api/iserver/auth/status"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"authenticated":true,"connected":true,"competing":false}),
                ),
            )
            .expect(3)
            .mount(&server)
            .await;
        for example in [
            include_str!("../../../config/local.example.yaml"),
            include_str!("../../../config/remote.example.yaml"),
            include_str!("../../../config/sidecar-daemon.example.yaml"),
        ] {
            let base = example
                .lines()
                .find(|line| {
                    line.trim_start().starts_with("base_url:")
                        || line.starts_with("local_client_portal_base_url:")
                })
                .ok_or("gateway base")?
                .split_once(": ")
                .ok_or("url")?
                .1;
            let mock = base.replace("https://localhost:5000", &server.uri());
            ClientPortalClient::new(Url::parse(&mock)?, true)?
                .session_status()
                .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn malformed_tickle_and_http_failures_preserve_safe_error_codes() -> TestResult {
        let (server, client) = setup().await?;
        for value in [
            json!({}),
            json!({"iserver":{"authStatus":{"authenticated":"yes"}}}),
        ] {
            body(&server, "/tickle", value).await;
            invalid(client.tickle().await);
            server.reset().await;
        }
        Mock::given(path("/iserver/auth/status"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", "/unexpected"))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client.session_status().await.err().map(|e| e.code),
            Some(ErrorCode::BrokerBackendUnavailable)
        );
        assert_eq!(server.received_requests().await.ok_or("requests")?.len(), 1);
        server.reset().await;
        for status in [302, 304, 403, 500, 503] {
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            assert_eq!(
                client.session_status().await.err().map(|e| e.code),
                Some(ErrorCode::BrokerBackendUnavailable)
            );
            server.reset().await;
        }
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not JSON"))
            .mount(&server)
            .await;
        invalid(client.session_status().await);
        Ok(())
    }

    #[tokio::test]
    async fn positions_never_return_a_silently_truncated_hundred_page_portfolio() -> TestResult {
        let (server, client) = setup().await?;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(vec![json!({"conid":1}); 100]))
            .expect(100)
            .mount(&server)
            .await;
        invalid(client.positions("DU123").await);
        Ok(())
    }

    #[tokio::test]
    async fn search_rejects_unbounded_incomplete_and_mismatched_contracts() -> TestResult {
        let (server, client) = setup().await?;
        body(
            &server,
            "/iserver/secdef/search",
            json!(vec![json!({}); 51]),
        )
        .await;
        invalid(client.contracts_search("AAPL").await);
        server.reset().await;
        body(
            &server,
            "/iserver/secdef/search",
            json!([{"secType":"OPT"}]),
        )
        .await;
        assert!(client.contracts_search("OPTION").await?.is_empty());
        server.reset().await;
        body(
            &server,
            "/iserver/secdef/search",
            json!([{"secType":"STK"}]),
        )
        .await;
        invalid(client.contracts_search("AAPL").await);
        for detail in [
            json!({"conid":2,"currency":"USD"}),
            json!({"conid":1,"currency":"INVALID"}),
            json!({"conid":1,"currency":"USD"}),
        ] {
            server.reset().await;
            body(
                &server,
                "/iserver/secdef/search",
                json!([{"secType":"STK","conid":1}]),
            )
            .await;
            body(&server, "/iserver/contract/1/info", detail).await;
            invalid(client.contracts_search("AAPL").await);
        }
        Ok(())
    }

    #[tokio::test]
    async fn order_snapshots_require_readiness_bounded_rows_and_explicit_accounts() -> TestResult {
        let (server, client) = setup().await?;
        for snapshot in [
            json!({"snapshot":false}),
            json!({"snapshot":true,"orders":{}}),
            json!({"snapshot":true,"orders":vec![json!({});1000]}),
            json!({"snapshot":true,"orders":[{}]}),
        ] {
            body(
                &server,
                "/iserver/accounts",
                json!({"selectedAccount":"DU123"}),
            )
            .await;
            let not_ready = snapshot["snapshot"] == false;
            body(&server, "/iserver/account/orders", snapshot).await;
            let error = client
                .orders("DU123")
                .await
                .err()
                .ok_or("invalid order snapshot accepted")?;
            assert_eq!(
                error.code,
                if not_ready {
                    ErrorCode::BrokerCapabilityUnavailable
                } else {
                    ErrorCode::BrokerResponseInvalid
                }
            );
            server.reset().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn metadata_does_not_attest_permissions_and_checks_discovery_and_identity() -> TestResult
    {
        let (server, client) = setup().await?;
        body(&server, "/portfolio/accounts", json!([])).await;
        invalid(client.account_metadata("DU123").await);
        for (mode, expected) in [
            ("MARGIN", "margin"),
            ("PMRGN", "margin"),
            ("unknown", "unknown"),
        ] {
            server.reset().await;
            body(
                &server,
                "/portfolio/accounts",
                json!([{"accountId":"DU123"}]),
            )
            .await;
            body(
                &server,
                "/portfolio/DU123/meta",
                json!({"accountId":"DU123","tradingType":mode,"noClientTrading":true}),
            )
            .await;
            let metadata = client.account_metadata("DU123").await?;
            assert_eq!(metadata["margin_profile"], expected);
            assert_eq!(metadata["account_mode"], "unknown");
            assert_eq!(metadata["restrictions"], json!(["client_trading_disabled"]));
            assert!(metadata["shorting_allowed"].is_null());
        }
        server.reset().await;
        body(
            &server,
            "/portfolio/accounts",
            json!([{"accountId":"DU123"}]),
        )
        .await;
        body(
            &server,
            "/portfolio/DU123/meta",
            json!({"accountId":"DU456"}),
        )
        .await;
        invalid(client.account_metadata("DU123").await);
        Ok(())
    }

    #[tokio::test]
    async fn history_default_honors_regular_hours_and_fx_rejects_nonpositive_rates() -> TestResult {
        let (server, client) = setup().await?;
        body(&server, "/iserver/accounts", json!({})).await;
        body(
            &server,
            "/iserver/contract/1/info",
            json!({"conid":1,"currency":"USD"}),
        )
        .await;
        Mock::given(path("/iserver/marketdata/history"))
            .and(wiremock::matchers::query_param("outsideRth", "false"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"volumeFactor":1,"data":[]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client.historical_bars("1", "1 D", "5 mins").await?,
            json!([])
        );
        assert!(client.historical_bars("1", "bad", "5 mins").await.is_err());
        assert!(client.currency_rate("invalid", "USD").await.is_err());
        assert!(client.currency_rate("USD", "invalid").await.is_err());
        for rate in [0, -1] {
            body(&server, "/iserver/exchangerate", json!({"rate":rate})).await;
            invalid(client.currency_rate("USD", "EUR").await);
            server.reset().await;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "response_tests.rs"]
mod response_tests;
