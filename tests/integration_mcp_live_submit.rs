#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use async_trait::async_trait;
use ibkr_agent_gateway::testing::{
    approval::{ApprovalPurpose, ApprovalService},
    audit::{AuditHmacKey, AuditTailRequest, SqliteAuditWriter},
    auth::{ORDERS_LIVE_CANCEL, ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT, ScopeSet},
    backend::{FakeBackend, FakeFixtureStore},
    domain::{
        AccountId, AccountMode, AssetClass, AuditEventId, BrokerOrderId, CurrencyCode, ErrorCode,
        GatewayError, LocalUserId, Money, ValidatedOrder,
    },
    mcp::live_orders::{
        McpLiveOrderContext, handle_live_cancel, handle_live_modify, handle_live_submit,
    },
    orders::{
        IdempotencyKey, KillSwitch, LiveCancelReceipt, LiveModifyReceipt, LiveOrderLifecycleRecord,
        LiveOrderLifecycleStatus, LiveOrderWriter, LiveSubmitReceipt, LocalCandidateLiveWriter,
        OrderModifyFields, PaperToLiveMigrationChecklist, create_order_preview,
    },
    risk::StaticPolicyRegistry,
};
use rust_decimal::Decimal;
use std::sync::Arc;

async fn persist_live_preview(
    audit: &SqliteAuditWriter,
    order: &ValidatedOrder,
) -> Result<(), GatewayError> {
    let preview = create_order_preview(order, AuditEventId::new(), None, None)?;
    audit
        .append_order_preview_for_mode(&preview, order, AccountMode::Live)
        .await
}

#[tokio::test]
async fn mcp_live_submit_and_modify_reject_paper_previews_before_quotes_and_reservations()
-> Result<(), Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let order = live::validated_order(account.clone())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&preview, &order).await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/no-quotes"));
    let registry = live::live_policy_registry()?;
    let operator = LocalUserId::from_static("operator");
    let context = McpLiveOrderContext {
        backend: &backend,
        audit_writer: &audit,
        writer: &LocalCandidateLiveWriter,
        policy_registry: &registry,
        live_config: live::live_config(account.clone()),
        kill_switch: KillSwitch::open(operator.clone(), "test mode"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(operator.clone()),
    };
    let mut service = ApprovalService::default();
    for (scope, purpose) in [
        (ORDERS_LIVE_SUBMIT, ApprovalPurpose::LiveSubmit),
        (
            ORDERS_LIVE_MODIFY,
            ApprovalPurpose::LiveModify(BrokerOrderId::from_static("live-order-1")),
        ),
    ] {
        let approval = service.create_for(
            order.preview_id.clone(),
            account.clone(),
            operator.clone(),
            300,
            purpose,
        );
        audit.append_approval(&approval).await?;
        let scopes = ScopeSet::local_with_live([scope])?;
        let key = IdempotencyKey::new(format!("wrong-mode-{scope}"))?;
        let mut args = serde_json::json!({
            "account_id": account.as_str(),
            "approval_id": approval.approval_id.as_uuid().to_string(),
            "preview_id": order.preview_id.as_uuid().to_string(),
            "idempotency_key": key.as_str()
        });
        let result = if scope == ORDERS_LIVE_SUBMIT {
            handle_live_submit(&context, &scopes, &args).await
        } else {
            args["broker_order_id"] = "live-order-1".into();
            args["limit_price"] = "100".into();
            handle_live_modify(&context, &scopes, &args).await
        };
        assert_eq!(
            result.err().map(|e| e.code),
            Some(ErrorCode::ApprovalPreviewMismatch)
        );
        assert!(
            audit
                .replay_order_idempotency(&key, "unused")
                .await?
                .is_none()
        );
        assert!(audit.reserved_approvals(&key).await?.is_empty());
        assert_eq!(
            audit.load_approval(&approval.approval_id).await?,
            Some(approval)
        );
    }
    Ok(())
}

