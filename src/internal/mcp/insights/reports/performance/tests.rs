use super::super::{DEMO_ACCOUNT, execute, tests::portal};
use super::*;
use crate::internal::backend::factory::create_demo_backend;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path, query_param},
};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn incomplete_or_incomparable_series_never_produce_a_benchmark() -> TestResult {
    let backend = create_demo_backend(Default::default())?;
    let sample = demo(DEMO_ACCOUNT, "7D");
    let mut without_nav = sample.clone();
    without_nav["nav"] = Value::Null;
    let series = Series::parse(&without_nav, DEMO_ACCOUNT)?;
    let summary = series.summary()?;
    for field in ["baseline_date", "start_nav", "end_nav"] {
        assert_eq!(summary.get(field), Some(&Value::Null));
    }
    assert!(series.benchmark(&*backend, "265598", "7D").await.is_err());
    let mut series = Series::parse(&sample, DEMO_ACCOUNT)?;
    assert!(
        series
            .benchmark(&*backend, "265598", "unknown")
            .await
            .is_err()
    );
    series.measure = "MWR".into();
    assert!(series.benchmark(&*backend, "265598", "7D").await.is_err());
    Ok(())
}

#[test]
fn rejects_mismatched_accounts_dates_lengths_and_malformed_nav() {
    let data = demo(DEMO_ACCOUNT, "7D");
    for (field, value) in [
        ("rc", json!(400)),
        ("included", json!(["foreign"])),
        ("pm", json!("other")),
        ("cps/data/0/id", json!("foreign")),
        ("nav/data/0/id", json!("foreign")),
        ("nav/data/0/baseCurrency", json!("EUR")),
        ("cps/freq", json!("M")),
        ("cps/data", json!([])),
        ("cps/data/0/returns", json!([1])),
        ("cps/dates/1", json!("20260511")),
        ("cps/dates/0", json!("not a date")),
        ("nav/data/0/navs", json!([])),
        ("nav/data/0/startNAV/date", json!("20260630")),
    ] {
        let mut bad = data.clone();
        let pointer = format!("/{field}");
        if let Some(v) = bad.pointer_mut(&pointer) {
            *v = value
        }
        assert!(Series::parse(&bad, DEMO_ACCOUNT).is_err(), "{field}");
    }
}

#[test]
fn risk_counts_complete_days_and_rejects_an_ambiguous_baseline() -> TestResult {
    let mut sample = demo(DEMO_ACCOUNT, "7D");
    sample["nav"]["data"][0]["startNAV"]["date"] = json!("20260511");
    sample["nav"]["dates"] = json!(["20260511", "20260512", "20260513"]);
    sample["cps"]["dates"] = sample["nav"]["dates"].clone();
    sample["nav"]["data"][0]["navs"] = json!([100000, 110000, 132000]);
    sample["cps"]["data"][0]["returns"] = json!(["0", "0.10", "0.32"]);
    let risk = Series::parse(&sample, DEMO_ACCOUNT)?.risk()?;
    assert_eq!(risk["daily_observations"], 2);
    assert_eq!(risk["worst_day_pct"], "10");
    assert_eq!(risk["daily_sample_volatility_pct"], "7.07106781");

    sample["cps"]["data"][0]["returns"][0] = json!("0.01");
    assert!(Series::parse(&sample, DEMO_ACCOUNT)?.risk().is_err());

    sample["nav"]["dates"] = json!(["20260511", "20260512"]);
    sample["cps"]["dates"] = sample["nav"]["dates"].clone();
    sample["nav"]["data"][0]["navs"] = json!([100000, 110000]);
    sample["cps"]["data"][0]["returns"] = json!(["0", "0.10"]);
    assert!(Series::parse(&sample, DEMO_ACCOUNT)?.risk().is_err());

    // A flat first day after the baseline is a valid observation.
    sample["nav"]["data"][0]["startNAV"]["date"] = json!("20260508");
    let risk = Series::parse(&sample, DEMO_ACCOUNT)?.risk()?;
    assert_eq!(risk["daily_observations"], 2);
    assert_eq!(risk["worst_day_pct"], "0");
    Ok(())
}

