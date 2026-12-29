#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    domain::{AssetClass, ErrorCode},
    orders::{IdempotencyStore, LocalCandidateLiveWriter, submit_live_order},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn stale_limit_context_cannot_authorize_a_different_instrument() -> TestResult {
    let registry = live::live_policy_registry()?;
    for (symbol, class, expected) in [
        (Some("MSFT"), Some(AssetClass::Stock), "LIVE_SYMBOL_REFUSED"),
        (None, Some(AssetClass::Stock), "LIVE_SYMBOL_REFUSED"),
        (
            Some("AAPL"),
            Some(AssetClass::Etf),
            "LIVE_ASSET_CLASS_REFUSED",
        ),
        (Some("AAPL"), None, "LIVE_ASSET_CLASS_REFUSED"),
    ] {
        let mut request = live::live_submit_request()?;
        request.order.symbol = symbol.map(str::to_owned);
        request.order.asset_class = class;
        let mut store = IdempotencyStore::default();
        let error = submit_live_order(request, &LocalCandidateLiveWriter, &registry, &mut store)
            .await
            .err()
            .ok_or("accepted an order outside the allowlist")?;
        assert_eq!(error.code, ErrorCode::LiveLimitRefused);
        assert!(error.message.contains(expected));
        assert!(store.is_empty());
    }
    Ok(())
}

#[test]
fn every_gate_must_be_open_for_live_access() {
    use ibkr_agent_gateway::testing::risk::LiveTradingGate;
    for bits in 0..1024_u16 {
        let gate = LiveTradingGate {
            feature_enabled: bits & 1 != 0,
            account_allowlisted: bits & 2 != 0,
            live_scope_granted: bits & 4 != 0,
            preview_unexpired: bits & 8 != 0,
            approval_record: bits & 16 != 0,
            idempotency_key: bits & 32 != 0,
            risk_policy_pass: bits & 64 != 0,
            kill_switch_open: bits & 128 != 0,
            audit_available: bits & 256 != 0,
            paper_to_live_checklist: bits & 512 != 0,
        };
        assert_eq!(gate.is_open(), bits == 1023);
        assert_eq!(gate.missing_gates().len(), 10 - bits.count_ones() as usize);
    }
}

#[test]
fn audit_correlation_and_approval_identity_survive_round_trip() -> TestResult {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalId,
        domain::{AuditEventId, LocalUserId},
        orders::{KillSwitch, KillSwitchStore},
    };
    let id = ApprovalId::default();
    assert_eq!(ApprovalId::from_uuid(id.as_uuid()), id);
    assert_eq!(ApprovalId::parse(&id.as_uuid().to_string())?, id);
    assert_ne!(ApprovalId::default(), id);
    assert_eq!(
        ApprovalId::parse("bad-approval")
            .err()
            .map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    let event = AuditEventId::new();
    let operator = LocalUserId::from_static("operator");
    let mut store = KillSwitchStore::new_closed(operator.clone(), "initial state");
    let record = KillSwitch::open(operator, "operator action").with_audit_event_id(event.clone());
    store.set(serde_json::from_value(serde_json::to_value(record)?)?);
    assert!(store.current().is_open());
    assert_eq!(store.current().audit_event_id, Some(event));
    Ok(())
}

#[test]
fn quote_availability_and_freshness_still_apply_without_a_price_collar() -> TestResult {
    use ibkr_agent_gateway::testing::{
        domain::MarketDataStatus,
        risk::{RiskDecision, evaluate_live_limits},
    };
    let mut policy = live::live_limit_policy()?;
    policy.max_price_deviation_bps = None;
    let order = live::validated_order(live::account_id())?;
    let mut context = live::live_limit_context()?;
    assert!(matches!(
        evaluate_live_limits(&order, &policy, &context),
        RiskDecision::Allow { .. }
    ));
    context.market_snapshot.as_mut().ok_or("quote")?.data_status = MarketDataStatus::Unavailable;
    assert!(
        matches!(evaluate_live_limits(&order,&policy,&context),RiskDecision::Refuse{refusals} if refusals.iter().any(|r| r.code=="LIVE_MARKET_SNAPSHOT_MISSING"))
    );
    Ok(())
}

