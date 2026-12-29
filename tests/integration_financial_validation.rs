#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::domain::{
    AccountMode, AssetClass, AuditEventId, ContractCandidate, ContractId, CurrencyCode,
    LocalUserId, Money, OrderContractInput, OrderIntent, OrderIntentId, PreviewOrderType,
};
use ibkr_agent_gateway::testing::orders::{build_validated_order, create_order_preview};
use ibkr_agent_gateway::testing::risk::{
    RiskDecision, RiskPolicy, evaluate_live_limits, run_risk_checks, validate_order_intent,
};
use rust_decimal::Decimal;
use time::OffsetDateTime;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn intent() -> Result<OrderIntent, Box<dyn std::error::Error>> {
    let order = live::validated_order(live::account_id())?;
    Ok(OrderIntent {
        intent_id: OrderIntentId::new(),
        account_id: order.account_id,
        account_mode: AccountMode::Paper,
        contract: OrderContractInput::Query {
            symbol: "AAPL".into(),
            asset_class: AssetClass::Stock,
            currency: currency("USD"),
            exchange: None,
        },
        side: order.side,
        quantity: order.quantity,
        order_type: order.order_type,
        limit_price: order.limit_price,
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: order.time_in_force,
        rationale: None,
        created_by: LocalUserId::from_static("operator"),
        created_at: OffsetDateTime::now_utc(),
    })
}
fn currency(value: &str) -> CurrencyCode {
    CurrencyCode::new(value).unwrap_or_else(|| unreachable!("valid test currency"))
}
fn policy() -> RiskPolicy {
    RiskPolicy {
        enabled: true,
        ..RiskPolicy::default()
    }
}
fn refused(decision: RiskDecision, code: &str) {
    assert!(
        matches!(decision, RiskDecision::Refuse { refusals } if refusals.iter().any(|r| r.code == code)),
        "expected {code}"
    );
}
fn contract() -> ContractCandidate {
    ContractCandidate {
        contract_id: ContractId::from_static("265598"),
        symbol: "AAPL".into(),
        description: None,
        asset_class: AssetClass::Stock,
        exchange: None,
        currency: currency("USD"),
        is_unique_match: true,
    }
}

#[test]
fn nonpositive_limit_and_stop_prices_are_refused_at_both_validation_entrypoints() -> TestResult {
    for order_type in [
        PreviewOrderType::Limit,
        PreviewOrderType::Stop,
        PreviewOrderType::StopLimit,
    ] {
        for amount in [Decimal::ZERO, -Decimal::ONE] {
            let mut candidate = intent()?;
            candidate.order_type = order_type;
            candidate.limit_price = Some(Money {
                amount,
                currency: currency("USD"),
            });
            candidate.stop_price = Some(Money {
                amount,
                currency: currency("USD"),
            });
            assert!(validate_order_intent(&candidate, &policy()).is_err());
            refused(
                run_risk_checks(&candidate, &policy()),
                "ORDER_PRICE_INVALID",
            );
        }
    }
    Ok(())
}

#[test]
fn trailing_percent_is_strictly_between_zero_and_one_hundred() -> TestResult {
    for percent in [
        Decimal::ZERO,
        -Decimal::ONE,
        Decimal::from(100),
        Decimal::from(101),
    ] {
        let mut candidate = intent()?;
        candidate.order_type = PreviewOrderType::TrailingStop;
        candidate.limit_price = None;
        candidate.trailing_percent = Some(percent);
        assert!(validate_order_intent(&candidate, &policy()).is_err());
        refused(
            run_risk_checks(&candidate, &policy()),
            "ORDER_TRAILING_OFFSET_INVALID",
        );
    }
    Ok(())
}

#[test]
fn contract_and_price_currency_must_match() -> TestResult {
    let mut candidate = intent()?;
    candidate
        .limit_price
        .as_mut()
        .ok_or("missing price")?
        .currency = currency("EUR");
    refused(
        run_risk_checks(&candidate, &policy()),
        "ORDER_CURRENCY_MISMATCH",
    );
    assert!(build_validated_order(&candidate, &contract(), vec![], 60).is_err());
    Ok(())
}

#[test]
fn policy_currency_mismatch_refuses_preview_and_live() -> TestResult {
    let candidate = intent()?;
    let mut preview_policy = policy();
    preview_policy.max_notional = Some(Money {
        amount: Decimal::from(1000),
        currency: currency("EUR"),
    });
    refused(
        run_risk_checks(&candidate, &preview_policy),
        "ORDER_CURRENCY_MISMATCH",
    );
    let order = live::validated_order(live::account_id())?;
    let mut live_policy = live::live_limit_policy()?;
    live_policy
        .max_notional
        .as_mut()
        .ok_or("missing limit")?
        .currency = currency("EUR");
    refused(
        evaluate_live_limits(&order, &live_policy, &live::live_limit_context()?),
        "LIVE_CURRENCY_MISMATCH",
    );
    Ok(())
}

