//! Client Portal Gateway HTTP client.

#[path = "batch.rs"]
mod batch;
#[path = "events.rs"]
pub(crate) mod events;
#[path = "order_impact.rs"]
mod order_impact;

mod transport;
use transport::{invalid_endpoint, map_json_error};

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
            let execution_id = row["execution_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(invalid_broker_response)?;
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
                "execution_id": execution_id,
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

fn invalid_broker_response() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response is incomplete or invalid",
        true,
        Some("Retry or inspect broker response safely".to_string()),
    )
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod read_failure_boundaries;

#[cfg(test)]
#[path = "response_tests.rs"]
mod response_tests;
