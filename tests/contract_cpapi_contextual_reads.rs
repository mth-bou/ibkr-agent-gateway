//! Live contextual reads must either implement an official IBKR contract or
//! refuse before network access. Fake fixtures are not broker contract evidence.
#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::cpapi::ClientPortalClient;
use ibkr_agent_gateway::testing::domain::{CurrencyRate, ErrorCode, OptionGreeks};
use serde_json::json;
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> Result<ClientPortalClient, Box<dyn std::error::Error>> {
    Ok(ClientPortalClient::new(
        Url::parse(&format!("{}/", server.uri()))?,
        false,
    )?)
}

#[tokio::test]
async fn unsupported_contextual_reads_refuse_without_any_http_request()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let cpapi = client(&server)?;
    let results = [
        cpapi.options_chain("AAPL").await,
        cpapi.market_depth("265598").await,
        cpapi.scanner_run("TOP_PERC_GAIN").await,
        cpapi.news_list("AAPL").await,
        cpapi.news_article("article-1").await,
        cpapi.fundamentals_get("AAPL").await,
        cpapi.market_session("NASDAQ").await,
        cpapi.market_holidays("NYSE").await,
        cpapi.transfer_history("DU123").await,
        cpapi.pnl_daily("DU123").await,
        cpapi.pnl_realtime("DU123").await,
        cpapi.orders_history("DU123", 10, None, None).await,
    ];
    for result in results {
        let error = result.err().ok_or("unsupported read succeeded")?;
        assert_eq!(error.code, ErrorCode::BrokerCapabilityUnavailable);
        assert!(!error.retryable);
    }
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests unavailable")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn currency_rate_uses_documented_exchange_rate_contract()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/iserver/exchangerate"))
        .and(query_param("source", "USD"))
        .and(query_param("target", "EUR"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"rate":0.92})))
        .expect(1)
        .mount(&server)
        .await;
    let rate: CurrencyRate =
        serde_json::from_value(client(&server)?.currency_rate("USD", "EUR").await?)?;
    assert_eq!(rate.rate.to_string(), "0.92");
    assert_eq!(rate.base.as_str(), "USD");
    assert_eq!(rate.quote.as_str(), "EUR");
    Ok(())
}

#[tokio::test]
async fn option_greeks_use_numeric_fields_and_broker_timestamp()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/iserver/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"accounts":["DU123"],"selectedAccount":"DU123"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/iserver/marketdata/snapshot"))
        .and(query_param("conids","700001")).and(query_param("fields","7308,7309,7310,7311,7633,6509"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"conid":700001,"7308":"0.52","7309":"0.03","7310":"-0.01","7311":"0.12","7633":"24","6509":"RpB","_updated":1712596911593i64}])))
        .expect(1).mount(&server).await;
    let greeks: OptionGreeks =
        serde_json::from_value(client(&server)?.option_greeks("700001").await?)?;
    assert_eq!(greeks.delta.ok_or("delta")?.to_string(), "0.52");
    assert_eq!(greeks.implied_volatility.ok_or("iv")?.to_string(), "0.24");
    assert_eq!(
        greeks.timestamp.unix_timestamp_nanos() / 1_000_000,
        1712596911593
    );
    Ok(())
}

#[tokio::test]
async fn metadata_uses_meta_and_preserves_unknown_capabilities()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::domain::{
        AccountCapabilityProfile, AccountMarginProfile, AccountMode,
    };
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/portfolio/accounts"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"accountId":"DU123","currency":"USD"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/portfolio/DU123/meta"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"accountId":"DU123","currency":"USD","type":"DEMO","tradingType":"PMRGN","noClientTrading":true,"accountTitle":"private name"})))
        .expect(1).mount(&server).await;
    let profile: AccountCapabilityProfile =
        serde_json::from_value(client(&server)?.account_metadata("DU123").await?)?;
    assert_eq!(profile.account_mode, AccountMode::Unknown);
    assert_eq!(profile.margin_profile, AccountMarginProfile::Margin);
    assert_eq!(profile.shorting_allowed, None);
    assert!(
        profile
            .restrictions
            .contains(&"client_trading_disabled".to_string())
    );
    assert!(!serde_json::to_string(&profile)?.contains("private name"));
    Ok(())
}