#[tokio::test]
async fn mcp_live_submit_uses_server_side_state_and_replays_idempotency()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let order = live::validated_order(account.clone())?;
    persist_live_preview(&writer, &order).await?;
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveSubmit,
    );
    writer.append_approval(&approval).await?;
    let context = live_context(&writer, account.clone())?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let args = serde_json::json!({
        "account_id": account.as_str(),
        "approval_id": approval.approval_id.as_uuid().to_string(),
        "preview_id": order.preview_id.as_uuid().to_string(),
        "idempotency_key": "mcp-live-submit-key"
    });

    let first = handle_live_submit(&context, &scopes, &args).await?;
    let replayed = handle_live_submit(&context, &scopes, &args).await?;
    assert_eq!(
        first["broker_order_id"],
        "local-candidate-mcp-live-submit-key"
    );
    assert_eq!(first["simulation"], true);
    assert_eq!(first["broker_submitted"], false);
    assert_eq!(first, replayed);
    let pending_live_orders = writer.pending_live_orders().await?;
    assert_eq!(pending_live_orders.len(), 1);
    assert_eq!(
        pending_live_orders[0].broker_order_id.as_str(),
        "local-candidate-mcp-live-submit-key"
    );
    let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
    assert!(
        tail.events
            .iter()
            .all(|record| record.event.tool_name.as_deref() != Some("ibkr_live_order_submit")),
        "live handlers must delegate MCP tool audit to the transport layer"
    );

    let consumed = handle_live_submit(
        &context,
        &scopes,
        &serde_json::json!({
            "account_id": account.as_str(),
            "approval_id": approval.approval_id.as_uuid().to_string(),
            "preview_id": order.preview_id.as_uuid().to_string(),
            "idempotency_key": "mcp-live-submit-consumed"
        }),
    )
    .await;
    let Err(consumed) = consumed else {
        return Err("fresh submit with consumed approval must refuse".into());
    };
    assert_eq!(consumed.code, ErrorCode::ApprovalConsumed);
    Ok(())
}

#[tokio::test]
async fn mcp_live_submit_uses_preview_instrument_context_for_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let mut order = live::validated_order(account.clone())?;
    order.symbol = Some("MSFT".to_string());
    order.asset_class = Some(AssetClass::Etf);
    persist_live_preview(&writer, &order).await?;
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveSubmit,
    );
    writer.append_approval(&approval).await?;

    let mut policy = live::live_limit_policy()?;
    policy.allowed_symbols = vec!["MSFT".to_string()];
    policy.allowed_asset_classes = vec![AssetClass::Etf];
    policy.max_price_deviation_bps = None;
    policy.max_quote_age_seconds = None;
    let context = live_context_with_policy(
        &writer,
        account.clone(),
        policy,
        Box::new(LocalCandidateLiveWriter),
    )?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;

    let payload = handle_live_submit(
        &context,
        &scopes,
        &serde_json::json!({
            "account_id": account.as_str(),
            "approval_id": approval.approval_id.as_uuid().to_string(),
            "preview_id": order.preview_id.as_uuid().to_string(),
            "idempotency_key": "mcp-live-msft-submit"
        }),
    )
    .await?;

    assert_eq!(
        payload["broker_order_id"],
        "local-candidate-mcp-live-msft-submit"
    );
    Ok(())
}

#[tokio::test]
async fn mcp_live_cancel_returns_redacted_lifecycle_payload()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let context = live_context(&writer, account.clone())?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_CANCEL])?;
    let args = serde_json::json!({
        "account_id": account.as_str(),
        "broker_order_id": "broker-live-1",
        "idempotency_key": "mcp-live-cancel-key"
    });

    let payload = handle_live_cancel(&context, &scopes, &args).await?;
    assert_eq!(payload["broker_order_id"], "broker-live-1");
    assert_eq!(payload["status"], "cancelled");
    assert_eq!(payload["simulation"], true);
    assert_eq!(payload["broker_submitted"], false);
    assert_eq!(handle_live_cancel(&context, &scopes, &args).await?, payload);
    assert!(writer.pending_live_orders().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn mcp_live_cancel_keeps_pending_cancel_in_backlog() -> Result<(), Box<dyn std::error::Error>>
{
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let live_writer = PendingCancelWriter;
    let context = live_context_with_live_writer(&writer, account.clone(), &live_writer)?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_CANCEL])?;
    let args = serde_json::json!({
        "account_id": account.as_str(),
        "broker_order_id": "broker-live-pending",
        "idempotency_key": "mcp-live-cancel-pending-key"
    });

    let payload = handle_live_cancel(&context, &scopes, &args).await?;

    assert_eq!(payload["status"], "pending_cancel");
    let usd = ibkr_agent_gateway::testing::domain::CurrencyCode::new("USD").ok_or("USD")?;
    let counts = writer
        .live_rate_counts_with_session_currency(&account, Some(300), Some(&usd))
        .await?;
    assert_eq!(counts.submitted_in_session, 0);
    assert_eq!(counts.submitted_in_window, 0);
    assert!(counts.session_notional.is_none());
    let pending_live_orders = writer.pending_live_orders().await?;
    assert_eq!(pending_live_orders.len(), 1);
    assert_eq!(
        pending_live_orders[0].broker_order_id.as_str(),
        "broker-live-pending"
    );
    assert_eq!(
        pending_live_orders[0].last_status,
        LiveOrderLifecycleStatus::PendingCancel
    );
    Ok(())
}

