use super::*;
use crate::internal::{
    audit::AuditHmacKey,
    backend::{
        BackendFactoryConfig, create_backend_with_market_policy, factory::create_demo_backend,
    },
    domain::{HistoricalBar, MarketDataPolicy, StalePolicy},
};
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn basket() -> Value {
    json!({"positions":[
        {"contract_id":"700001","quantity":"-2","multiplier":"100","currency":"USD"},
        {"contract_id":"700002","quantity":"1","multiplier":"100","currency":"USD"}
    ]})
}

#[test]
fn arguments_are_bounded_and_closed() -> TestResult {
    for (name, mut args) in [
        (SNAPSHOTS, json!({"contract_ids":["1","2"]})),
        (DETAILS, json!({"contract_id":"1"})),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"1","above":"0.5"}]}),
        ),
        (GREEKS, basket()),
        (
            CORRELATION,
            json!({"contract_ids":["265598","8314"],"duration":"1m","bar_size":"1d"}),
        ),
    ] {
        let validator = jsonschema::validator_for(&schema(name))?;
        assert!(validator.is_valid(&args));
        args["additional"] = Value::Bool(true);
        assert!(!validator.is_valid(&args));
    }
    for (name, args) in [
        (SNAPSHOTS, json!({"contract_ids":["1","1"]})),
        (
            SNAPSHOTS,
            json!({"contract_ids":(1..=21).map(|i|i.to_string()).collect::<Vec<_>>()}),
        ),
        (DETAILS, json!({"contract_id":"1,2"})),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"2","destination":"external"}]}),
        ),
        (
            GREEKS,
            json!({"positions":[{"contract_id":"1","quantity":2,"currency":"EUR"}]}),
        ),
        (
            CORRELATION,
            json!({"contract_ids":["1","2","3"],"duration":"1m","bar_size":"1d"}),
        ),
    ] {
        assert!(!jsonschema::validator_for(&schema(name))?.is_valid(&args));
    }
    Ok(())
}

