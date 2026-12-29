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
    let result = exposure(&account(), &parse(&rows(), &account())?, None)?;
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
        ("conid", json!("1234567890123456789")),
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
    assert!(exposure(&account(), &parse(&input, &account())?, None).is_err());
    assert_eq!(
        exposure(&account(), &Book::new(), None)?["currencies"],
        json!([])
    );
    Ok(())
}

#[test]
fn stress_applies_combined_filters_and_signed_changes() -> Result<()> {
    let book = parse(&rows(), &account())?;
    let shock = Decimal::from(-20);
    let all = stress(&book, shock, &json!({}))?;
    assert_eq!(all["currencies"][0]["change"], "-100");
    assert_eq!(all["currencies"][1]["change"], "-16.1");
    let args = json!({"currency":"USD","contract_id":"234"});
    let selected = stress(&book, shock, &args)?;
    assert_eq!(selected["currencies"].as_array().map(Vec::len), Some(1));
    assert_eq!(selected["currencies"][0]["change"], "1.95");
    assert_eq!(
        selected["currencies"][0]["positions"][0]["shocked_market_value"],
        "-7.8"
    );
    assert!(stress(&book, shock, &json!({"currency":"EUR","contract_id":"123"})).is_err());
    Ok(())
}

#[tokio::test]
async fn stress_validates_range_and_scope_of_the_shock()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let demo = create_demo_backend(Default::default())?;
    let input = jsonschema::validator_for(&schema(STRESS))?;
    let mut args = json!({"account_id":ACCOUNT,"shock_pct":"-100","currency":"USD"});
    assert!(input.is_valid(&args));
    let out = execute(demo.as_ref(), STRESS, &account(), &args).await?;
    assert_eq!(out["currencies"][0]["change"], "-2000");
    assert_eq!(out["simulation"], true);
    for value in [json!("100.001"), json!("-101"), json!("2.56789"), json!(10)] {
        args["shock_pct"] = value;
        assert!(!input.is_valid(&args));
        assert!(
            execute(demo.as_ref(), STRESS, &account(), &args)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn rebalance_compares_targets_without_orders_or_cross_currency_sums()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let demo = create_demo_backend(Default::default())?;
    let input = jsonschema::validator_for(&schema(REBALANCE))?;
    let mut args = json!({"account_id":ACCOUNT,"targets":[
        {"currency":"USD","contract_id":"265598","target_pct":"70"},
        {"currency":"USD","contract_id":"365598","target_pct":"30.0000"}
    ]});
    assert!(input.is_valid(&args));
    let out = execute(demo.as_ref(), REBALANCE, &account(), &args).await?;
    let positions = &out["currencies"][0]["positions"];
    assert_eq!(positions[0]["delta_percentage_points"], "-30");
    assert_eq!(positions[1]["delta_percentage_points"], "30");
    assert_eq!(out["simulation"], true);
    args["targets"][0]["qty"] = json!("1");
    assert!(!input.is_valid(&args));
    Ok(())
}

#[test]
fn targets_must_be_unique_and_balanced_within_each_currency() -> Result<()> {
    for values in [
        json!([]),
        json!([{"contract_id":"0","currency":"USD","target_pct":"100"}]),
        json!([{"contract_id":"123","target_pct":"100"}]),
        json!([{"contract_id":"123","currency":"USD","target_pct":"50"},{"contract_id":"123","currency":"USD","target_pct":"50"}]),
        json!([{"contract_id":"123","currency":"USD","target_pct":"50"},{"contract_id":"345","currency":"EUR","target_pct":"50"}]),
        json!([{"contract_id":"123","currency":"USD","target_pct":"-10"}]),
        json!([{"contract_id":"123","currency":"USD","target_pct":"101"}]),
    ] {
        assert!(rebalance::targets(&values).is_err());
    }
    let book = parse(&rows(), &account())?;
    for (id, currency) in [("123", "EUR"), ("234", "GBP")] {
        let targets = rebalance::targets(
            &json!([{"contract_id":id,"currency":currency,"target_pct":"100"}]),
        )?;
        assert!(rebalance::compare(&book, &targets).is_err());
    }
    let targets =
        rebalance::targets(&json!([{"contract_id":"234","currency":"USD","target_pct":"100"}]))?;
    let result = rebalance::compare(&book, &targets)?;
    let positions = &result["currencies"][0]["positions"];
    assert_eq!(positions[0]["delta_percentage_points"], "-90.25");
    assert_eq!(positions[1]["delta_percentage_points"], "90.25");
    let mut empty = rows();
    empty[0]["mktValue"] = json!(0);
    assert!(rebalance::compare(&parse(&empty[..1], &account())?, &targets).is_err());
    Ok(())
}

#[tokio::test]
async fn changes_accept_exact_exposure_snapshot_and_reject_wrong_or_partial_baselines()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let demo = create_demo_backend(Default::default())?;
    let input = jsonschema::validator_for(&schema(CHANGES))?;
    let current = execute(
        demo.as_ref(),
        EXPOSURE,
        &account(),
        &json!({"account_id":ACCOUNT}),
    )
    .await?;
    let mut args = json!({"account_id":ACCOUNT,"previous":current["snapshot"]});
    assert!(input.is_valid(&args));
    let out = execute(demo.as_ref(), CHANGES, &account(), &args).await?;
    assert_eq!(out["unchanged_count"], 1);
    assert_eq!(out["changes"], json!([]));
    args["previous"]["account_id"] = json!("different");
    assert!(
        execute(demo.as_ref(), CHANGES, &account(), &args)
            .await
            .is_err()
    );
    args["previous"]["account_id"] = json!(ACCOUNT);
    args["previous"]["positions"][0]["market_value"] = Value::Null;
    assert!(!input.is_valid(&args));
    assert!(
        execute(demo.as_ref(), CHANGES, &account(), &args)
            .await
            .is_err()
    );
    assert!(!input.is_valid(&json!({"account_id":ACCOUNT})));
    Ok(())
}