#[tokio::test]
async fn mcp_live_modify_uses_live_gates_and_replays_idempotency()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    use ibkr_agent_gateway::testing::{
        auth::ORDERS_PREVIEW,
        domain::{OrderPreviewId, TimeInForce},
        mcp::order_workflows::{McpOrderWorkflowContext, handle_order_preview},
    };
    let fixtures = live::fresh_live_fixtures()?;
    let preview = handle_order_preview(
        &McpOrderWorkflowContext {
            backend: &fixtures.backend,
            audit_writer: &writer,
        },
        &ScopeSet::local_with_preview([ORDERS_PREVIEW])?,
        &serde_json::json!({"account_id":account.as_str(), "symbol":"AAPL", "side":"buy",
            "quantity":"1", "order_type":"limit", "limit_price":"123.75", "time_in_force":"gtc"}),
    )
    .await?;
    let preview_id = OrderPreviewId::parse(preview["preview_id"].as_str().ok_or("preview")?)?;
    let replacement_order = writer
        .load_order_preview(&preview_id)
        .await?
        .ok_or("saved preview")?
        .validated_order;
    assert_eq!(
        replacement_order.time_in_force,
        TimeInForce::GoodTillCancelled
    );
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        replacement_order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveModify(BrokerOrderId::from_static("live-order-1")),
    );
    writer.append_approval(&approval).await?;
    let context = live_context(&writer, account.clone())?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_MODIFY])?;
    let args = serde_json::json!({
        "account_id": account.as_str(),
        "broker_order_id": "live-order-1",
        "approval_id": approval.approval_id.as_uuid().to_string(),
        "preview_id": replacement_order.preview_id.as_uuid().to_string(),
        "idempotency_key": "live-modify-1",
        "time_in_force": "gtc",
        "limit_price": "123.75"
    });

    let first = handle_live_modify(&context, &scopes, &args).await?;
    let replay = handle_live_modify(&context, &scopes, &args).await?;

    assert_eq!(first["simulation"], true);
    assert_eq!(first["broker_submitted"], false);
    assert_eq!(first, replay);
    assert_eq!(first["account_id"], account.as_str());
    assert_eq!(first["broker_order_id"], "live-order-1");
    assert_eq!(first["notional"]["amount"], "123.75");
    assert_eq!(
        serde_json::from_value::<LiveOrderLifecycleStatus>(first["status"].clone())?,
        LiveOrderLifecycleStatus::Open
    );
    Ok(())
}

