use super::*;
use crate::internal::backend::factory::create_demo_backend;

const ACCOUNT: &str = "DU1234567";

fn account() -> AccountId {
    AccountId::from_static(ACCOUNT)
}

fn rows() -> Vec<Value> {
    vec![
        json!({"acctId":ACCOUNT,"conid":123,"position":1.5,"mktValue":90.25,"currency":"USD",
        "assetClass":"STK","sector":"Services","countryCode":"US","ticker":"ABC"}),
        json!({"contract_id":"234","quantity":"-1","market_value":"-9.75","currency":"USD",
        "asset_class":"STK","sector":"Services"}),
        json!({"conid":345,"position":10,"mktValue":500,"currency":"EUR"}),
    ]
}

#[tokio::test]
async fn demo_exposure_returns_a_reusable_snapshot() -> Result<()> {
    let demo = create_demo_backend(Default::default())?;
    let result = execute(
        demo.as_ref(),
        EXPOSURE,
        &account(),
        &json!({"account_id":ACCOUNT}),
    )
    .await?;
    assert_eq!(
        result["currencies"][0]["positions"][0]["gross_weight_pct"],
        "100"
    );
    assert_eq!(result["snapshot"]["positions"][0]["quantity"], "10");
    assert_eq!(result["snapshot"]["account_id"], ACCOUNT);
    assert_eq!(schema(EXPOSURE)["additionalProperties"], false);
    assert!(
        execute(demo.as_ref(), "unknown", &account(), &json!({}))
            .await
            .is_err()
    );
    assert_eq!(schema("unknown"), false);
    Ok(())
}

#[test]
fn exposure_keeps_currency_buckets_separate_and_counts_shorts_by_magnitude() -> Result<()> {
    let result = exposure(&account(), &parse(&rows(), &account())?)?;
    assert_eq!(result["currencies"][0]["gross_market_value"], "500");
    let usd = &result["currencies"][1];
    assert_eq!(usd["net_market_value"], "80.50");
    assert_eq!(usd["gross_market_value"], "100.00");
    assert_eq!(usd["positions"][0]["gross_weight_pct"], "90.25");
    assert_eq!(usd["by_asset_class"][0]["gross_weight_pct"], "100");
    assert_eq!(usd["by_sector"][0]["gross_weight_pct"], "100");
    assert_eq!(usd["by_trading_country"][1]["name"], "unknown");
    assert_eq!(usd["by_trading_country"][1]["gross_weight_pct"], "9.75");
    assert_eq!(weight(Decimal::ZERO, Decimal::ZERO), None);
    Ok(())
}

#[test]
fn never_returns_partial_exposure_for_unknown_or_inconsistent_rows() {
    for (key, value) in [
        ("conid", json!(0)),
        ("acctId", json!("different")),
        ("currency", json!("?")),
        ("position", Value::Null),
        ("mktValue", json!("NaN")),
    ] {
        let mut input = rows();
        input[0][key] = value;
        assert!(parse(&input, &account()).is_err());
    }
    let mut input = rows();
    input.push(input[0].clone());
    assert!(parse(&input, &account()).is_err());
    assert!(parse(&vec![Value::Null; MAX_POSITIONS + 1], &account()).is_err());
    assert!(decimal(&json!("99999999999999999999999999999999")).is_none());
}

#[test]
fn overflow_is_an_error_and_empty_books_have_no_artificial_totals() -> Result<()> {
    let mut input = rows();
    input[0]["mktValue"] = json!(Decimal::MAX.to_string());
    assert!(exposure(&account(), &parse(&input, &account())?).is_err());
    assert_eq!(exposure(&account(), &Book::new())?["currencies"], json!([]));
    Ok(())
}