#[tokio::test]
async fn demo_reads_keep_identity_order_and_refuse_unknown_instruments() -> TestResult {
    let demo = create_demo_backend(MarketDataPolicy::default())?;
    let result = execute(
        &*demo,
        SNAPSHOTS,
        &json!({"contract_ids":["8314","265598"]}),
    )
    .await?;
    assert_eq!(result["snapshots"][0]["contract_id"], "8314");
    assert_eq!(result["snapshots"][1]["last"]["amount"], "199.55");
    let details = execute(&*demo, DETAILS, &json!({"contract_id":"8314"})).await?;
    assert_eq!(details["symbol"], "IBM");
    assert_eq!(details["instrument_type"], "STK");
    for (name, args) in [
        (DETAILS, json!({"contract_id":"123"})),
        (
            CORRELATION,
            json!({"contract_ids":["8314"],"duration":"1m","bar_size":"1d"}),
        ),
        (SNAPSHOTS, json!({"contract_ids":["123"]})),
        (SNAPSHOTS, json!({"contract_ids":["0"]})),
        (SNAPSHOTS, json!({"contract_ids":[]})),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"8314"},{"contract_id":"8314","below":"250"}]}),
        ),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"8314","below":"250","above":"249"}]}),
        ),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"8314","above":"0"}]}),
        ),
    ] {
        assert!(execute(&*demo, name, &args).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn watchlist_checks_last_prices_only_at_call_time_and_excludes_equality() -> TestResult {
    let demo = create_demo_backend(MarketDataPolicy::default())?;
    let hits = execute(
        &*demo,
        WATCHLIST,
        &json!({"items":[
            {"contract_id":"265598","below":"199.56"},{"contract_id":"8314","above":"250"}
        ]}),
    )
    .await?;
    assert_eq!(hits["items"][0]["triggered"], json!(["below"]));
    assert_eq!(hits["items"][1]["triggered"], json!(["above"]));
    let equal = execute(
        &*demo,
        WATCHLIST,
        &json!({"items":[
            {"contract_id":"265598","above":"199.55"},{"contract_id":"8314"}
        ]}),
    )
    .await?;
    assert_eq!(equal["items"][0]["triggered"], json!([]));
    assert_eq!(equal["items"][1]["triggered"], json!([]));
    Ok(())
}

#[tokio::test]
async fn greeks_weight_signed_positions_without_converting_currency() -> TestResult {
    let demo = create_demo_backend(MarketDataPolicy::default())?;
    let result = execute(&*demo, GREEKS, &basket()).await?;
    assert_eq!(result["currency"], "USD");
    assert_eq!(result["metadata_source"], "caller");
    assert_eq!(result["underlying_contract_id"], "265598");
    for (key, expected) in [("delta", -154), ("gamma", -3), ("theta", 10), ("vega", -12)] {
        assert_eq!(
            decimal(&result["totals"][key], "decimal")?,
            Decimal::from(expected)
        );
    }
    assert!(result["totals"].get("implied_volatility").is_none());
    for (key, value) in [
        ("currency", "EUR"),
        ("quantity", "invalid quantity"),
        ("multiplier", "invalid multiplier"),
        ("contract_id", "700001"),
        ("quantity", "0"),
        ("multiplier", "-1"),
        ("quantity", "9999999999999999999999999999"),
        ("contract_id", "99"),
    ] {
        let mut bad = basket();
        bad["positions"][1][key] = json!(value);
        assert!(execute(&*demo, GREEKS, &bad).await.is_err());
    }
    let mut invalid_currency = basket();
    invalid_currency["positions"][0]["currency"] = json!("invalid");
    assert!(execute(&*demo, GREEKS, &invalid_currency).await.is_err());
    Ok(())
}

#[tokio::test]
async fn stale_policy_is_enforced_for_both_weighted_greeks_and_quotes() -> TestResult {
    let demo = create_demo_backend(MarketDataPolicy {
        stale_policy: StalePolicy::Refuse,
        ..Default::default()
    })?;
    for (name, args) in [
        (GREEKS, basket()),
        (SNAPSHOTS, json!({"contract_ids":["265598","8314"]})),
    ] {
        assert_eq!(
            execute(&*demo, name, &args).await.err().map(|e| e.code),
            Some(ErrorCode::MarketDataStale)
        );
    }
    Ok(())
}

#[tokio::test]
async fn correlation_returns_the_number_of_aligned_observations() -> TestResult {
    let demo = create_demo_backend(MarketDataPolicy::default())?;
    let mut args = json!({"contract_ids":["265598","8314"],"duration":"1m","bar_size":"1d"});
    let result = execute(&*demo, CORRELATION, &args).await?;
    assert_eq!(result["aligned_bars"], 5);
    assert_eq!(result["return_pairs"], 4);
    assert!(result["correlation"].is_number());
    args["duration"] = json!("1w");
    assert_eq!(
        execute(&*demo, CORRELATION, &args)
            .await
            .err()
            .map(|e| e.code),
        Some(ErrorCode::HistoricalBarsUnavailable)
    );
    Ok(())
}

#[test]
fn correlation_uses_common_timestamps_before_returns_and_rejects_bad_series() -> TestResult {
    let mut a: Vec<HistoricalBar> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/cpapi/history_aapl_daily.json"
    ))?;
    for (bar, close) in a.iter_mut().zip([100, 110, 400, 99, 99]) {
        bar.close.amount = Decimal::from(close);
    }
    let mut b = a.clone();
    b.remove(2);
    b.reverse();
    let (r, count) = correlation::calculate(&a, &b)?;
    assert!((r - 1.).abs() < 1e-12);
    assert_eq!(count, 4);
    for (bar, close) in b.iter_mut().zip([99, 99, 90, 100]) {
        bar.close.amount = Decimal::from(close);
    }
    assert!((correlation::calculate(&a, &b)?.0 + 1.).abs() < 1e-12);
    // Both samples meet the minimum length, but share only two timestamps.
    assert!(correlation::calculate(&a[..3], &a[1..4]).is_err());
    for bar in &mut b {
        bar.close.amount = Decimal::TEN;
    }
    assert!(correlation::calculate(&a, &b).is_err());
    b[0].close.amount = Decimal::ZERO;
    assert!(correlation::calculate(&a, &b).is_err());
    a.push(a[0].clone());
    assert!(correlation::calculate(&a, &a).is_err());
    Ok(())
}

