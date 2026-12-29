//! Reports use the embedded demo or a local Client Portal HTTP double.
use super::*;
use crate::internal::{
    audit::AuditHmacKey,
    backend::{ClientPortalBackend, FakeBackend, FakeFixtureStore, factory::create_demo_backend},
};
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path},
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const CASH: &str = "ibkr_cash_balances";
const TRANSACTIONS: &str = "ibkr_transactions_history";
const DIVIDENDS: &str = "ibkr_dividends";
const CONTRACT: u64 = 265598;

fn account() -> AccountId {
    AccountId::from_static(DEMO_ACCOUNT)
}

fn args() -> Value {
    json!({"account_id":DEMO_ACCOUNT, "contract_id":CONTRACT.to_string(), "currency":"USD"})
}

pub(super) fn portal(server: &MockServer) -> TestResult<ClientPortalBackend> {
    let base = format!("{}/v1/api/", server.uri()).parse()?;
    Ok(ClientPortalBackend::new(
        ClientPortalClient::new(base, true)?,
        Arc::new(AuditHmacKey::ephemeral()?),
    ))
}

fn transaction() -> Value {
    json!({"acctid":DEMO_ACCOUNT,"conid":CONTRACT,"date":"2026-03-19","type":"Dividend","cur":"USD","amt":"1.55","note":"private-field"})
}

#[test]
fn report_source_rejects_mismatched_clients_and_unsupported_backends() -> TestResult {
    use BrokerBackendKind::{ClientPortalGateway, Fake, SidecarRelay};
    let client = ClientPortalClient::new("http://127.0.0.1:5000/v1/api/".parse()?, true)?;
    for (kind, portal) in [
        (ClientPortalGateway, None),
        (Fake, Some(&client)),
        (SidecarRelay, Some(&client)),
        (SidecarRelay, None),
    ] {
        let err = ReportSource::resolve(kind, portal, &account()).err();
        assert_eq!(
            err.map(|e| e.code),
            Some(ErrorCode::BrokerCapabilityUnavailable)
        );
    }
    Ok(())
}

#[test]
fn report_schemas_require_one_instrument_and_bound_the_history() -> TestResult {
    let cash = jsonschema::validator_for(&schema(CASH))?;
    assert!(cash.is_valid(&json!({"account_id":DEMO_ACCOUNT})));
    assert!(!cash.is_valid(&args()));
    for name in [TRANSACTIONS, DIVIDENDS] {
        let validator = jsonschema::validator_for(&schema(name))?;
        assert!(validator.is_valid(&args()));
        for (field, value) in [
            ("currency", json!("US")),
            ("contract_id", json!("0")),
            ("contract_id", json!("9999999999999999999")),
            ("days", json!(0)),
            ("days", json!(366)),
            ("days", json!("90")),
            ("token", json!("private-field")),
        ] {
            let mut input = args();
            input[field] = value;
            assert!(!validator.is_valid(&input));
        }
    }
    Ok(())
}