#[tokio::test]
async fn mcp_live_modify_invalid_changes_do_not_poison_idempotency_key()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let mut replacement_order = live::validated_order(account.clone())?;
    replacement_order.limit_price = Some(Money {
        amount: Decimal::new(12375, 2),
        currency: CurrencyCode::new("USD").ok_or("static currency rejected")?,
    });
    persist_live_preview(&writer, &replacement_order).await?;
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        replacement_order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveModify(BrokerOrderId::from_static("live-order-validate-first")),
    );
    writer.append_approval(&approval).await?;
    let context = live_context(&writer, account.clone())?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_MODIFY])?;
    let invalid_args = serde_json::json!({
        "account_id": account.as_str(),
        "broker_order_id": "live-order-validate-first",
        "approval_id": approval.approval_id.as_uuid().to_string(),
        "preview_id": replacement_order.preview_id.as_uuid().to_string(),
        "idempotency_key": "live-modify-validation-retry"
    });

    let error = handle_live_modify(&context, &scopes, &invalid_args)
        .await
        .err()
        .ok_or("empty live modify should be refused")?;
    assert_eq!(error.code, ErrorCode::OrderValidationFailed);

    let valid_args = serde_json::json!({
        "account_id": account.as_str(),
        "broker_order_id": "live-order-validate-first",
        "approval_id": approval.approval_id.as_uuid().to_string(),
        "preview_id": replacement_order.preview_id.as_uuid().to_string(),
        "idempotency_key": "live-modify-validation-retry",
        "limit_price": "123.75"
    });
    let payload = handle_live_modify(&context, &scopes, &valid_args).await?;

    assert_eq!(payload["broker_order_id"], "live-order-validate-first");
    assert_eq!(payload["notional"]["amount"], "123.75");
    Ok(())
}

#[tokio::test]
async fn mcp_live_submit_uses_audit_backed_rate_counters() -> Result<(), Box<dyn std::error::Error>>
{
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let order = live::validated_order(account.clone())?;
    persist_live_preview(&writer, &order).await?;
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveSubmit,
    );
    writer.append_approval(&approval).await?;
    let prior_lifecycle = LiveOrderLifecycleRecord {
        account_id: account.clone(),
        broker_order_id: ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static(
            "prior-live-1",
        ),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: None,
        execution_correlation: None,
        updated_at: time::OffsetDateTime::now_utc(),
    };
    writer
        .insert_order_idempotency(
            &IdempotencyKey::new("prior-live-rate-key")?,
            "prior-live-rate-hash",
            &serde_json::to_value(&prior_lifecycle)?,
        )
        .await?;

    let mut policy = live::live_limit_policy()?;
    if let Some(session_limit) = &mut policy.session_limit {
        session_limit.max_orders_per_session = 1;
    }
    policy.max_price_deviation_bps = None;
    policy.max_quote_age_seconds = None;
    let context = live_context_with_policy(
        &writer,
        account.clone(),
        policy,
        Box::new(LocalCandidateLiveWriter),
    )?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let result = handle_live_submit(
        &context,
        &scopes,
        &serde_json::json!({
            "account_id": account.as_str(),
            "approval_id": approval.approval_id.as_uuid().to_string(),
            "preview_id": order.preview_id.as_uuid().to_string(),
            "idempotency_key": "mcp-live-rate-limited"
        }),
    )
    .await;
    let Err(error) = result else {
        return Err("server-side rate counters should refuse the second live submit".into());
    };
    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    Ok(())
}

#[tokio::test]
async fn mcp_live_submit_uses_audit_backed_session_notional()
-> Result<(), Box<dyn std::error::Error>> {
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let account = live::account_id();
    let order = live::validated_order(account.clone())?;
    persist_live_preview(&writer, &order).await?;
    let mut approval_service = ApprovalService::default();
    let approval = approval_service.create_for(
        order.preview_id.clone(),
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ApprovalPurpose::LiveSubmit,
    );
    writer.append_approval(&approval).await?;
    let Some(currency) = CurrencyCode::new("USD") else {
        return Err("static currency rejected".into());
    };
    let prior_lifecycle = LiveOrderLifecycleRecord {
        account_id: account.clone(),
        broker_order_id: ibkr_agent_gateway::testing::domain::BrokerOrderId::from_static(
            "prior-live-notional",
        ),
        status: LiveOrderLifecycleStatus::Submitted,
        notional: Some(Money {
            amount: Decimal::new(4_950, 0),
            currency,
        }),
        execution_correlation: None,
        updated_at: time::OffsetDateTime::now_utc(),
    };
    writer
        .insert_order_idempotency(
            &IdempotencyKey::new("prior-live-notional-key")?,
            "prior-live-notional-hash",
            &serde_json::to_value(&prior_lifecycle)?,
        )
        .await?;

    let mut policy = live::live_limit_policy()?;
    if let Some(session_limit) = &mut policy.session_limit {
        session_limit.max_orders_per_session = 20;
        session_limit.max_session_notional = Some(Money {
            amount: Decimal::new(5_000, 0),
            currency: CurrencyCode::new("USD").ok_or("static currency rejected")?,
        });
    }
    policy.max_price_deviation_bps = None;
    policy.max_quote_age_seconds = None;
    let context = live_context_with_policy(
        &writer,
        account.clone(),
        policy,
        Box::new(LocalCandidateLiveWriter),
    )?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let result = handle_live_submit(
        &context,
        &scopes,
        &serde_json::json!({
            "account_id": account.as_str(),
            "approval_id": approval.approval_id.as_uuid().to_string(),
            "preview_id": order.preview_id.as_uuid().to_string(),
            "idempotency_key": "mcp-live-notional-limited"
        }),
    )
    .await;

    let Err(error) = result else {
        return Err("server-side session notional should refuse the live submit".into());
    };
    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    Ok(())
}