async fn portal(
    server: &MockServer,
    policy: MarketDataPolicy,
    row: Value,
) -> std::result::Result<Box<dyn IbkrBackend>, Box<dyn std::error::Error>> {
    for (id, definition) in [
        (
            "700001",
            json!({"conid":700001,"assetClass":"OPT","currency":"USD","multiplier":"100","undConid":265598}),
        ),
        ("265598", json!({"conid":265598,"ticker":"AAPL"})),
    ] {
        Mock::given(method("GET"))
            .and(path("/trsrv/secdef"))
            .and(query_param("conids", id))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secdef":[definition]})))
            .mount(server)
            .await;
    }
    for (endpoint, body) in [
        ("/iserver/accounts", json!({})),
        ("/iserver/secdef/search", json!([{"conid":"265598"}])),
        ("/iserver/marketdata/snapshot", json!([row])),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }
    Ok(create_backend_with_market_policy(
        BackendFactoryConfig {
            backend: BrokerBackendKind::ClientPortalGateway,
            fixture_root: Default::default(),
            client_portal_base_url: Some(url::Url::parse(&server.uri())?),
            verify_tls: true,
            audit_hmac_key: Arc::new(AuditHmacKey::ephemeral()?),
        },
        policy,
    )?)
}

#[tokio::test]
async fn portal_instrument_details_exclude_unadvertised_metadata() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(&server, MarketDataPolicy::default(), Value::Null).await?;
    Mock::given(method("GET"))
        .and(path("/iserver/contract/265598/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "con_id":265598,"symbol":"AAPL","currency":"USD","instrument_type":"STK",
            "exchange":"SMART","underlying_con_id":0,"irrelevant":"private marker"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let details = execute(&*backend, DETAILS, &json!({"contract_id":"265598"})).await?;
    assert_eq!(details["symbol"], "AAPL");
    assert!(!details.to_string().contains("private marker"));
    Ok(())
}

#[tokio::test]
async fn grouped_portal_reads_cannot_bypass_delayed_policy() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(
        &server,
        MarketDataPolicy {
            allow_delayed: false,
            ..Default::default()
        },
        json!({"conid":700001,"6509":"D","_updated":1702317649000_i64,"31":"10"}),
    )
    .await?;
    for (name, args) in [
        (SNAPSHOTS, json!({"contract_ids":["700001"]})),
        (
            WATCHLIST,
            json!({"items":[{"contract_id":"700001","above":"5"}]}),
        ),
    ] {
        assert_eq!(
            execute(&*backend, name, &args).await.err().map(|e| e.code),
            Some(ErrorCode::MarketDataDelayed)
        );
    }
    Ok(())
}

#[tokio::test]
async fn quotes_without_last_trade_have_no_threshold_result() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(
        &server,
        MarketDataPolicy::default(),
        json!({"conid":700001,"6509":"R","_updated":1702317649000_i64,"84":"10"}),
    )
    .await?;
    let result = execute(
        &*backend,
        WATCHLIST,
        &json!({"items":[{"contract_id":"700001","above":"5"}]}),
    )
    .await?;
    assert!(result["items"][0]["triggered"].is_null());
    Ok(())
}

#[tokio::test]
async fn portal_greeks_validate_metadata_and_require_all_sensitivities() -> TestResult {
    let mut args = json!({"positions":[basket()["positions"][0]]});
    let mut row = json!({"conid":700001,"6509":"R","_updated":1702317649000_i64,
        "7308":"0.5","7309":"0.04","7310":"-0.1","7311":"0.03"});
    let server = MockServer::start().await;
    let backend = portal(&server, MarketDataPolicy::default(), row.clone()).await?;
    let complete = execute(&*backend, GREEKS, &args).await?;
    assert_eq!(complete["metadata_source"], "broker_checked");
    assert_eq!(complete["underlying_contract_id"], "265598");
    for (key, value) in [("currency", "EUR"), ("multiplier", "1")] {
        let mut wrong = args.clone();
        wrong["positions"][0][key] = json!(value);
        assert_eq!(
            execute(&*backend, GREEKS, &wrong)
                .await
                .err()
                .map(|e| e.code),
            Some(ErrorCode::InputInvalidContract)
        );
    }
    row["7308"] = Value::Null;
    let missing = MockServer::start().await;
    let backend = portal(&missing, MarketDataPolicy::default(), row).await?;
    args["positions"][0]["quantity"] = json!("1");
    assert_eq!(
        execute(&*backend, GREEKS, &args)
            .await
            .err()
            .map(|e| e.code),
        Some(ErrorCode::MarketDataIncomplete)
    );
    Ok(())
}