#[tokio::test]
async fn demo_reports_are_explicit_and_never_substitute_an_unknown_account_or_contract()
-> TestResult {
    let demo = create_demo_backend(Default::default())?;
    let id = account();
    let request = args();
    let run = |name| execute(demo.as_ref(), name, &id, &request);
    let cash = run(CASH).await?;
    assert_eq!(cash["source"], "demo");
    assert_eq!(
        cash["balances"]["USD"],
        json!({"cash":"25000.00","settled_cash":null})
    );
    assert_eq!(cash["base_total"], Value::Null);
    assert_eq!(cash["as_of"], "2026-05-14T00:00:00Z");
    let history = run(TRANSACTIONS).await?;
    assert_eq!(history["days"], 90);
    assert_eq!(history["transactions"][1]["quantity"], "10");
    assert_eq!(history["transactions"][1]["price"], "185");
    assert_eq!(history["includes_real_time"], false);
    assert!(history.get("dividends_by_currency").is_none());
    let dividends = run(DIVIDENDS).await?;
    assert_eq!(dividends["dividends_by_currency"], json!({"USD":"2.50"}));
    let mut query = args();
    query["days"] = json!(1);
    let recent = execute(demo.as_ref(), TRANSACTIONS, &account(), &query).await?;
    assert_eq!(recent["transactions"], dividends["transactions"]);
    for (field, value) in [("contract_id", "123"), ("currency", "EUR")] {
        query = args();
        query[field] = json!(value);
        assert!(
            execute(demo.as_ref(), TRANSACTIONS, &account(), &query)
                .await
                .is_err()
        );
    }
    assert!(
        execute(
            demo.as_ref(),
            CASH,
            &AccountId::from_static("DU9999999"),
            &json!({})
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn custom_cash_snapshot_rejects_mixed_accounts_duplicate_balances_and_untrusted_metadata()
-> TestResult {
    let dir = std::env::temp_dir().join(format!("ibkr-cash-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("portfolio_snapshot.json");
    let snapshot =
        json!({"account_id":DEMO_ACCOUNT,"cash_balances":[{"currency":"EUR","amount":"1"}]});
    let load = async |snapshot: Value| {
        std::fs::write(&path, snapshot.to_string())?;
        let fake = FakeBackend::new(FakeFixtureStore::new(&dir));
        TestResult::Ok(execute(&fake, CASH, &account(), &json!({})).await)
    };
    assert!(load(snapshot.clone()).await??["as_of"].is_null());
    let amounts:Vec<_>=(0..129u8).map(|i|json!({
        "currency":format!("A{}{}",char::from(b'A'+i/26),char::from(b'A'+i%26)), "amount":"0"
    })).collect();
    for (field, value) in [
        ("as_of", json!({"note":"private-field"})),
        ("as_of", json!("private-field")),
        ("account_id", json!("different")),
        ("cash_balances", json!([])),
        (
            "cash_balances",
            json!([{"currency":"EUR","amount":1},{"currency":"EUR","amount":2}]),
        ),
        ("cash_balances", json!(amounts)),
    ] {
        let mut bad = snapshot.clone();
        bad[field] = value;
        let err = load(bad).await?.err().ok_or("expected rejection")?;
        assert!(!err.to_string().contains("private-field"));
    }
    std::fs::remove_file(path)?;
    std::fs::remove_dir(dir)?;
    Ok(())
}

#[tokio::test]
async fn portal_checks_account_before_ledger_and_keeps_base_totals_separate() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(&server)?;
    Mock::given(method("GET"))
        .and(path("/v1/api/portfolio/accounts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"accountId":DEMO_ACCOUNT}])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path(format!("/v1/api/portfolio/{DEMO_ACCOUNT}/ledger")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "USD":{"acctcode":DEMO_ACCOUNT,"currency":"USD","cashbalance":100,"settledcash":"80.01","note":"private-field"},
            "EUR":{"currency":"EUR","cashbalance":-10,"settledcash":null},
            "BASE":{"cashbalance":"88.00"}
        }))).expect(1).mount(&server).await;
    let denied = execute(
        &backend,
        CASH,
        &AccountId::from_static("DU5555555"),
        &json!({}),
    )
    .await;
    assert_eq!(
        denied.err().map(|e| e.code),
        Some(ErrorCode::InputUnauthorizedAccount)
    );
    let report = execute(&backend, CASH, &account(), &json!({})).await?;
    assert_eq!(report["source"], "client_portal");
    assert_eq!(
        report["balances"],
        json!({
            "USD":{"cash":"100","settled_cash":"80.01"},"EUR":{"cash":"-10","settled_cash":null}
        })
    );
    assert_eq!(
        report["base_total"],
        json!({"cash":"88.00","settled_cash":null})
    );
    assert!(!report.to_string().contains("private-field"));
    Ok(())
}

#[test]
fn portal_cash_rejects_invalid_rows_without_returning_partial_balances() {
    for rows in [
        json!({}),
        json!({"USD":{"acctcode":"different","cashbalance":1}}),
        json!({"USD":{"currency":"EUR","cashbalance":1}}),
        json!({"BOGUS":{"cashbalance":1}}),
        json!({"USD":{"cashbalance":1},"EUR":{"cashbalance":null}}),
        json!({"EUR":{"cashbalance":1,"settledcash":"private-field"}}),
    ] {
        assert!(ledger(&account(), &rows).is_err());
    }
}

#[tokio::test]
async fn portal_requests_the_exact_window_and_totals_dividends_by_reported_currency() -> TestResult
{
    let server = MockServer::start().await;
    let backend = portal(&server)?;
    let mut input = args();
    input["days"] = json!(30);
    Mock::given(method("POST")).and(path("/v1/api/pa/transactions"))
        .and(body_json(json!({"acctIds":[DEMO_ACCOUNT],"conids":[CONTRACT],"currency":"USD","days":30})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "rc":0,"includesRealTime":true,"note":"private-field","transactions":[
                transaction(),
                {"acctid":DEMO_ACCOUNT,"conid":"265598","cur":"USD","type":"DIV","amt":"-0.05","date":"2026-03-18"},
                {"acctid":DEMO_ACCOUNT,"conid":CONTRACT,"cur":"EUR","type":"Cash Dividend","amt":"15.00","date":"2026-03-17"},
                {"acctid":DEMO_ACCOUNT,"conid":CONTRACT,"cur":"EUR","type":"Sell","amt":250.50,"qty":-5,"pr":"50.10","commission":"0.75","date":"Tue Mar 17 12:00:00 EST 2026"}
            ]}))).expect(2).mount(&server).await;
    let rows = execute(&backend, TRANSACTIONS, &account(), &input).await?;
    assert_eq!(rows["account_id"], DEMO_ACCOUNT);
    assert_eq!(rows["contract_id"], "265598");
    assert_eq!(rows["requested_currency"], "USD");
    assert_eq!(rows["includes_real_time"], true);
    assert_eq!(rows["days"], 30);
    assert_eq!(rows["transactions"][3]["quantity"], "-5");
    assert_eq!(rows["transactions"][3]["commission"], "0.75");
    assert!(!rows.to_string().contains("private-field"));
    let dividends = execute(&backend, DIVIDENDS, &account(), &input).await?;
    assert_eq!(
        dividends["dividends_by_currency"],
        json!({"EUR":"15.00","USD":"1.50"})
    );
    assert_eq!(dividends["transactions"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[test]
fn transactions_reject_mixed_invalid_overflowing_and_oversized_results() {
    let check = |data: Value| transaction_rows(&data, &account(), CONTRACT, true);
    for (field, value) in [
        ("acctid", json!("different")),
        ("conid", json!("1")),
        ("amt", Value::Null),
        ("cur", json!("invalid")),
        ("commission", json!("private-field")),
        ("type", json!("<private-field>")),
        ("date", json!("<private-field>")),
        ("amt", json!(Decimal::MAX)),
    ] {
        let mut bad = transaction();
        bad[field] = value;
        let err = check(json!({"rc":0,"transactions":[transaction(),bad]}));
        assert!(err.is_err());
        assert!(!format!("{err:?}").contains("private-field"));
    }
    for data in [
        json!({"rc":1}),
        json!({"rc":0}),
        json!({"rc":0,"transactions":vec![transaction();MAX_ROWS+1]}),
    ] {
        assert!(check(data).is_err());
    }
}
