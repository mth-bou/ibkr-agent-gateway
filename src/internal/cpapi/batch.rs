//! Bounded, read-only Client Portal multi-contract requests.
use super::{ClientPortalClient, invalid_broker_response};
use crate::internal::cpapi::mapper::{
    map_market_snapshot, map_option_greeks, wire_decimal, wire_id,
};
use crate::internal::domain::{
    ContractId, CurrencyCode, ErrorCode, GatewayError, MarketSnapshot, OptionGreeks,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

type Result<T> = std::result::Result<T, GatewayError>;

impl ClientPortalClient {
    pub(crate) fn valid_conid(id: &str) -> bool {
        (1..=18).contains(&id.len())
            && !id.starts_with('0')
            && id.bytes().all(|b| b.is_ascii_digit())
    }

    pub(crate) const MAX_SNAPSHOT_CONTRACTS: usize = 20;

    pub(crate) async fn instrument_details(&self, id: &ContractId) -> Result<Value> {
        let info = self.contract_info(id.as_str()).await?;
        let currency = self.contract_currency_from(&info)?;
        let text = |key: &str| {
            info[key]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        };
        // Only expose instrument metadata. Never pass through broker response objects.
        Ok(json!({
            "contract_id": id,
            "currency": currency,
            "symbol": text("symbol").ok_or_else(invalid_broker_response)?,
            "instrument_type": text("instrument_type").ok_or_else(invalid_broker_response)?,
            "exchange": text("exchange"),
            "local_symbol": text("local_symbol"),
            "trading_class": text("trading_class"),
            "company_name": text("company_name"),
            "contract_month": text("contract_month"),
            "multiplier": text("multiplier"),
            "underlying_contract_id": wire_id(&info["underlying_con_id"]).filter(|id| id != "0"),
        }))
    }

    pub(crate) async fn grouped_market_quotes(
        &self,
        ids: &[ContractId],
    ) -> Result<Vec<MarketSnapshot>> {
        self.grouped_snapshot(ids, "31,84,86,6509", |id, definition, rows| {
            map_market_snapshot(rows, id, self.contract_currency_from(definition)?)
        })
        .await
    }

    pub(crate) async fn grouped_option_greeks(
        &self,
        ids: &[ContractId],
    ) -> Result<Vec<(OptionGreeks, CurrencyCode, Decimal)>> {
        self.grouped_snapshot(ids, "7308,7309,7310,7311,6509", |id, definition, rows| {
            if !matches!(definition["assetClass"].as_str(), Some("OPT" | "FOP")) {
                return Err(GatewayError::new(
                    ErrorCode::InputUnsupportedAssetClass,
                    "Portfolio greeks require option contracts",
                    false,
                    None,
                ));
            }
            let mut quote = map_option_greeks(rows, id)?;
            quote.underlying_contract_id =
                wire_id(&definition["undConid"]).and_then(ContractId::new);
            Ok((
                quote,
                self.contract_currency_from(definition)?,
                wire_decimal(&definition["multiplier"])?,
            ))
        })
        .await
    }

    pub(super) async fn grouped_snapshot<T>(
        &self,
        ids: &[ContractId],
        fields: &str,
        map: impl Fn(&str, &Value, &Value) -> Result<T>,
    ) -> Result<Vec<T>> {
        let names: Vec<_> = ids.iter().map(ContractId::as_str).collect();
        if !(1..=Self::MAX_SNAPSHOT_CONTRACTS).contains(&names.len())
            || names.iter().any(|id| !Self::valid_conid(id))
            || names.iter().collect::<HashSet<_>>().len() != names.len()
        {
            return Err(GatewayError::new(
                ErrorCode::InputInvalidContract,
                "Provide distinct positive numeric contract IDs",
                false,
                None,
            ));
        }
        let conids = names.join(",");
        // One deadline for account initialization, metadata and the snapshot pre-flight.
        tokio::time::timeout(self.timeout, async {
            self.initialize_trading().await?;
            let mut definitions: Value = self
                .get_json(&["trsrv", "secdef"], &[("conids", &conids)])
                .await?;
            let metadata = ordered_rows(
                definitions
                    .get_mut("secdef")
                    .ok_or_else(invalid_broker_response)?
                    .take(),
                &names,
            )?;
            let fetch = || async {
                self.get_json::<Value>(
                    &["iserver", "marketdata", "snapshot"],
                    &[("conids", &conids), ("fields", fields)],
                )
                .await
            };
            let mut rows = fetch().await?;
            // IBKR may return only subscription identifiers on the first read.
            if rows.as_array().is_some_and(|rows| {
                rows.len() < names.len() || rows.iter().any(|row| row["_updated"].is_null())
            }) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                rows = fetch().await?;
            }
            let quotes = ordered_rows(rows, &names)?;
            names
                .into_iter()
                .zip(metadata)
                .zip(quotes)
                .map(|((id, definition), quote)| map(id, &definition, &Value::Array(vec![quote])))
                .collect()
        })
        .await
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::BrokerBackendUnavailable,
                "Market data batch deadline expired",
                true,
                None,
            )
        })?
    }
}