#[test]
fn remote_http_registry_can_authorize_live_tools_when_scope_is_allowed() {
    let tool = ibkr_agent_gateway::testing::mcp::find_broker_tool_schema_with_live(
        "ibkr_live_order_submit",
        true,
    );
    assert!(tool.is_some());
}

fn live_context<'a>(
    audit_writer: &'a SqliteAuditWriter,
    account: ibkr_agent_gateway::testing::domain::AccountId,
) -> Result<McpLiveOrderContext<'a>, Box<dyn std::error::Error>> {
    let mut policy = live::live_limit_policy()?;
    policy.max_price_deviation_bps = None;
    policy.max_quote_age_seconds = None;
    live_context_with_policy(
        audit_writer,
        account,
        policy,
        Box::new(LocalCandidateLiveWriter),
    )
}

fn live_context_with_live_writer<'a>(
    audit_writer: &'a SqliteAuditWriter,
    account: ibkr_agent_gateway::testing::domain::AccountId,
    writer: &'a dyn LiveOrderWriter,
) -> Result<McpLiveOrderContext<'a>, Box<dyn std::error::Error>> {
    let mut policy = live::live_limit_policy()?;
    policy.max_price_deviation_bps = None;
    policy.max_quote_age_seconds = None;
    let backend = Box::leak(Box::new(FakeBackend::new(FakeFixtureStore::new(
        "tests/fixtures/cpapi",
    ))));
    let policy_registry = Box::leak(Box::new(StaticPolicyRegistry::single(policy)));

    Ok(McpLiveOrderContext {
        backend,
        audit_writer,
        writer,
        policy_registry,
        live_config: live::live_config(account),
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "mcp live test"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    })
}

fn live_context_with_policy<'a>(
    audit_writer: &'a SqliteAuditWriter,
    account: ibkr_agent_gateway::testing::domain::AccountId,
    policy: ibkr_agent_gateway::testing::risk::LiveLimitPolicy,
    writer: Box<dyn LiveOrderWriter>,
) -> Result<McpLiveOrderContext<'a>, Box<dyn std::error::Error>> {
    let backend = Box::leak(Box::new(FakeBackend::new(FakeFixtureStore::new(
        "tests/fixtures/cpapi",
    ))));
    let writer = Box::leak(writer);
    let policy_registry = Box::leak(Box::new(StaticPolicyRegistry::single(policy)));

    Ok(McpLiveOrderContext {
        backend,
        audit_writer,
        writer,
        policy_registry,
        live_config: live::live_config(account),
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "mcp live test"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    })
}

struct PendingCancelWriter;

