#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    domain::{
        AccountMode, AssetClass, AuditEventId, ContractCandidate, CurrencyCode, ErrorCode,
        GatewayError, LocalUserId, Money, OrderContractInput, OrderIntent, OrderIntentId,
        PreviewOrderType, Quantity,
    },
    orders::{build_validated_order, create_order_preview},
    risk::{
        LiveGate, LiveTradingGate, RiskDecision, RiskPolicy, evaluate_live_limits,
        live_limit_context_for_order, missing_gate_refusals, refusal_for_gate, run_risk_checks,
        validate_order_intent,
    },
};
use rust_decimal::Decimal;
use time::OffsetDateTime;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn usd() -> CurrencyCode {
    CurrencyCode::new("USD").unwrap_or_else(|| unreachable!("valid test currency"))
}
fn eur() -> CurrencyCode {
    CurrencyCode::new("EUR").unwrap_or_else(|| unreachable!("valid test currency"))
}
fn money(amount: i64) -> Money {
    Money {
        amount: Decimal::from(amount),
        currency: usd(),
    }
}
fn intent() -> Result<OrderIntent, GatewayError> {
    let order = live::validated_order(live::account_id())?;
    Ok(OrderIntent {
        intent_id: OrderIntentId::new(),
        account_id: order.account_id,
        account_mode: AccountMode::Paper,
        contract: OrderContractInput::Query {
            symbol: "AAPL".into(),
            asset_class: AssetClass::Stock,
            currency: usd(),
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
fn policy() -> RiskPolicy {
    RiskPolicy {
        enabled: true,
        ..Default::default()
    }
}
fn refusal(decision: RiskDecision, code: &str) {
    assert!(
        matches!(decision,RiskDecision::Refuse{refusals} if refusals.iter().any(|v|v.code==code)),
        "missing refusal {code}"
    );
}
fn error<T>(result: Result<T, GatewayError>, code: ErrorCode) {
    assert_eq!(result.err().map(|e| e.code), Some(code));
}

#[test]
fn preview_risk_enforces_account_asset_fractional_quantity_and_notional_bounds() -> TestResult {
    let cases = [
        "disabled",
        "account",
        "asset",
        "zero",
        "negative",
        "fractional",
        "quantity",
        "notional",
    ];
    for case in cases {
        let mut candidate = intent()?;
        let mut policy = policy();
        let expected = match case {
            "disabled" => {
                policy.enabled = false;
                "ORDER_PREVIEW_DISABLED"
            }
            "account" => {
                policy.allowed_account_modes.clear();
                "ORDER_ACCOUNT_MODE_REFUSED"
            }
            "asset" => {
                policy.allowed_asset_classes.clear();
                "ORDER_ASSET_CLASS_REFUSED"
            }
            "zero" => {
                candidate.quantity.value = Decimal::ZERO;
                "ORDER_QUANTITY_INVALID"
            }
            "negative" => {
                candidate.quantity.value = -Decimal::ONE;
                "ORDER_QUANTITY_INVALID"
            }
            "fractional" => {
                candidate.quantity.value = Decimal::new(15, 1);
                "ORDER_FRACTIONAL_REFUSED"
            }
            "quantity" => {
                policy.max_quantity = Some(Quantity::new(Decimal::ZERO));
                "ORDER_QUANTITY_LIMIT_REFUSED"
            }
            _ => {
                policy.max_notional = Some(money(99));
                "ORDER_NOTIONAL_LIMIT_REFUSED"
            }
        };
        refusal(run_risk_checks(&candidate, &policy), expected);
    }
    let mut candidate = intent()?;
    candidate.quantity.value = Decimal::new(5, 1);
    let mut policy = policy();
    policy.allow_fractional = true;
    assert!(matches!(
        validate_order_intent(&candidate, &policy)?,
        RiskDecision::Allow { .. }
    ));
    Ok(())
}

#[test]
fn required_order_shape_fields_fail_before_preview_building() -> TestResult {
    for kind in [
        PreviewOrderType::Limit,
        PreviewOrderType::Stop,
        PreviewOrderType::StopLimit,
        PreviewOrderType::TrailingStop,
    ] {
        let mut candidate = intent()?;
        candidate.order_type = kind;
        candidate.limit_price = None;
        error(
            validate_order_intent(&candidate, &policy()),
            ErrorCode::OrderValidationFailed,
        );
        assert!(matches!(
            run_risk_checks(&candidate, &policy()),
            RiskDecision::Refuse { .. }
        ));
    }
    let mut candidate = intent()?;
    candidate.order_type = PreviewOrderType::StopLimit;
    candidate.stop_price = Some(money(99));
    candidate.limit_price = None;
    error(
        validate_order_intent(&candidate, &policy()),
        ErrorCode::OrderValidationFailed,
    );
    refusal(
        run_risk_checks(&candidate, &policy()),
        "ORDER_LIMIT_PRICE_REQUIRED",
    );
    candidate.limit_price = Some(money(100));
    candidate.stop_price = None;
    error(
        validate_order_intent(&candidate, &policy()),
        ErrorCode::OrderValidationFailed,
    );
    refusal(
        run_risk_checks(&candidate, &policy()),
        "ORDER_STOP_PRICE_REQUIRED",
    );
    candidate.order_type = PreviewOrderType::Market;
    refusal(
        run_risk_checks(&candidate, &policy()),
        "ORDER_MARKET_TYPE_REFUSED",
    );
    candidate.order_type = PreviewOrderType::TrailingStop;
    candidate.trailing_amount = Some(money(1));
    candidate.trailing_percent = Some(Decimal::ONE);
    error(
        validate_order_intent(&candidate, &policy()),
        ErrorCode::OrderValidationFailed,
    );
    refusal(
        run_risk_checks(&candidate, &policy()),
        "ORDER_TRAILING_OFFSET_REQUIRED",
    );
    candidate.trailing_percent = None;
    candidate.trailing_amount = Some(money(0));
    error(
        validate_order_intent(&candidate, &policy()),
        ErrorCode::OrderValidationFailed,
    );
    refusal(
        run_risk_checks(&candidate, &policy()),
        "ORDER_TRAILING_OFFSET_INVALID",
    );
    Ok(())
}

#[test]
fn supported_priced_order_shapes_estimate_cost_and_require_resolved_currency() -> TestResult {
    let candidate_contract = ContractCandidate {
        contract_id: live::validated_order(live::account_id())?.contract_id,
        symbol: "AAPL".into(),
        description: None,
        asset_class: AssetClass::Stock,
        exchange: None,
        currency: usd(),
        is_unique_match: true,
    };
    for kind in [
        PreviewOrderType::Limit,
        PreviewOrderType::Stop,
        PreviewOrderType::StopLimit,
        PreviewOrderType::TrailingStop,
    ] {
        let mut candidate = intent()?;
        candidate.order_type = kind;
        match kind {
            PreviewOrderType::Stop => {
                candidate.limit_price = None;
                candidate.stop_price = Some(money(99));
            }
            PreviewOrderType::StopLimit => candidate.stop_price = Some(money(99)),
            PreviewOrderType::TrailingStop => {
                candidate.limit_price = None;
                candidate.trailing_amount = Some(money(2));
            }
            _ => {}
        }
        assert!(matches!(
            validate_order_intent(&candidate, &policy())?,
            RiskDecision::Allow { .. }
        ));
        let order = build_validated_order(
            &candidate,
            &candidate_contract,
            vec!["test warning".into()],
            60,
        )?;
        let preview =
            create_order_preview(&order, AuditEventId::new(), Some(money(1)), Some(money(5)))?;
        assert!(preview.estimated_cost.amount > Decimal::ZERO);
        assert_eq!(preview.warnings, vec!["test warning"]);
    }
    for ttl in [u64::MAX, i64::MAX as u64] {
        error(
            build_validated_order(&intent()?, &candidate_contract, vec![], ttl),
            ErrorCode::ConfigInvalid,
        );
    }
    let mut mismatch = candidate_contract;
    mismatch.currency = eur();
    error(
        build_validated_order(&intent()?, &mismatch, vec![], 60),
        ErrorCode::OrderValidationFailed,
    );
    let mut id_candidate = intent()?;
    id_candidate.contract = OrderContractInput::ContractId {
        contract_id: mismatch.contract_id.clone(),
    };
    error(
        build_validated_order(&id_candidate, &mismatch, vec![], 60),
        ErrorCode::OrderValidationFailed,
    );
    let mut order = live::validated_order(live::account_id())?;
    order.order_type = PreviewOrderType::Market;
    order.limit_price = None;
    error(
        create_order_preview(&order, AuditEventId::new(), None, None),
        ErrorCode::OrderValidationFailed,
    );
    Ok(())
}

#[test]
fn live_risk_refuses_disabled_allowlists_counts_quantity_and_unavailable_exposure() -> TestResult {
    for case in [
        "disabled",
        "symbol",
        "asset",
        "quantity",
        "nonpositive",
        "frequency",
        "session",
        "negative exposure",
        "missing limit",
        "no exposure",
        "price",
        "trailing",
    ] {
        let mut order = live::validated_order(live::account_id())?;
        let mut policy = live::live_limit_policy()?;
        let mut context = live::live_limit_context()?;
        let expected = match case {
            "disabled" => {
                policy.enabled = false;
                "LIVE_LIMIT_POLICY_DISABLED"
            }
            "symbol" => {
                policy.allowed_symbols.clear();
                "LIVE_SYMBOL_REFUSED"
            }
            "asset" => {
                policy.allowed_asset_classes.clear();
                "LIVE_ASSET_CLASS_REFUSED"
            }
            "quantity" => {
                order.quantity.value = Decimal::from(11);
                "LIVE_QUANTITY_LIMIT_REFUSED"
            }
            "nonpositive" => {
                order.quantity.value = Decimal::ZERO;
                "LIVE_QUANTITY_INVALID"
            }
            "frequency" => {
                context.submitted_in_window = 5;
                "LIVE_FREQUENCY_LIMIT_REFUSED"
            }
            "session" => {
                context.submitted_in_session = 20;
                "LIVE_SESSION_ORDER_LIMIT_REFUSED"
            }
            "negative exposure" => {
                context.session_notional = Some(money(-1));
                "LIVE_NOTIONAL_UNAVAILABLE"
            }
            "missing limit" => {
                order.limit_price = None;
                "LIVE_NOTIONAL_UNAVAILABLE"
            }
            "no exposure" => {
                context.session_notional = None;
                "LIVE_NOTIONAL_UNAVAILABLE"
            }
            "price" => {
                order.stop_price = Some(money(0));
                "LIVE_PRICE_INVALID"
            }
            _ => {
                order.trailing_percent = Some(Decimal::from(100));
                "LIVE_PRICE_INVALID"
            }
        };
        refusal(evaluate_live_limits(&order, &policy, &context), expected);
    }
    Ok(())
}

#[test]
fn live_risk_handles_currency_midpoint_last_price_and_numeric_extremes() -> TestResult {
    let mut order = live::validated_order(live::account_id())?;
    let mut policy = live::live_limit_policy()?;
    let mut context = live::live_limit_context()?;
    order.stop_price = Some(Money {
        amount: Decimal::ONE,
        currency: eur(),
    });
    refusal(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_CURRENCY_MISMATCH",
    );
    order.stop_price = None;
    let snapshot = context.market_snapshot.as_mut().ok_or("missing snapshot")?;
    snapshot.bid = None;
    snapshot.ask = None;
    assert!(matches!(
        evaluate_live_limits(&order, &policy, &context),
        RiskDecision::Allow { .. }
    ));
    context
        .market_snapshot
        .as_mut()
        .ok_or("missing snapshot")?
        .last = None;
    refusal(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_MARKET_SNAPSHOT_MISSING",
    );
    let mut snapshot = live::market_snapshot();
    snapshot.bid.as_mut().ok_or("bid")?.amount = Decimal::MAX;
    snapshot.ask.as_mut().ok_or("ask")?.amount = Decimal::MAX;
    context.market_snapshot = Some(snapshot);
    refusal(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_MARKET_SNAPSHOT_MISSING",
    );
    policy.max_notional = None;
    policy.session_limit = None;
    order.limit_price.as_mut().ok_or("limit")?.amount = Decimal::MAX;
    let mut snapshot = live::market_snapshot();
    snapshot.bid = None;
    snapshot.ask = None;
    snapshot.last.as_mut().ok_or("last")?.amount = Decimal::new(1, 28);
    context.market_snapshot = Some(snapshot);
    refusal(
        evaluate_live_limits(&order, &policy, &context),
        "LIVE_PRICE_CALCULATION_OVERFLOW",
    );
    Ok(())
}

#[test]
fn missing_instrument_metadata_and_all_independent_gates_are_explicit() -> TestResult {
    let mut order = live::validated_order(live::account_id())?;
    order.symbol = None;
    error(
        live_limit_context_for_order(&order, None),
        ErrorCode::OrderValidationFailed,
    );
    order.symbol = Some("  ".into());
    error(
        live_limit_context_for_order(&order, None),
        ErrorCode::OrderValidationFailed,
    );
    order.symbol = Some("AAPL".into());
    order.asset_class = None;
    error(
        live_limit_context_for_order(&order, None),
        ErrorCode::OrderValidationFailed,
    );
    let closed = LiveTradingGate::all_closed();
    assert!(!closed.is_open());
    let refusals = missing_gate_refusals(&closed);
    assert_eq!(refusals.len(), 10);
    for gate in [
        LiveGate::FeatureEnabled,
        LiveGate::AccountAllowlisted,
        LiveGate::LiveScopeGranted,
        LiveGate::PreviewUnexpired,
        LiveGate::ApprovalRecord,
        LiveGate::IdempotencyKey,
        LiveGate::RiskPolicyPass,
        LiveGate::KillSwitchOpen,
        LiveGate::AuditAvailable,
        LiveGate::PaperToLiveChecklist,
    ] {
        let refusal = refusal_for_gate(gate);
        assert!(refusals.contains(&refusal));
        assert!(refusal.user_action.is_some());
    }
    Ok(())
}

async fn audit_db() -> Result<ibkr_agent_gateway::testing::audit::SqliteAuditWriter, GatewayError> {
    use ibkr_agent_gateway::testing::audit::{AuditHmacKey, SqliteAuditWriter};
    SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await
}
async fn persist_approved(
    db: &ibkr_agent_gateway::testing::audit::SqliteAuditWriter,
    mut order: ibkr_agent_gateway::testing::domain::ValidatedOrder,
) -> Result<
    (
        ibkr_agent_gateway::testing::domain::ValidatedOrder,
        ibkr_agent_gateway::testing::approval::ApprovalRecord,
    ),
    GatewayError,
> {
    order.limit_price = Some(money(200));
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    let approval = live::approval_for_order(order.account_id.clone(), &order);
    db.append_order_preview_for_mode(&preview, &order, approval.purpose.account_mode())
        .await?;
    db.append_approval(&approval).await?;
    Ok((order, approval))
}

#[tokio::test]
async fn cli_live_workflow_persists_replays_and_cancels_using_durable_gate() -> TestResult {
    use ibkr_agent_gateway::cli::commands::orders_live::{
        self, LiveCommandGates, LiveOrderCommandRuntime,
    };
    use ibkr_agent_gateway::testing::orders::{KillSwitch, LocalCandidateLiveWriter};
    let db = audit_db().await?;
    let fixtures = live::fresh_live_fixtures()?;
    let (order, approval) =
        persist_approved(&db, live::validated_order(live::account_id())?).await?;
    let config = live::live_config(order.account_id.clone());
    let policy = live::live_limit_policy()?;
    db.set_live_kill_switch(&KillSwitch::open(
        LocalUserId::from_static("operator"),
        "test workflow",
    ))
    .await?;
    let candidate = LocalCandidateLiveWriter;
    let runtime = || LiveOrderCommandRuntime {
        audit_writer: &db,
        backend: &fixtures.backend,
        writer: &candidate,
        live_config: &config,
        live_policy: Some(&policy),
    };
    let gates = LiveCommandGates {
        enable_live: true,
        live_scope: true,
        open_kill_switch: false,
        acknowledge_migration: true,
    };
    let approval_id = approval.approval_id.as_uuid().to_string();
    orders_live::submit(
        runtime(),
        order.account_id.as_str(),
        &approval_id,
        "cli-coverage-submit",
        gates,
        true,
    )
    .await?;
    orders_live::submit(
        runtime(),
        order.account_id.as_str(),
        &approval_id,
        "cli-coverage-submit",
        gates,
        true,
    )
    .await?;
    assert_eq!(db.pending_live_orders().await?.len(), 1);
    orders_live::cancel(
        runtime(),
        order.account_id.as_str(),
        "local-candidate-cli-coverage-submit",
        "cli-coverage-cancel",
        gates,
        true,
    )
    .await?;
    orders_live::cancel(
        runtime(),
        order.account_id.as_str(),
        "local-candidate-cli-coverage-submit",
        "cli-coverage-cancel",
        gates,
        true,
    )
    .await?;
    assert!(db.pending_live_orders().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn cli_live_refusing_writer_and_bad_arguments_do_not_leave_retryable_approval_reserved()
-> TestResult {
    use ibkr_agent_gateway::cli::commands::orders_live::{
        self, LiveCommandGates, LiveOrderCommandRuntime,
    };
    use ibkr_agent_gateway::testing::orders::{IdempotencyKey, KillSwitch, RefusingLiveWriter};
    let db = audit_db().await?;
    let fixtures = live::fresh_live_fixtures()?;
    let (order, approval) =
        persist_approved(&db, live::validated_order(live::account_id())?).await?;
    let config = live::live_config(order.account_id.clone());
    let policy = live::live_limit_policy()?;
    let refusing = RefusingLiveWriter;
    let runtime = || LiveOrderCommandRuntime {
        audit_writer: &db,
        backend: &fixtures.backend,
        writer: &refusing,
        live_config: &config,
        live_policy: Some(&policy),
    };
    let gates = LiveCommandGates {
        enable_live: true,
        live_scope: true,
        open_kill_switch: false,
        acknowledge_migration: true,
    };
    db.set_live_kill_switch(&KillSwitch::open(
        LocalUserId::from_static("operator"),
        "test refusal",
    ))
    .await?;
    let approval_id = approval.approval_id.as_uuid().to_string();
    error(
        orders_live::submit(
            runtime(),
            order.account_id.as_str(),
            &approval_id,
            "cli-refused",
            gates,
            true,
        )
        .await,
        ErrorCode::LiveTradingDisabled,
    );
    assert!(
        db.reserved_approvals(&IdempotencyKey::new("cli-refused")?)
            .await?
            .is_empty()
    );
    error(
        orders_live::cancel(
            runtime(),
            order.account_id.as_str(),
            "broker-1",
            "cli-cancel-refused",
            gates,
            true,
        )
        .await,
        ErrorCode::LiveTradingDisabled,
    );
    error(
        orders_live::cancel(
            runtime(),
            order.account_id.as_str(),
            "",
            "empty-broker-id",
            gates,
            true,
        )
        .await,
        ErrorCode::OrderValidationFailed,
    );
    let absent = ibkr_agent_gateway::testing::approval::ApprovalId::new();
    error(
        orders_live::submit(
            runtime(),
            order.account_id.as_str(),
            &absent.as_uuid().to_string(),
            "missing-approval",
            gates,
            true,
        )
        .await,
        ErrorCode::PaperApprovalRequired,
    );
    let absent_preview = live::approval(order.account_id.clone());
    db.append_approval(&absent_preview).await?;
    error(
        orders_live::submit(
            runtime(),
            order.account_id.as_str(),
            &absent_preview.approval_id.as_uuid().to_string(),
            "missing-preview",
            gates,
            true,
        )
        .await,
        ErrorCode::PaperApprovalRequired,
    );
    Ok(())
}

#[tokio::test]
async fn mcp_preview_parsing_and_policy_failures_preserve_boundary_errors() -> TestResult {
    use ibkr_agent_gateway::testing::{
        auth::{ORDERS_PREVIEW, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        mcp::order_workflows::{
            McpOrderWorkflowContext, handle_order_preview, handle_order_workflow_tool,
        },
    };
    use serde_json::json;
    let db = audit_db().await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &db,
    };
    let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
    let base = json!({"account_id":"DU1234567","symbol":"AAPL","side":"buy","quantity":"1","order_type":"limit","time_in_force":"day","limit_price":"100"});
    for (field, value, code) in [
        ("symbol", json!(null), ErrorCode::ConfigInvalid),
        ("side", json!("hold"), ErrorCode::OrderValidationFailed),
        ("quantity", json!("many"), ErrorCode::OrderValidationFailed),
        (
            "order_type",
            json!("algo"),
            ErrorCode::OrderValidationFailed,
        ),
        (
            "time_in_force",
            json!("ioc"),
            ErrorCode::OrderValidationFailed,
        ),
        ("currency", json!("US"), ErrorCode::OrderValidationFailed),
        (
            "limit_price",
            json!("NaN"),
            ErrorCode::OrderValidationFailed,
        ),
        ("quantity", json!("1.5"), ErrorCode::OrderPolicyRefused),
        ("order_type", json!("market"), ErrorCode::OrderPolicyRefused),
    ] {
        let mut args = base.clone();
        args[field] = value;
        error(handle_order_preview(&context, &scopes, &args).await, code);
    }
    for (kind, price_field) in [
        ("stop", "stop_price"),
        ("stop-limit", "stop_price"),
        ("trailing-stop", "trailing_amount"),
    ] {
        let mut args = base.clone();
        args["side"] = json!("sell");
        args["order_type"] = json!(kind);
        if kind != "stop-limit" {
            args.as_object_mut().ok_or("preview")?.remove("limit_price");
        }
        args[price_field] = json!("2");
        assert!(handle_order_preview(&context, &scopes, &args).await?["preview_id"].is_string());
    }
    error(
        handle_order_workflow_tool(&context, &scopes, "generic_unsafe_write", &base).await,
        ErrorCode::ReadonlyWriteForbidden,
    );
    error(
        handle_order_preview(
            &context,
            &ScopeSet::local_with_preview(Vec::<String>::new())?,
            &base,
        )
        .await,
        ErrorCode::AuthMissingScope,
    );
    Ok(())
}

#[tokio::test]
async fn mcp_paper_wrappers_and_runtime_writers_preserve_replay_failure_and_allowlists()
-> TestResult {
    use ibkr_agent_gateway::testing::{
        auth::{ORDERS_PAPER_CANCEL, ORDERS_PAPER_MODIFY, ORDERS_PAPER_SUBMIT, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        config::PaperTradingConfig,
        domain::AccountId,
        mcp::order_workflows::{
            McpOrderWorkflowContext, McpPaperOrderRuntime, handle_paper_cancel,
            handle_paper_cancel_with_runtime, handle_paper_modify,
            handle_paper_modify_with_runtime, handle_paper_submit,
            handle_paper_submit_with_runtime,
        },
        orders::{LocalCandidatePaperWriter, RefusingPaperWriter},
    };
    use serde_json::json;
    let db = audit_db().await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &db,
    };
    let scopes = ScopeSet::local_with_paper([
        ORDERS_PAPER_SUBMIT,
        ORDERS_PAPER_CANCEL,
        ORDERS_PAPER_MODIFY,
    ])?;
    let account = AccountId::from_static("DU1234567");
    let (order, approval) = persist_approved(&db, live::validated_order(account.clone())?).await?;
    let args = json!({"account_id":account.as_str(),"approval_id":approval.approval_id.as_uuid().to_string(),"idempotency_key":"paper-wrapper-submit"});
    let first = handle_paper_submit(&context, &scopes, &args).await?;
    assert_eq!(handle_paper_submit(&context, &scopes, &args).await?, first);
    let cancel = json!({"account_id":account.as_str(),"broker_order_id":"paper-existing","idempotency_key":"paper-wrapper-cancel"});
    let first = handle_paper_cancel(&context, &scopes, &cancel).await?;
    assert_eq!(
        handle_paper_cancel(&context, &scopes, &cancel).await?,
        first
    );
    let modify = json!({"account_id":account.as_str(),"broker_order_id":"paper-existing","idempotency_key":"paper-wrapper-modify","quantity":"2","limit_price":"100","time_in_force":"gtc"});
    let first = handle_paper_modify(&context, &scopes, &modify).await?;
    assert_eq!(
        handle_paper_modify(&context, &scopes, &modify).await?,
        first
    );
    let config = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![account.clone()],
    };
    let refusing = McpPaperOrderRuntime {
        config: &config,
        writer: &RefusingPaperWriter,
    };
    let mut args = cancel.clone();
    args["idempotency_key"] = json!("paper-refused-cancel");
    error(
        handle_paper_cancel_with_runtime(&context, &refusing, &scopes, &args).await,
        ErrorCode::PaperTradingDisabled,
    );
    let mut args = modify.clone();
    args["idempotency_key"] = json!("paper-refused-modify");
    error(
        handle_paper_modify_with_runtime(&context, &refusing, &scopes, &args).await,
        ErrorCode::PaperTradingDisabled,
    );
    let (_, approval) = persist_approved(&db, live::validated_order(account.clone())?).await?;
    let args = json!({"account_id":account.as_str(),"approval_id":approval.approval_id.as_uuid().to_string(),"idempotency_key":"paper-refused-submit"});
    error(
        handle_paper_submit_with_runtime(&context, &refusing, &scopes, &args).await,
        ErrorCode::PaperTradingDisabled,
    );
    assert!(
        db.reserved_approvals(&ibkr_agent_gateway::testing::orders::IdempotencyKey::new(
            "paper-refused-submit"
        )?)
        .await?
        .is_empty()
    );
    let unavailable = PaperTradingConfig {
        enabled: false,
        allowed_accounts: vec![account.clone()],
    };
    let disabled = McpPaperOrderRuntime {
        config: &unavailable,
        writer: &LocalCandidatePaperWriter,
    };
    error(
        handle_paper_submit_with_runtime(&context, &disabled, &scopes, &args).await,
        ErrorCode::PaperTradingDisabled,
    );
    let mut wrong = args.clone();
    wrong["account_id"] = json!("DU7654321");
    error(
        handle_paper_submit(&context, &scopes, &wrong).await,
        ErrorCode::PaperApprovalRequired,
    );
    let mut missing = args.clone();
    missing["approval_id"] = json!(
        ibkr_agent_gateway::testing::approval::ApprovalId::new()
            .as_uuid()
            .to_string()
    );
    error(
        handle_paper_submit(&context, &scopes, &missing).await,
        ErrorCode::PaperApprovalRequired,
    );
    let no_preview = live::approval(account.clone());
    db.append_approval(&no_preview).await?;
    missing["approval_id"] = json!(no_preview.approval_id.as_uuid().to_string());
    error(
        handle_paper_submit(&context, &scopes, &missing).await,
        ErrorCode::PaperApprovalRequired,
    );
    assert_eq!(order.account_id, account);
    Ok(())
}

#[tokio::test]
async fn mcp_modify_rejects_ambiguous_and_malformed_fields_before_idempotency() -> TestResult {
    use ibkr_agent_gateway::testing::{
        auth::{ORDERS_PAPER_MODIFY, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        mcp::order_workflows::{McpOrderWorkflowContext, handle_paper_modify},
    };
    use serde_json::json;
    let db = audit_db().await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let context = McpOrderWorkflowContext {
        backend: &backend,
        audit_writer: &db,
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PAPER_MODIFY])?;
    let base = json!({"account_id":"DU1234567","broker_order_id":"paper-1","idempotency_key":"parse-failure"});
    for patch in [
        json!({}),
        json!({"currency":"X"}),
        json!({"quantity":"bad"}),
        json!({"time_in_force":"forever"}),
        json!({"trailing_amount":"1","trailing_percent":"1"}),
        json!({"stop_price":"1","trailing_amount":"1"}),
    ] {
        let mut args = base.clone();
        args.as_object_mut()
            .ok_or("args object")?
            .extend(patch.as_object().ok_or("patch object")?.clone());
        error(
            handle_paper_modify(&context, &scopes, &args).await,
            ErrorCode::OrderValidationFailed,
        );
    }
    for patch in [
        json!({"stop_price":"99"}),
        json!({"trailing_amount":"1"}),
        json!({"trailing_percent":"2"}),
        json!({"time_in_force":"day"}),
    ] {
        let mut args = base.clone();
        args["idempotency_key"] = json!(uuid::Uuid::new_v4().to_string());
        args.as_object_mut()
            .ok_or("args")?
            .extend(patch.as_object().ok_or("patch")?.clone());
        assert!(
            handle_paper_modify(&context, &scopes, &args).await?["broker_order_id"].is_string()
        );
    }
    assert!(db.pending_order_idempotency_records().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn mcp_bracket_parsing_approval_states_and_group_binding_fail_closed() -> TestResult {
    use ibkr_agent_gateway::testing::{
        approval::{ApprovalId, ApprovalStatus},
        auth::{ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet},
        backend::{FakeBackend, FakeFixtureStore},
        domain::{AccountId, OrderGroupId, ValidatedOrderGroup},
        mcp::order_groups::{
            McpOrderGroupContext, handle_bracket_preview, handle_order_group_tool,
            handle_paper_bracket_submit,
        },
        orders::{KillSwitch, LocalCandidateLiveGroupWriter, PaperToLiveMigrationChecklist},
    };
    use serde_json::json;
    let db = audit_db().await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let account = AccountId::from_static("DU1234567");
    let context = McpOrderGroupContext {
        backend: &backend,
        audit_writer: &db,
        live_config: live::live_config(account.clone()),
        live_limit_policy: live::live_limit_policy()?,
        live_group_writer: &LocalCandidateLiveGroupWriter,
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "test"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    };
    let scopes = ScopeSet::local_with_paper([ORDERS_PREVIEW, ORDERS_PAPER_SUBMIT])?;
    let base = json!({"account_id":account.as_str(),"symbol":"AAPL","side":"sell","quantity":"1","entry_limit_price":"200","take_profit_limit_price":"195","stop_loss_stop_price":"205"});
    for (key, value, code) in [
        ("symbol", json!(null), ErrorCode::ConfigInvalid),
        ("side", json!("hold"), ErrorCode::OrderValidationFailed),
        ("quantity", json!("bad"), ErrorCode::OrderValidationFailed),
        ("currency", json!("US"), ErrorCode::OrderValidationFailed),
        (
            "entry_limit_price",
            json!("bad"),
            ErrorCode::OrderValidationFailed,
        ),
        ("quantity", json!("1.2"), ErrorCode::OrderPolicyRefused),
    ] {
        let mut args = base.clone();
        args[key] = value;
        error(handle_bracket_preview(&context, &scopes, &args).await, code);
    }
    assert!(handle_bracket_preview(&context, &scopes, &base).await?["group_id"].is_string());
    error(
        handle_order_group_tool(&context, &scopes, "unsafe_group", &base).await,
        ErrorCode::ReadonlyWriteForbidden,
    );
    for state in [
        ApprovalStatus::Pending,
        ApprovalStatus::Expired,
        ApprovalStatus::Revoked,
        ApprovalStatus::Consumed,
        ApprovalStatus::Approved,
    ] {
        let order = live::validated_order(account.clone())?;
        let mut approval = live::approval_for_order(account.clone(), &order);
        approval.status = state;
        if state == ApprovalStatus::Approved {
            approval.expires_at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
        }
        db.append_approval(&approval).await?;
        let args = json!({"account_id":account.as_str(),"parent_approval_id":approval.approval_id.as_uuid().to_string(),"take_profit_approval_id":ApprovalId::new().as_uuid().to_string(),"stop_loss_approval_id":ApprovalId::new().as_uuid().to_string(),"idempotency_key":uuid::Uuid::new_v4().to_string()});
        error(
            handle_paper_bracket_submit(&context, &scopes, &args).await,
            if state == ApprovalStatus::Consumed {
                ErrorCode::ApprovalConsumed
            } else {
                ErrorCode::PaperApprovalRequired
            },
        );
    }
    let mut approvals = vec![];
    for _ in 0..3 {
        let (_, approval) = persist_approved(&db, live::validated_order(account.clone())?).await?;
        approvals.push(approval);
    }
    let args = json!({"account_id":account.as_str(),"parent_approval_id":approvals[0].approval_id.as_uuid().to_string(),"take_profit_approval_id":approvals[1].approval_id.as_uuid().to_string(),"stop_loss_approval_id":approvals[2].approval_id.as_uuid().to_string(),"idempotency_key":"wrong-group"});
    error(
        handle_paper_bracket_submit(&context, &scopes, &args).await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    let mut wrong = args.clone();
    wrong["account_id"] = json!("DU7654321");
    error(
        handle_paper_bracket_submit(&context, &scopes, &wrong).await,
        ErrorCode::InputUnauthorizedAccount,
    );
    let expired = live::validated_order(account.clone())?;
    let mut expired = expired;
    expired.expires_at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let preview = create_order_preview(&expired, AuditEventId::new(), None, None)?;
    db.append_order_preview(&preview, &expired).await?;
    let approval = live::approval_for_order(account.clone(), &expired);
    db.append_approval(&approval).await?;
    let mut expired_args = args.clone();
    expired_args["parent_approval_id"] = json!(approval.approval_id.as_uuid().to_string());
    error(
        handle_paper_bracket_submit(&context, &scopes, &expired_args).await,
        ErrorCode::PaperApprovalRequired,
    );
    // A matching preview ID cannot authorize a different owner or ticket.
    for expected in [
        ErrorCode::InputUnauthorizedAccount,
        ErrorCode::ApprovalPreviewMismatch,
    ] {
        let (parent, parent_approval) =
            persist_approved(&db, live::validated_order(account.clone())?).await?;
        let (take_profit, take_profit_approval) =
            persist_approved(&db, live::validated_order(account.clone())?).await?;
        let (stop_loss, stop_loss_approval) =
            persist_approved(&db, live::validated_order(account.clone())?).await?;
        let mut group = ValidatedOrderGroup {
            group_id: OrderGroupId::new(),
            account_id: account.clone(),
            parent,
            take_profit,
            stop_loss,
        };
        let preview = ibkr_agent_gateway::testing::orders::create_bracket_order_preview(&group)?;
        if expected == ErrorCode::InputUnauthorizedAccount {
            group.account_id = AccountId::from_static("DU7654321");
            error(
                db.append_order_group(&preview, &group).await,
                ErrorCode::OrderValidationFailed,
            );
            // An internally consistent foreign group must still fail the MCP
            // account check against the three individually approved previews.
            for leg in [
                &mut group.parent,
                &mut group.take_profit,
                &mut group.stop_loss,
            ] {
                leg.account_id = group.account_id.clone();
            }
        } else {
            group.take_profit.quantity = Quantity::new(Decimal::TEN);
        }
        db.append_order_group(&preview, &group).await?;
        let submit_args = json!({
            "account_id":account.as_str(),
            "parent_approval_id":parent_approval.approval_id.as_uuid().to_string(),
            "take_profit_approval_id":take_profit_approval.approval_id.as_uuid().to_string(),
            "stop_loss_approval_id":stop_loss_approval.approval_id.as_uuid().to_string(),
            "idempotency_key":"changed-ticket"
        });
        error(
            handle_paper_bracket_submit(&context, &scopes, &submit_args).await,
            expected,
        );
    }
    Ok(())
}

#[tokio::test]
async fn mcp_live_dispatch_rejects_missing_state_and_cleans_up_refused_writer_attempts()
-> TestResult {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalId,
        auth::{ORDERS_LIVE_CANCEL, ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT, ScopeSet},
        mcp::live_orders::{
            McpLiveOrderContext, handle_live_cancel, handle_live_modify, handle_live_order_tool,
            handle_live_submit,
        },
        orders::{KillSwitch, PaperToLiveMigrationChecklist, RefusingLiveWriter},
        risk::StaticPolicyRegistry,
    };
    use serde_json::json;
    let db = audit_db().await?;
    let fixtures = live::fresh_live_fixtures()?;
    let (order, approval) =
        persist_approved(&db, live::validated_order(live::account_id())?).await?;
    let registry = StaticPolicyRegistry::single(live::live_limit_policy()?);
    let context = McpLiveOrderContext {
        backend: &fixtures.backend,
        audit_writer: &db,
        writer: &RefusingLiveWriter,
        policy_registry: &registry,
        live_config: live::live_config(order.account_id.clone()),
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "coverage"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    };
    let scopes =
        ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT, ORDERS_LIVE_CANCEL, ORDERS_LIVE_MODIFY])?;
    let base = json!({"account_id":order.account_id.as_str(),"approval_id":approval.approval_id.as_uuid().to_string(),"preview_id":order.preview_id.as_uuid().to_string(),"idempotency_key":"live-handler-submit"});
    error(
        handle_live_submit(&context, &scopes, &base).await,
        ErrorCode::LiveTradingDisabled,
    );
    let mut args = base.clone();
    args["approval_id"] = json!(ApprovalId::new().as_uuid().to_string());
    error(
        handle_live_submit(&context, &scopes, &args).await,
        ErrorCode::PaperApprovalRequired,
    );
    let absent = live::approval(order.account_id.clone());
    db.append_approval(&absent).await?;
    args["approval_id"] = json!(absent.approval_id.as_uuid().to_string());
    args["preview_id"] = json!(absent.preview_id.as_uuid().to_string());
    error(
        handle_live_submit(&context, &scopes, &args).await,
        ErrorCode::PaperApprovalRequired,
    );
    let mut wrong = base.clone();
    wrong["account_id"] = json!("U7654321");
    error(
        handle_live_submit(&context, &scopes, &wrong).await,
        ErrorCode::InputUnauthorizedAccount,
    );
    let mut args = base.clone();
    args["preview_id"] = json!(
        ibkr_agent_gateway::testing::domain::OrderPreviewId::new()
            .as_uuid()
            .to_string()
    );
    error(
        handle_live_submit(&context, &scopes, &args).await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    let cancel = json!({"account_id":order.account_id.as_str(),"broker_order_id":"live-existing","idempotency_key":"live-handler-cancel"});
    error(
        handle_live_cancel(&context, &scopes, &cancel).await,
        ErrorCode::LiveTradingDisabled,
    );
    let mut modify = base.clone();
    modify["broker_order_id"] = json!("live-existing");
    modify["idempotency_key"] = json!("live-handler-modify");
    modify["quantity"] = json!("1");
    error(
        handle_live_modify(&context, &scopes, &modify).await,
        ErrorCode::LiveGateMissing,
    );
    let mut replacement = live::approval_for_order(order.account_id.clone(), &order);
    replacement.purpose = ibkr_agent_gateway::testing::approval::ApprovalPurpose::LiveModify(
        ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static("live-existing"),
    );
    db.append_approval(&replacement).await?;
    modify["approval_id"] = json!(replacement.approval_id.as_uuid().to_string());
    error(
        handle_live_modify(&context, &scopes, &modify).await,
        ErrorCode::LiveTradingDisabled,
    );
    modify["approval_id"] = json!(ApprovalId::new().as_uuid().to_string());
    error(
        handle_live_modify(&context, &scopes, &modify).await,
        ErrorCode::PaperApprovalRequired,
    );
    modify["approval_id"] = base["approval_id"].clone();
    modify["preview_id"] = json!(
        ibkr_agent_gateway::testing::domain::OrderPreviewId::new()
            .as_uuid()
            .to_string()
    );
    error(
        handle_live_modify(&context, &scopes, &modify).await,
        ErrorCode::ApprovalPreviewMismatch,
    );
    error(
        handle_live_order_tool(&context, &scopes, "unsupported_live_write", &base).await,
        ErrorCode::ReadonlyWriteForbidden,
    );
    let mut malformed = cancel.clone();
    malformed["account_id"] = json!(null);
    error(
        handle_live_cancel(&context, &scopes, &malformed).await,
        ErrorCode::ConfigInvalid,
    );
    malformed["account_id"] = base["account_id"].clone();
    malformed["broker_order_id"] = json!(" ");
    error(
        handle_live_cancel(&context, &scopes, &malformed).await,
        ErrorCode::ConfigInvalid,
    );
    Ok(())
}

#[tokio::test]
async fn cli_paper_commands_replay_success_and_release_refused_approvals() -> TestResult {
    use ibkr_agent_gateway::cli::commands::orders_paper::{self, PaperOrderCommandRuntime};
    use ibkr_agent_gateway::testing::{
        approval::ApprovalId, config::PaperTradingConfig, orders::RefusingPaperWriter,
    };
    let db = audit_db().await?;
    let (order, approval) = persist_approved(
        &db,
        live::validated_order(ibkr_agent_gateway::testing::domain::AccountId::from_static(
            "DU1234567",
        ))?,
    )
    .await?;
    let owner = order.account_id.as_str();
    let approval_id = approval.approval_id.as_uuid().to_string();
    error(
        orders_paper::submit(&db, owner, &approval_id, "paper-disabled", false, true).await,
        ErrorCode::PaperTradingDisabled,
    );
    assert_eq!(
        db.load_approval(&approval.approval_id).await?,
        Some(approval.clone())
    );
    let config = PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![order.account_id.clone()],
    };
    error(
        orders_paper::submit_with_runtime(
            PaperOrderCommandRuntime {
                audit_writer: &db,
                writer: &RefusingPaperWriter,
                config: &config,
            },
            owner,
            &approval_id,
            "paper-refusing",
            true,
            true,
        )
        .await,
        ErrorCode::PaperTradingDisabled,
    );
    assert!(db.pending_order_idempotency_records().await?.is_empty());
    orders_paper::submit(&db, owner, &approval_id, "paper-ok", true, true).await?;
    orders_paper::submit(&db, owner, &approval_id, "paper-ok", true, true).await?;
    orders_paper::cancel(&db, owner, "broker-paper", "paper-cancel", true, true).await?;
    orders_paper::cancel(&db, owner, "broker-paper", "paper-cancel", true, true).await?;
    error(
        orders_paper::cancel(
            &db,
            owner,
            "broker-paper",
            "paper-disabled-cancel",
            false,
            true,
        )
        .await,
        ErrorCode::PaperTradingDisabled,
    );
    error(
        orders_paper::cancel(&db, owner, " ", "paper-invalid-cancel", true, true).await,
        ErrorCode::OrderValidationFailed,
    );
    error(
        orders_paper::submit(
            &db,
            owner,
            &ApprovalId::new().as_uuid().to_string(),
            "paper-missing-approval",
            true,
            true,
        )
        .await,
        ErrorCode::PaperApprovalRequired,
    );
    let orphan = live::approval(order.account_id.clone());
    db.append_approval(&orphan).await?;
    error(
        orders_paper::submit(
            &db,
            owner,
            &orphan.approval_id.as_uuid().to_string(),
            "paper-missing-preview",
            true,
            true,
        )
        .await,
        ErrorCode::PaperApprovalRequired,
    );
    error(
        orders_paper::submit(
            &db,
            "other-account",
            &approval_id,
            "paper-owner",
            true,
            true,
        )
        .await,
        ErrorCode::PaperApprovalRequired,
    );
    Ok(())
}

fn live_modify_request()
-> Result<ibkr_agent_gateway::testing::orders::LiveModifyRequest, GatewayError> {
    use ibkr_agent_gateway::testing::{
        domain::BrokerOrderId,
        orders::{LiveModifyRequest, OrderModifyFields},
    };
    let mut submit = live::live_submit_request()?;
    submit.approval.purpose = ibkr_agent_gateway::testing::approval::ApprovalPurpose::LiveModify(
        BrokerOrderId::from_static("existing-order"),
    );
    Ok(LiveModifyRequest {
        account_id: submit.order.account_id.clone(),
        broker_order_id: BrokerOrderId::from_static("existing-order"),
        changes: OrderModifyFields {
            quantity: Some(submit.order.quantity.clone()),
            limit_price: None,
            stop_price: None,
            time_in_force: None,
            trailing_amount: None,
            trailing_percent: None,
        },
        approved_order: submit.order,
        approval: submit.approval,
        idempotency_key: submit.idempotency_key,
        live_config: submit.live_config,
        live_scope_granted: submit.live_scope_granted,
        kill_switch: submit.kill_switch,
        audit_available: submit.audit_available,
        live_limit_context: submit.live_limit_context,
        migration_checklist: submit.migration_checklist,
    })
}

#[tokio::test]
async fn live_modify_checks_every_requested_field_against_approved_replacement() -> TestResult {
    use ibkr_agent_gateway::testing::{
        domain::TimeInForce,
        orders::{IdempotencyStore, LocalCandidateLiveWriter, modify_live_order},
    };
    for field in [
        "quantity",
        "limit",
        "stop",
        "time",
        "trailing_amount",
        "trailing_percent",
    ] {
        let mut request = live_modify_request()?;
        match field {
            "quantity" => request.changes.quantity = Some(Quantity::new(Decimal::from(2))),
            "limit" => request.changes.limit_price = Some(money(101)),
            "stop" => request.changes.stop_price = Some(money(99)),
            "time" => request.changes.time_in_force = Some(TimeInForce::GoodTillCancelled),
            "trailing_amount" => request.changes.trailing_amount = Some(money(1)),
            _ => request.changes.trailing_percent = Some(Decimal::ONE),
        }
        error(
            modify_live_order(
                request,
                &LocalCandidateLiveWriter,
                &live::live_policy_registry()?,
                &mut IdempotencyStore::default(),
            )
            .await,
            ErrorCode::ApprovalPreviewMismatch,
        );
    }
    Ok(())
}

#[tokio::test]
async fn live_modify_independent_gates_refuse_before_writer_or_approval_consumption() -> TestResult
{
    use ibkr_agent_gateway::testing::{
        approval::ApprovalStatus,
        orders::{IdempotencyStore, KillSwitch, LocalCandidateLiveWriter, modify_live_order},
    };
    for case in [
        "missing_policy",
        "disabled",
        "allowlist",
        "account_binding",
        "scope",
        "expired",
        "consumed",
        "kill_switch",
        "audit",
        "migration",
        "no_changes",
        "risk",
    ] {
        let mut request = live_modify_request()?;
        let expected = match case {
            "missing_policy" => {
                request.live_config.risk_policy_id = None;
                ErrorCode::LiveGateMissing
            }
            "disabled" => {
                request.live_config.enabled = false;
                ErrorCode::LiveTradingDisabled
            }
            "allowlist" => {
                request.live_config.allowed_accounts.clear();
                ErrorCode::LiveGateMissing
            }
            "account_binding" => {
                request.account_id =
                    ibkr_agent_gateway::testing::domain::AccountId::from_static("other");
                request
                    .live_config
                    .allowed_accounts
                    .push(request.account_id.clone());
                ErrorCode::LiveGateMissing
            }
            "scope" => {
                request.live_scope_granted = false;
                ErrorCode::LiveGateMissing
            }
            "expired" => {
                request.approved_order.expires_at =
                    OffsetDateTime::now_utc() - time::Duration::seconds(1);
                ErrorCode::LiveGateMissing
            }
            "consumed" => {
                request.approval.status = ApprovalStatus::Consumed;
                ErrorCode::ApprovalConsumed
            }
            "kill_switch" => {
                request.kill_switch =
                    KillSwitch::closed(LocalUserId::from_static("operator"), "closed");
                ErrorCode::LiveKillSwitchClosed
            }
            "audit" => {
                request.audit_available = false;
                ErrorCode::LiveGateMissing
            }
            "migration" => {
                request.migration_checklist.limits_reviewed = false;
                ErrorCode::LiveMigrationRequired
            }
            "no_changes" => {
                request.changes.quantity = None;
                ErrorCode::OrderValidationFailed
            }
            _ => {
                request.live_limit_context.submitted_in_window = u32::MAX;
                ErrorCode::LiveLimitRefused
            }
        };
        let mut store = IdempotencyStore::default();
        error(
            modify_live_order(
                request,
                &LocalCandidateLiveWriter,
                &live::live_policy_registry()?,
                &mut store,
            )
            .await,
            expected,
        );
        assert!(
            store.is_empty(),
            "gate {case} reserved idempotency before refusing"
        );
    }
    Ok(())
}

#[tokio::test]
async fn live_cancel_independent_gates_preserve_a_safe_retry() -> TestResult {
    use ibkr_agent_gateway::testing::{
        domain::BrokerOrderId,
        orders::{
            IdempotencyStore, KillSwitch, LiveCancelRequest, LocalCandidateLiveWriter,
            cancel_live_order,
        },
    };
    for case in [
        "disabled",
        "allowlist",
        "scope",
        "kill_switch",
        "audit",
        "migration",
    ] {
        let base = live::live_submit_request()?;
        let mut request = LiveCancelRequest {
            account_id: base.order.account_id,
            broker_order_id: BrokerOrderId::from_static("existing-order"),
            idempotency_key: base.idempotency_key,
            live_config: base.live_config,
            live_scope_granted: base.live_scope_granted,
            kill_switch: base.kill_switch,
            audit_available: base.audit_available,
            migration_checklist: base.migration_checklist,
        };
        let expected = match case {
            "disabled" => {
                request.live_config.enabled = false;
                ErrorCode::LiveTradingDisabled
            }
            "allowlist" => {
                request.live_config.allowed_accounts.clear();
                ErrorCode::LiveGateMissing
            }
            "scope" => {
                request.live_scope_granted = false;
                ErrorCode::LiveGateMissing
            }
            "kill_switch" => {
                request.kill_switch =
                    KillSwitch::closed(LocalUserId::from_static("operator"), "closed");
                ErrorCode::LiveKillSwitchClosed
            }
            "audit" => {
                request.audit_available = false;
                ErrorCode::LiveGateMissing
            }
            _ => {
                request.migration_checklist.limits_reviewed = false;
                ErrorCode::LiveMigrationRequired
            }
        };
        let mut store = IdempotencyStore::default();
        error(
            cancel_live_order(request, &LocalCandidateLiveWriter, &mut store).await,
            expected,
        );
        assert!(
            store.is_empty(),
            "gate {case} reserved idempotency before refusing"
        );
    }
    Ok(())
}