#[test]
fn changes_distinguish_quantity_value_and_currency_without_inferring_trades() -> Result<()> {
    let mut values = rows();
    let previous = parse(&values, &account())?;
    values[0]["position"] = json!(1.25);
    values[0]["mktValue"] = json!(80);
    values[1]["currency"] = json!("GBP");
    let current = parse(&values, &account())?;
    let out = changes::compare(&previous, &current)?;
    assert_eq!(out["unchanged_count"], 1);
    assert_eq!(
        out["changes"],
        json!([
            {"status":"added","contract_id":"234","quantity_change":"-1","market_value_change":"-9.75","currency":"GBP"},
            {"status":"changed","contract_id":"123","quantity_change":"-0.25","market_value_change":"-10.25","currency":"USD"},
            {"status":"removed","contract_id":"234","quantity_change":"1","market_value_change":"9.75","currency":"USD"},
        ])
    );
    values[0]["mktValue"] = json!(Decimal::MIN);
    assert!(changes::compare(&previous, &parse(&values, &account())?).is_err());
    Ok(())
}

#[tokio::test]
async fn concentration_threshold_is_optional_bounded_and_exclusive()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let demo = create_demo_backend(Default::default())?;
    let validator = jsonschema::validator_for(&schema(EXPOSURE))?;
    let mut args = json!({"account_id":ACCOUNT});
    for (threshold, expected) in [
        (None, Value::Null),
        (Some("0"), json!(true)),
        (Some("99.9999"), json!(true)),
        (Some("100"), json!(false)),
    ] {
        if let Some(value) = threshold {
            args["alert_above_pct"] = json!(value);
        }
        assert!(validator.is_valid(&args));
        let out = execute(demo.as_ref(), EXPOSURE, &account(), &args).await?;
        assert_eq!(out["alert_above_pct"], json!(threshold));
        assert_eq!(
            out["currencies"][0]["positions"][0]["above_threshold"],
            expected
        );
    }
    for value in [json!("-1"), json!(10), json!("100.001")] {
        args["alert_above_pct"] = value;
        assert!(!validator.is_valid(&args));
        assert!(
            execute(demo.as_ref(), EXPOSURE, &account(), &args)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn concentration_is_compared_before_rounding_and_is_undefined_at_zero_gross() -> Result<()> {
    let mut input = rows();
    input[0]["mktValue"] = json!("49.9999999");
    input[1]["market_value"] = json!("-50.0000001");
    input[2]["mktValue"] = json!(0);
    let output = exposure(
        &account(),
        &parse(&input, &account())?,
        Some(Decimal::from(50)),
    )?;
    let currencies = &output["currencies"];
    assert_eq!(
        currencies[0]["positions"][0]["above_threshold"],
        Value::Null
    );
    assert_eq!(currencies[1]["positions"][0]["above_threshold"], false);
    assert_eq!(currencies[1]["positions"][1]["above_threshold"], true);
    Ok(())
}