#[test]
fn invalid_quantities_cannot_be_priced_including_unpriced_trailing_previews() -> TestResult {
    use ibkr_agent_gateway::testing::{
        domain::{AuditEventId, PreviewOrderType},
        orders::{create_order_preview, create_order_preview_with_optional_cost},
    };
    use rust_decimal::Decimal;
    let mut order = live::validated_order(live::account_id())?;
    order.quantity.value = Decimal::ZERO;
    assert_eq!(
        create_order_preview(&order, AuditEventId::new(), None, None)
            .err()
            .map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    order.order_type = PreviewOrderType::TrailingStop;
    order.trailing_amount = order.limit_price.take();
    assert_eq!(
        create_order_preview_with_optional_cost(&order, AuditEventId::new())
            .err()
            .map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    Ok(())
}

fn changes() -> ibkr_agent_gateway::testing::orders::OrderModifyFields {
    use ibkr_agent_gateway::testing::orders::OrderModifyFields;
    OrderModifyFields {
        quantity: None,
        limit_price: None,
        stop_price: None,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: None,
    }
}

#[tokio::test]
async fn empty_paper_changes_do_not_use_the_key_and_cancels_replay() -> TestResult {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig,
        domain::{AccountId, BrokerOrderId},
        orders::{
            IdempotencyKey, LocalCandidatePaperWriter, PaperCancelRequest, PaperModifyRequest,
            RefusingPaperWriter, cancel_paper_order, modify_paper_order,
        },
    };
    let mut store = IdempotencyStore::default();
    let account_id = AccountId::from_static("DU1234567");
    let cancel = PaperCancelRequest {
        paper_config: PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![account_id.clone()],
        },
        account_id,
        broker_order_id: BrokerOrderId::from_static("123"),
        idempotency_key: IdempotencyKey::new("order")?,
    };
    let modify = PaperModifyRequest {
        paper_config: cancel.paper_config.clone(),
        account_id: cancel.account_id.clone(),
        broker_order_id: cancel.broker_order_id.clone(),
        idempotency_key: cancel.idempotency_key.clone(),
        changes: changes(),
    };
    let result = modify_paper_order(modify, &LocalCandidatePaperWriter, &mut store).await;
    assert_eq!(
        result.err().map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    assert!(store.is_empty());
    let first = cancel_paper_order(cancel.clone(), &LocalCandidatePaperWriter, &mut store).await?;
    assert_eq!(
        cancel_paper_order(cancel, &RefusingPaperWriter, &mut store).await?,
        first
    );
    Ok(())
}

#[tokio::test]
async fn live_modification_replays_the_receipt_without_dispatching_again() -> TestResult {
    use ibkr_agent_gateway::testing::{
        approval::ApprovalPurpose,
        domain::BrokerOrderId,
        orders::{LiveModifyRequest, RefusingLiveWriter, modify_live_order},
    };
    let submit = live::live_submit_request()?;
    let broker_order_id = BrokerOrderId::from_static("123");
    let mut approval = submit.approval;
    approval.purpose = ApprovalPurpose::LiveModify(broker_order_id.clone());
    let mut changes = changes();
    changes.quantity = Some(submit.order.quantity.clone());
    let request = LiveModifyRequest {
        account_id: submit.order.account_id.clone(),
        broker_order_id,
        changes,
        approved_order: submit.order,
        approval,
        idempotency_key: submit.idempotency_key,
        live_config: submit.live_config,
        live_scope_granted: true,
        kill_switch: submit.kill_switch,
        audit_available: true,
        live_limit_context: submit.live_limit_context,
        migration_checklist: submit.migration_checklist,
    };
    let mut store = IdempotencyStore::default();
    let registry = live::live_policy_registry()?;
    let first = modify_live_order(
        request.clone(),
        &LocalCandidateLiveWriter,
        &registry,
        &mut store,
    )
    .await?;
    assert_eq!(
        modify_live_order(request, &RefusingLiveWriter, &registry, &mut store).await?,
        first
    );
    Ok(())
}

#[tokio::test]
async fn one_local_approval_cannot_authorize_multiple_idempotency_keys() -> TestResult {
    use ibkr_agent_gateway::testing::{
        config::PaperTradingConfig,
        domain::AccountId,
        orders::{
            IdempotencyKey, LocalCandidatePaperWriter, PaperSubmitRequest, submit_paper_order,
        },
    };
    let registry = live::live_policy_registry()?;
    let mut store = IdempotencyStore::bounded(2, time::Duration::ZERO);
    let mut live = live::live_submit_request()?;
    submit_live_order(
        live.clone(),
        &LocalCandidateLiveWriter,
        &registry,
        &mut store,
    )
    .await?;
    live.idempotency_key = IdempotencyKey::new("other-live")?;
    let replay = submit_live_order(live, &LocalCandidateLiveWriter, &registry, &mut store).await;
    assert_eq!(
        replay.err().map(|error| error.code),
        Some(ErrorCode::ApprovalConsumed)
    );

    let account = AccountId::from_static("DU1234567");
    let order = live::validated_order(account.clone())?;
    let mut paper = PaperSubmitRequest {
        approval: live::approval_for_order(account.clone(), &order),
        order,
        idempotency_key: IdempotencyKey::new("first-paper")?,
        paper_config: PaperTradingConfig {
            enabled: true,
            allowed_accounts: vec![account],
        },
    };
    submit_paper_order(paper.clone(), &LocalCandidatePaperWriter, &mut store).await?;
    paper.idempotency_key = IdempotencyKey::new("other-paper")?;
    let replay = submit_paper_order(paper, &LocalCandidatePaperWriter, &mut store).await;
    assert_eq!(
        replay.err().map(|error| error.code),
        Some(ErrorCode::ApprovalConsumed)
    );
    Ok(())
}

#[tokio::test]
async fn refused_dispatch_releases_local_approval_and_budget_slot() -> TestResult {
    use ibkr_agent_gateway::testing::orders::RefusingLiveWriter;
    let registry = live::live_policy_registry()?;
    let request = live::live_submit_request()?;
    let mut store = IdempotencyStore::bounded(1, time::Duration::ZERO);
    let rejected =
        submit_live_order(request.clone(), &RefusingLiveWriter, &registry, &mut store).await;
    assert_eq!(
        rejected.err().map(|error| error.code),
        Some(ErrorCode::LiveTradingDisabled)
    );
    assert!(store.is_empty());
    let first = submit_live_order(
        request.clone(),
        &LocalCandidateLiveWriter,
        &registry,
        &mut store,
    )
    .await?;
    assert_eq!(
        submit_live_order(request, &RefusingLiveWriter, &registry, &mut store).await?,
        first
    );
    let mut fresh = live::live_submit_request()?;
    fresh.idempotency_key = ibkr_agent_gateway::testing::orders::IdempotencyKey::new("fresh")?;
    let over_capacity =
        submit_live_order(fresh, &LocalCandidateLiveWriter, &registry, &mut store).await;
    assert_eq!(
        over_capacity.err().map(|error| error.code),
        Some(ErrorCode::PaperIdempotencyConflict)
    );
    assert_eq!(store.len(), 1);
    Ok(())
}

#[tokio::test]
async fn explicit_contract_ids_preserve_limits_across_resolution() -> TestResult {
    use ibkr_agent_gateway::{
        orders::{
            LocalUserId, OrderContractInput, OrderIntent, PreviewOrderType, RiskDecision,
            RiskPolicy, build_validated_order, validate_order_intent,
        },
        testing::{
            backend::{FakeBackend, FakeFixtureStore, IbkrBackend},
            domain::AccountMode,
        },
    };
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let order = live::validated_order(live::account_id())?;
    let mut intent = OrderIntent {
        intent_id: order.intent_id,
        account_id: order.account_id,
        account_mode: AccountMode::Live,
        contract: OrderContractInput::ContractId {
            contract_id: order.contract_id.clone(),
        },
        side: order.side,
        quantity: order.quantity,
        order_type: PreviewOrderType::Stop,
        limit_price: None,
        stop_price: order.limit_price,
        trailing_amount: None,
        trailing_percent: None,
        time_in_force: order.time_in_force,
        rationale: None,
        created_by: LocalUserId::from_static("operator"),
        created_at: time::OffsetDateTime::now_utc(),
    };
    let policy = RiskPolicy {
        enabled: true,
        allowed_account_modes: vec![AccountMode::Live],
        max_notional: intent.stop_price.clone(),
        ..RiskPolicy::default()
    };
    assert!(
        matches!(validate_order_intent(&intent,&policy)?,RiskDecision::Refuse {refusals}
        if refusals.iter().any(|r| r.code=="ORDER_NOTIONAL_UNAVAILABLE"))
    );
    intent.order_type = PreviewOrderType::StopLimit;
    intent.limit_price = intent.stop_price.clone();
    assert!(matches!(
        validate_order_intent(&intent, &policy)?,
        RiskDecision::Allow { .. }
    ));
    let other = backend.resolve_contract("8314").await?;
    assert_eq!(
        build_validated_order(&intent, &other, vec![], 60)
            .err()
            .map(|error| error.code),
        Some(ErrorCode::OrderValidationFailed)
    );
    let matching = backend.resolve_contract(order.contract_id.as_str()).await?;
    let verified = build_validated_order(&intent, &matching, vec![], 60)?;
    assert_eq!(verified.contract_id, order.contract_id);
    assert_eq!(verified.limit_price, policy.max_notional);
    Ok(())
}

#[tokio::test]
async fn local_capacity_refusals_never_evict_a_usable_approval_receipt() -> TestResult {
    use ibkr_agent_gateway::orders::{IdempotencyKey, RefusingLiveWriter};
    let registry = live::live_policy_registry()?;
    let request = live::live_submit_request()?;
    let mut store = IdempotencyStore::bounded(0, time::Duration::minutes(1));
    let refused = submit_live_order(
        request.clone(),
        &LocalCandidateLiveWriter,
        &registry,
        &mut store,
    )
    .await;
    assert_eq!(
        refused.err().map(|error| error.code),
        Some(ErrorCode::PaperIdempotencyConflict)
    );
    assert!(store.is_empty());

    let mut store = IdempotencyStore::bounded(1, time::Duration::minutes(1));
    let marker = IdempotencyKey::new("standalone")?;
    store.record_or_replay(marker.clone(), "marker")?;
    let submitted = submit_live_order(
        request.clone(),
        &LocalCandidateLiveWriter,
        &registry,
        &mut store,
    )
    .await?;
    assert_eq!(store.len(), 1);
    let late_marker = store.record_or_replay(marker, "marker");
    assert_eq!(
        late_marker.err().map(|error| error.code),
        Some(ErrorCode::PaperIdempotencyConflict)
    );
    assert_eq!(
        submit_live_order(request, &RefusingLiveWriter, &registry, &mut store).await?,
        submitted
    );
    Ok(())
}