#[async_trait]
impl LiveOrderWriter for PendingCancelWriter {
    async fn submit_live(
        &self,
        _order: &ValidatedOrder,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveSubmitReceipt, GatewayError> {
        Err(GatewayError::new(
            ErrorCode::BrokerResponseInvalid,
            "submit is not used in this test",
            false,
            None,
        ))
    }

    async fn cancel_live(
        &self,
        _account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveCancelReceipt, GatewayError> {
        Ok(LiveCancelReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted: true,
            broker_status: Some("PendingCancel".to_string()),
        })
    }

    async fn modify_live(
        &self,
        _account_id: &ValidatedOrder,
        _broker_order_id: &BrokerOrderId,
        _changes: &OrderModifyFields,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveModifyReceipt, GatewayError> {
        Err(GatewayError::new(
            ErrorCode::BrokerResponseInvalid,
            "modify is not used in this test",
            false,
            None,
        ))
    }
}

struct BlockingFirstWriter {
    calls: std::sync::atomic::AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl LiveOrderWriter for BlockingFirstWriter {
    async fn submit_live(
        &self,
        order: &ValidatedOrder,
        key: &IdempotencyKey,
    ) -> Result<LiveSubmitReceipt, GatewayError> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        LocalCandidateLiveWriter.submit_live(order, key).await
    }
    async fn cancel_live(
        &self,
        account: &AccountId,
        order: &BrokerOrderId,
        key: &IdempotencyKey,
    ) -> Result<LiveCancelReceipt, GatewayError> {
        LocalCandidateLiveWriter
            .cancel_live(account, order, key)
            .await
    }
    async fn modify_live(
        &self,
        account: &ValidatedOrder,
        order: &BrokerOrderId,
        changes: &OrderModifyFields,
        key: &IdempotencyKey,
    ) -> Result<LiveModifyReceipt, GatewayError> {
        LocalCandidateLiveWriter
            .modify_live(account, order, changes, key)
            .await
    }
}

#[tokio::test]
async fn concurrent_submits_cannot_share_one_approval() -> Result<(), Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let request = live::live_submit_request()?;
    persist_live_preview(&audit, &request.order).await?;
    audit.append_approval(&request.approval).await?;
    let writer = BlockingFirstWriter {
        calls: std::sync::atomic::AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    };
    let context = live_context_with_live_writer(&audit, request.order.account_id.clone(), &writer)?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let first_args = serde_json::json!({"account_id":request.order.account_id.as_str(), "preview_id":request.order.preview_id.as_uuid().to_string(), "approval_id":request.approval.approval_id.as_uuid().to_string(), "idempotency_key":"first-reservation"});
    let mut second_args = first_args.clone();
    second_args["idempotency_key"] = serde_json::json!("second-reservation");
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(handle_live_submit(&context, &scopes, &first_args), async {
            writer.entered.notified().await;
            let result = handle_live_submit(&context, &scopes, &second_args).await;
            writer.release.notify_one();
            result
        })
    })
    .await?;
    first?;
    assert_eq!(
        second.err().map(|error| error.code),
        Some(ErrorCode::ApprovalConsumed)
    );
    assert_eq!(writer.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn concurrent_live_writes_with_distinct_approvals_cannot_race_account_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let request = live::live_submit_request()?;
    persist_live_preview(&audit, &request.order).await?;
    audit.append_approval(&request.approval).await?;
    let mut second_approval = request.approval.clone();
    second_approval.approval_id = ibkr_agent_gateway::testing::approval::ApprovalId::new();
    audit.append_approval(&second_approval).await?;
    let writer = BlockingFirstWriter {
        calls: std::sync::atomic::AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    };
    let context = live_context_with_live_writer(&audit, request.order.account_id.clone(), &writer)?;
    let scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let first_args = serde_json::json!({"account_id":request.order.account_id.as_str(),"preview_id":request.order.preview_id.as_uuid().to_string(),"approval_id":request.approval.approval_id.as_uuid().to_string(),"idempotency_key":"account-one"});
    let mut second_args = first_args.clone();
    second_args["approval_id"] =
        serde_json::json!(second_approval.approval_id.as_uuid().to_string());
    second_args["idempotency_key"] = serde_json::json!("account-two");
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(handle_live_submit(&context, &scopes, &first_args), async {
            writer.entered.notified().await;
            let result = handle_live_submit(&context, &scopes, &second_args).await;
            writer.release.notify_one();
            result
        })
    })
    .await?;
    first?;
    assert_eq!(
        second.err().map(|error| error.code),
        Some(ErrorCode::LiveLimitRefused)
    );
    assert_eq!(writer.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Once the first receipt commits, a retry can acquire ownership and evaluate fresh counters.
    handle_live_submit(&context, &scopes, &second_args).await?;
    assert_eq!(writer.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    Ok(())
}
