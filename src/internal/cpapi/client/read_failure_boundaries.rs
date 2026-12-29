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
            ResponseTemplate::new(200)
                .set_body_json(json!({"authenticated":true,"connected":true,"competing":false})),
        )
        .expect(3)
        .mount(&server)
        .await;
    for example in [
        include_str!("../../../../config/local.example.yaml"),
        include_str!("../../../../config/remote.example.yaml"),
        include_str!("../../../../config/sidecar-daemon.example.yaml"),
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
async fn metadata_does_not_attest_permissions_and_checks_discovery_and_identity() -> TestResult {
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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"volumeFactor":1,"data":[]})))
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

#[tokio::test]
async fn incomplete_trade_cannot_create_a_partial_execution_report() -> TestResult {
    let (server, client) = setup().await?;
    let trade = json!({"account":"DU123","execution_id":"exec-1","conid":1,
        "size":"2","price":"42.15","trade_time_r":1702317649000_i64});
    for (field, invalid_value) in [
        ("execution_id", json!("  ")),
        ("execution_id", Value::Null),
        ("account", Value::Null),
        ("conid", Value::Null),
        ("trade_time_r", json!(i64::MAX)),
        ("trade_time_r", json!(-62_167_219_201_000_i64)),
        ("trade_time_r", json!("yesterday")),
        ("size", json!("not a number")),
        ("price", json!({})),
    ] {
        let mut bad = trade.clone();
        bad[field] = invalid_value;
        body(
            &server,
            "/iserver/accounts",
            json!({"selectedAccount":"DU123"}),
        )
        .await;
        body(
            &server,
            "/iserver/contract/1/info",
            json!({"conid":1,"currency":"USD"}),
        )
        .await;
        body(&server, "/iserver/account/trades", json!([trade, bad])).await;
        invalid(client.executions("DU123").await);
        server.reset().await;
    }
    Ok(())
}