#[tokio::test]
async fn one_day_is_only_available_for_performance() -> TestResult {
    let input = json!({"account_id":DEMO_ACCOUNT, "period":"1D"});
    let risk = jsonschema::validator_for(&schema(true))?;
    assert!(!risk.is_valid(&input));
    assert!(risk.is_valid(&json!({"account_id":DEMO_ACCOUNT,"period":"7D"})));
    assert!(jsonschema::validator_for(&schema(false))?.is_valid(&input));
    let server = MockServer::start().await;
    let backend = portal(&server)?;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(demo(DEMO_ACCOUNT, "7D")))
        .expect(0)
        .mount(&server)
        .await;
    let account = AccountId::from_static(DEMO_ACCOUNT);
    assert!(
        execute(&backend, "ibkr_portfolio_risk", &account, &input)
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn risk_uses_chained_returns_and_declines_insufficient_or_non_twr_data() -> TestResult {
    let mut series = Series::parse(&demo(DEMO_ACCOUNT, "7D"), DEMO_ACCOUNT)?;
    series.returns = vec![Decimal::new(1, 1), Decimal::new(-1, 2)]; // +10%, then -10%.
    let risk = series.risk()?;
    assert_eq!(risk["worst_day_pct"], "-10");
    assert_eq!(risk["max_drawdown_pct"], "-10");
    assert_eq!(risk["daily_sample_volatility_pct"], "14.14213562");
    series.measure = "MWR".into();
    assert!(series.risk().is_err());
    series.measure = "TWR".into();
    for invalid_values in [
        vec![Decimal::ZERO],
        vec![Decimal::NEGATIVE_ONE, Decimal::ZERO],
        vec![Decimal::ZERO, Decimal::MAX],
    ] {
        series.returns = invalid_values;
        assert!(series.risk().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn demo_compares_only_aligned_prices_in_the_same_currency() -> TestResult {
    let backend = create_demo_backend(Default::default())?;
    let account = AccountId::from_static(DEMO_ACCOUNT);
    let name = "ibkr_portfolio_performance";
    let args = json!({"benchmark_contract_id":"265598","include_series":true});
    let report = execute(backend.as_ref(), name, &account, &args).await?;
    assert_eq!(report["source"], "demo");
    assert_eq!(report["sample_window"], true);
    assert_eq!(report["baseline_date"], "2026-05-08");
    assert_eq!(report["end"], "2026-05-14");
    assert_eq!(report["observations"], 4);
    assert_eq!(report["series"].as_array().ok_or("series")?.len(), 4);
    assert_eq!(report["benchmark"]["basis"], "closing_price_only");
    assert_eq!(report["return_pct"], "0");
    let risk = execute(
        backend.as_ref(),
        "ibkr_portfolio_risk",
        &account,
        &json!({}),
    )
    .await?;
    assert_eq!(risk["risk"]["max_drawdown_pct"], "-2.94117647");
    for period in ["1D", "7D", "MTD", "1M", "YTD", "1Y"] {
        let r = execute(backend.as_ref(), name, &account, &json!({"period":period})).await?;
        assert_eq!(r["requested_period"], period);
        assert!(r.get("series").is_none());
    }
    let mut series = Series::parse(&demo(DEMO_ACCOUNT, "7D"), DEMO_ACCOUNT)?;
    series.currency = "EUR".into();
    assert!(
        series
            .benchmark(backend.as_ref(), "265598", "7D")
            .await
            .is_err()
    );
    series.baseline = None;
    assert!(
        series
            .benchmark(backend.as_ref(), "265598", "7D")
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn benchmark_fetches_the_close_before_the_report_window() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(&server)?;
    for (endpoint, response) in [
        ("accounts", json!({})),
        (
            "contract/265598/info",
            json!({"conid":265598, "currency":"USD"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/api/iserver/{endpoint}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server)
            .await;
    }
    let bar = |day: Date, close: u32| {
        let timestamp = day.midnight().assume_utc().unix_timestamp() * 1_000;
        json!({"t":timestamp,"o":close,"h":close,"l":close,"c":close,"v":100})
    };
    for (period, history, baseline) in [
        ("7D", "1m", "20260506"),
        ("1M", "3m", "20260413"),
        ("1Y", "2y", "20250513"),
    ] {
        let mut sample = demo(DEMO_ACCOUNT, period);
        sample["nav"]["data"][0]["startNAV"]["date"] = json!(baseline);
        let mut series = Series::parse(&sample, DEMO_ACCOUNT)?;
        let (start, nav) = series.baseline.ok_or("baseline")?;
        let end = *series.dates.last().ok_or("end")?;
        Mock::given(method("GET"))
            .and(path("/v1/api/iserver/marketdata/history"))
            .and(query_param("period", history))
            .and(query_param("bar", "1d"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "volumeFactor":1, "data":[bar(start,100),bar(end,110)]
            })))
            .expect(2)
            .mount(&server)
            .await;
        let comparison = series.benchmark(&backend, "265598", period).await?;
        assert_eq!(comparison["return_pct"], "10");
        series.baseline = Some((start - time::Duration::DAY, nav));
        assert!(series.benchmark(&backend, "265598", period).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn performance_preserves_ibkr_return_instead_of_dividing_nav_after_deposits() -> TestResult {
    let server = MockServer::start().await;
    let backend = portal(&server)?;
    let mut sample = demo(DEMO_ACCOUNT, "7D");
    sample["nav"]["data"][0]["navs"][3] = json!(150000);
    sample["extra"] = json!("private");
    Mock::given(method("POST"))
        .and(path("/v1/api/pa/performance"))
        .and(body_json(json!({"period":"7D","acctIds":[DEMO_ACCOUNT]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(sample))
        .expect(1)
        .mount(&server)
        .await;
    let result = execute(
        &backend,
        "ibkr_portfolio_performance",
        &AccountId::from_static(DEMO_ACCOUNT),
        &json!({"period":"7D"}),
    )
    .await?;
    assert_eq!(result["end_nav"], "150000");
    assert_eq!(result["return_pct"], "0");
    assert_eq!(result["source"], "client_portal");
    assert_eq!(result["sample_window"], false);
    assert!(!result.to_string().contains("private"));
    Ok(())
}