// Preserve caller order and reject missing, repeated and unexpected contract IDs.
fn ordered_rows(rows: Value, names: &[&str]) -> Result<Vec<Value>> {
    let Value::Array(rows) = rows else {
        return Err(invalid_broker_response());
    };
    if rows.len() != names.len() {
        return Err(invalid_broker_response());
    }
    let mut by_id = BTreeMap::new();
    for row in rows {
        let id = wire_id(&row["conid"]).ok_or_else(invalid_broker_response)?;
        if by_id.insert(id, row).is_some() {
            return Err(invalid_broker_response());
        }
    }
    names
        .iter()
        .map(|name| by_id.remove(*name).ok_or_else(invalid_broker_response))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn client(server: &MockServer) -> Result<ClientPortalClient> {
        ClientPortalClient::new(
            url::Url::parse(&server.uri()).map_err(|_| invalid_broker_response())?,
            true,
        )
    }

    async fn fixtures(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/iserver/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/trsrv/secdef"))
            .and(query_param("conids", "1,2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secdef":[
                {"conid":2,"currency":"EUR","assetClass":"OPT","multiplier":50,"undConid":8314},
                {"conid":1,"currency":"USD","assetClass":"OPT","multiplier":"100","undConid":"265598"}
            ]})))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn one_request_per_stage_preserves_contract_identity_and_handles_preflight() -> TestResult
    {
        let server = MockServer::start().await;
        fixtures(&server).await;
        let quote = || {
            Mock::given(method("GET"))
                .and(path("/iserver/marketdata/snapshot"))
                .and(query_param("conids", "1,2"))
                .and(query_param("fields", "31,84,86,6509"))
        };
        quote()
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!([{"conid":1},{"conid":2}])),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        quote()
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"conid":"2","_updated":1702317649000_i64,"6509":"D","31":"20"},
                {"conid":1,"_updated":1702317649000_i64,"6509":"R","31":"10"}
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let ids = [ContractId::from_static("1"), ContractId::from_static("2")];
        let client = client(&server)?;
        for invalid in [
            vec![],
            vec![ids[0].clone(); 2],
            vec![ContractId::from_static("1,2")],
        ] {
            assert!(client.grouped_market_quotes(&invalid).await.is_err());
        }
        let quotes = client.grouped_market_quotes(&ids).await?;
        assert_eq!(quotes[0].currency.as_str(), "USD");
        assert_eq!(quotes[0].last.as_ref().ok_or("last")?.amount, Decimal::TEN);
        assert_eq!(quotes[1].contract_id, ids[1]);
        assert_eq!(quotes[1].currency.as_str(), "EUR");
        assert_eq!(
            quotes[1].data_status,
            crate::internal::domain::MarketDataStatus::Delayed
        );
        Ok(())
    }

    #[tokio::test]
    async fn option_metadata_and_greeks_are_read_as_batches() -> TestResult {
        let server = MockServer::start().await;
        fixtures(&server).await;
        Mock::given(method("GET"))
            .and(path("/iserver/marketdata/snapshot"))
            .and(query_param("conids", "1,2"))
            .and(query_param("fields", "7308,7309,7310,7311,6509"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"conid":1,"_updated":1702317649000_i64,"6509":"R","7308":"0.4"},
                {"conid":2,"_updated":1702317649000_i64,"6509":"R","7308":"-0.6"}
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let ids = [ContractId::from_static("1"), ContractId::from_static("2")];
        let options = client(&server)?.grouped_option_greeks(&ids).await?;
        assert_eq!(options[0].0.contract_id, ids[0]);
        assert_eq!(
            options[0].0.underlying_contract_id,
            Some(ContractId::from_static("265598"))
        );
        assert_eq!(
            options[1].0.underlying_contract_id,
            Some(ContractId::from_static("8314"))
        );
        assert_eq!(options[1].1.as_str(), "EUR");
        assert_eq!(options[1].2, Decimal::from(50));
        Ok(())
    }

    #[tokio::test]
    async fn instrument_details_use_an_allowlist_and_verify_identity() -> TestResult {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/iserver/contract/1/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "con_id":1,"symbol":"AAPL","currency":"USD","instrument_type":"STK",
                "exchange":"SMART","underlying_con_id":0,"irrelevant":"private marker"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let details = client(&server)?
            .instrument_details(&ContractId::from_static("1"))
            .await?;
        assert_eq!(details["symbol"], "AAPL");
        assert!(details["underlying_contract_id"].is_null());
        assert!(!details.to_string().contains("private marker"));
        Ok(())
    }

    #[test]
    fn ambiguous_and_partial_batches_are_refused() {
        for invalid in [
            json!({}),
            json!([{"conid":1}]),
            json!([{"conid":1},{"conid":1}]),
            json!([{"conid":1},{"conid":3}]),
            json!([{"conid":1},{}]),
        ] {
            assert!(ordered_rows(invalid, &["1", "2"]).is_err());
        }
    }
}