#[test]
fn session_currency_mismatch_and_missing_exposure_refuse_live() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    context
        .session_notional
        .as_mut()
        .ok_or("missing exposure")?
        .currency = currency("EUR");
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_CURRENCY_MISMATCH",
    );
    context.session_notional = None;
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_NOTIONAL_UNAVAILABLE",
    );
    Ok(())
}

#[test]
fn decimal_overflow_refuses_risk_and_preview_instead_of_panicking() -> TestResult {
    let mut candidate = intent()?;
    candidate
        .limit_price
        .as_mut()
        .ok_or("missing price")?
        .amount = Decimal::MAX;
    candidate.quantity.value = Decimal::from(2);
    let mut preview_policy = policy();
    preview_policy.max_notional = Some(Money {
        amount: Decimal::MAX,
        currency: currency("USD"),
    });
    refused(
        run_risk_checks(&candidate, &preview_policy),
        "ORDER_NOTIONAL_OVERFLOW",
    );
    assert!(build_validated_order(&candidate, &contract(), vec![], 60).is_err());
    let mut order = live::validated_order(live::account_id())?;
    order.quantity = candidate.quantity;
    order.limit_price = candidate.limit_price;
    assert!(create_order_preview(&order, AuditEventId::new(), None, None).is_err());
    refused(
        evaluate_live_limits(
            &order,
            &live::live_limit_policy()?,
            &live::live_limit_context()?,
        ),
        "LIVE_NOTIONAL_OVERFLOW",
    );
    Ok(())
}

#[test]
fn session_total_overflow_fails_closed() -> TestResult {
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    context
        .session_notional
        .as_mut()
        .ok_or("missing exposure")?
        .amount = Decimal::MAX;
    refused(
        evaluate_live_limits(&order, &live::live_limit_policy()?, &context),
        "LIVE_NOTIONAL_OVERFLOW",
    );
    Ok(())
}

#[test]
fn unpriced_orders_cannot_bypass_configured_notional_limits() -> TestResult {
    let mut order = live::validated_order(live::account_id())?;
    order.order_type = PreviewOrderType::Stop;
    order.stop_price = order.limit_price.take();
    refused(
        evaluate_live_limits(
            &order,
            &live::live_limit_policy()?,
            &live::live_limit_context()?,
        ),
        "LIVE_NOTIONAL_UNAVAILABLE",
    );
    Ok(())
}

#[test]
fn an_ignored_limit_cannot_make_a_stop_appear_bounded() -> TestResult {
    for kind in [PreviewOrderType::Stop, PreviewOrderType::TrailingStop] {
        let mut candidate = intent()?;
        candidate.order_type = kind;
        match kind {
            PreviewOrderType::Stop => candidate.stop_price = candidate.limit_price.clone(),
            _ => candidate.trailing_percent = Some(Decimal::ONE),
        }
        assert!(validate_order_intent(&candidate, &policy()).is_err());
        refused(
            run_risk_checks(&candidate, &policy()),
            "ORDER_LIMIT_PRICE_INCOMPATIBLE",
        );
        let mut old = live::validated_order(live::account_id())?;
        old.order_type = kind;
        old.stop_price = candidate.stop_price;
        old.trailing_percent = candidate.trailing_percent;
        refused(
            evaluate_live_limits(
                &old,
                &live::live_limit_policy()?,
                &live::live_limit_context()?,
            ),
            "LIVE_LIMIT_PRICE_INCOMPATIBLE",
        );
    }
    Ok(())
}

#[test]
fn unsupported_preview_controls_are_explicitly_reported() -> TestResult {
    let mut policy = policy();
    policy.max_order_count_per_window = Some(2);
    policy.requires_approval_for_preview = true;
    let RiskDecision::Allow { warnings } = run_risk_checks(&intent()?, &policy) else {
        return Err("unexpected refusal".into());
    };
    for code in [
        "ORDER_FREQUENCY_NOT_EVALUATED",
        "ORDER_FRESHNESS_NOT_EVALUATED",
        "ORDER_APPROVAL_NOT_EVALUATED",
    ] {
        assert!(
            warnings.iter().any(|warning| warning.code == code),
            "missing {code}"
        );
    }
    Ok(())
}

#[test]
fn preview_must_bind_the_requested_symbol_class_and_explicit_listing() -> TestResult {
    let order = intent()?;
    let mut resolved = contract();
    resolved.symbol = "MSFT".into();
    assert!(build_validated_order(&order, &resolved, vec![], 60).is_err());
    resolved.symbol = "aapl".into();
    build_validated_order(&order, &resolved, vec![], 60)?;
    resolved.asset_class = AssetClass::Etf;
    assert!(build_validated_order(&order, &resolved, vec![], 60).is_err());
    resolved.asset_class = AssetClass::Stock;
    let mut routed = order;
    if let OrderContractInput::Query { exchange, .. } = &mut routed.contract {
        *exchange = Some("NASDAQ".into());
    }
    assert!(build_validated_order(&routed, &resolved, vec![], 60).is_err());
    resolved.exchange = Some("NYSE".into());
    assert!(build_validated_order(&routed, &resolved, vec![], 60).is_err());
    resolved.exchange = Some("NASDAQ".into());
    build_validated_order(&routed, &resolved, vec![], 60)?;
    Ok(())
}
