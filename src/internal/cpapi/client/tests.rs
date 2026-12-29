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
    let pem = include_bytes!("../../../../tests/fixtures/loopback-ca.pem");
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
fn endpoint_rejects_path_separator_in_path_segments() -> Result<(), Box<dyn std::error::Error>> {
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
    let client = ClientPortalClient::new(Url::parse(&format!("{}/v1/api/", server.uri()))?, false)?;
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
            ResponseTemplate::new(200)
                .set_body_json(json!({"authenticated":true,"competing":false,"connected":true})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/v1/api/tickle"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session":"secret-never-exposed","iserver":{"authStatus":{"authenticated":true,"competing":false,"connected":true}}})))
        .expect(1).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/accounts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!([{"accountId":"DU123","accountAlias":"Paper","currency":"EUR","type":"DEMO"}]),
        ))
        .expect(1)
        .mount(&server)
        .await;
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
