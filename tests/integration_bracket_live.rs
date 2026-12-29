#![cfg(feature = "unstable-internal-test-support")]

use async_trait::async_trait;
// Use the stable exports for implementers of the new group capability.
use ibkr_agent_gateway::orders::{GroupSubmitReceipt, OrderGroupId, ValidatedOrderGroup};
use ibkr_agent_gateway::testing::{
    approval::ApprovalService,
    audit::{AuditHmacKey, SqliteAuditWriter},
    auth::{ORDERS_LIVE_SUBMIT, ORDERS_PREVIEW, ScopeSet},
    domain::{
        AccountId, BrokerOrderId, ErrorCode, GatewayError, LocalUserId, OrderPreviewId,
        ValidatedOrder,
    },
    mcp::order_groups::{McpOrderGroupContext, handle_bracket_preview, handle_live_bracket_submit},
    orders::{
        IdempotencyKey, IdempotencyStore, KillSwitch, LiveCancelReceipt, LiveGroupSubmitRequest,
        LiveModifyReceipt, LiveOrderGroupWriter, LiveOrderWriter, LiveSubmitReceipt,
        LocalCandidateLiveGroupWriter, LocalCandidateLiveWriter, OrderModifyFields,
        PaperToLiveMigrationChecklist, SequentialLiveOrderGroupWriter, submit_live_group_order,
    },
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[path = "common/live.rs"]
mod live;

fn bracket_request() -> Result<LiveGroupSubmitRequest, GatewayError> {
    let account = AccountId::from_static("U1234567");
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: account.clone(),
        parent: live::validated_order(account.clone())?,
        take_profit: live::validated_order(account.clone())?,
        stop_loss: live::validated_order(account.clone())?,
    };
    Ok(LiveGroupSubmitRequest {
        group,
        idempotency_key: IdempotencyKey::new("live-bracket")?,
        live_config: live::live_config(account),
        live_scope_granted: true,
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "test"),
        audit_available: true,
        live_limit_policy: live::live_limit_policy()?,
        live_limit_contexts: vec![
            live::live_limit_context()?,
            live::live_limit_context()?,
            live::live_limit_context()?,
        ],
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    })
}

#[tokio::test]
async fn live_bracket_refuses_mismatched_policy_before_reservation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut request = bracket_request()?;
    request.live_limit_policy.policy_id = "another-policy".into();
    let mut store = IdempotencyStore::default();
    let error = submit_live_group_order(request, &LocalCandidateLiveGroupWriter, &mut store)
        .await
        .err()
        .ok_or("accepted the wrong risk policy")?;
    assert_eq!(error.code, ErrorCode::LivePolicyUnknown);
    assert!(store.is_empty());
    Ok(())
}

#[tokio::test]
async fn live_bracket_access_checks_precede_idempotency() -> Result<(), Box<dyn std::error::Error>>
{
    async fn refused(
        disable: fn(&mut LiveGroupSubmitRequest),
        expected: ErrorCode,
        reason: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut request = bracket_request()?;
        disable(&mut request);
        let mut store = IdempotencyStore::default();
        let error = submit_live_group_order(request, &LocalCandidateLiveGroupWriter, &mut store)
            .await
            .err()
            .ok_or("incomplete access checks should refuse")?;
        assert_eq!(error.code, expected);
        assert!(error.message.contains(reason), "{error}");
        assert!(store.is_empty(), "unexpected reservation before {reason}");
        Ok(())
    }

    refused(
        |r| r.live_config.enabled = false,
        ErrorCode::LiveTradingDisabled,
        "disabled",
    )
    .await?;
    refused(
        |r| r.live_config.allowed_accounts.clear(),
        ErrorCode::LiveGateMissing,
        "allowlist",
    )
    .await?;
    refused(
        |r| r.live_scope_granted = false,
        ErrorCode::LiveGateMissing,
        "group submit scope",
    )
    .await?;
    refused(
        |r| r.kill_switch = KillSwitch::closed(LocalUserId::from_static("operator"), "test"),
        ErrorCode::LiveKillSwitchClosed,
        "kill switch",
    )
    .await?;
    refused(
        |r| r.audit_available = false,
        ErrorCode::LiveGateMissing,
        "audit storage",
    )
    .await?;
    refused(
        |r| r.migration_checklist.limits_reviewed = false,
        ErrorCode::LiveMigrationRequired,
        "checklist",
    )
    .await?;
    refused(
        |r| r.live_limit_contexts.clear(),
        ErrorCode::LiveGateMissing,
        "all three legs",
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn mcp_live_bracket_submit_consumes_approvals_and_replays()
-> Result<(), Box<dyn std::error::Error>> {
    let fixtures = live::fresh_live_fixtures()?;
    let writer =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let live_writer = LocalCandidateLiveWriter;
    let live_group_writer = SequentialLiveOrderGroupWriter::new(&live_writer);
    let account = live::account_id();
    let mut context = McpOrderGroupContext {
        backend: &fixtures.backend,
        audit_writer: &writer,
        live_config: live::live_config(account.clone()),
        live_limit_policy: live::live_limit_policy()?,
        live_group_writer: &live_group_writer,
        kill_switch: KillSwitch::open(LocalUserId::from_static("operator"), "test"),
        migration_checklist: PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static(
            "operator",
        )),
    };
    let preview = handle_bracket_preview(
        &context,
        &ScopeSet::local_with_preview([ORDERS_PREVIEW])?,
        &json!({
            "account_id": account.as_str(),
            "symbol": "AAPL",
            "side": "buy",
            "quantity": "1",
            "entry_limit_price": "200",
            "take_profit_limit_price": "205",
            "stop_loss_stop_price": "195"
        }),
    )
    .await?;
    assert_eq!(preview["account_mode"], "live");
    let mut service = ApprovalService::default();
    let parent = approve_leg(&writer, &mut service, &preview, "parent", &account).await?;
    let take_profit = approve_leg(&writer, &mut service, &preview, "take_profit", &account).await?;
    let stop_loss = approve_leg(&writer, &mut service, &preview, "stop_loss", &account).await?;
    let args = json!({
        "account_id": account.as_str(),
        "parent_approval_id": parent,
        "take_profit_approval_id": take_profit,
        "stop_loss_approval_id": stop_loss,
        "idempotency_key": "live-bracket-mcp"
    });

    // The stop-loss leg has no executable price bound and must not bypass a
    // configured notional cap, even with a fresh quote and valid approvals.
    let error = handle_live_bracket_submit(
        &context,
        &ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?,
        &args,
    )
    .await
    .err()
    .ok_or("unbounded stop leg must refuse configured notional caps")?;
    assert_eq!(error.code, ErrorCode::LiveLimitRefused);
    assert!(error.message.contains("LIVE_NOTIONAL_UNAVAILABLE"));

    // This test exercises simulated approval/idempotency workflow only. An
    // explicitly uncapped simulation policy permits its unbounded stop leg.
    context.live_limit_policy.max_notional = None;
    if let Some(limit) = &mut context.live_limit_policy.session_limit {
        limit.max_session_notional = None;
    }
    let first = handle_live_bracket_submit(
        &context,
        &ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?,
        &args,
    )
    .await?;
    let replay = handle_live_bracket_submit(
        &context,
        &ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?,
        &args,
    )
    .await?;

    assert_eq!(first, replay);
    assert_eq!(first["broker_order_ids"].as_array().map(Vec::len), Some(3));
    for approval_id in [parent, take_profit, stop_loss] {
        let loaded = writer
            .load_approval(&ibkr_agent_gateway::testing::approval::ApprovalId::parse(
                &approval_id,
            )?)
            .await?
            .ok_or("approval should remain persisted")?;
        assert_eq!(
            loaded.status,
            ibkr_agent_gateway::testing::approval::ApprovalStatus::Consumed
        );
    }
    Ok(())
}

async fn approve_leg(
    writer: &SqliteAuditWriter,
    service: &mut ApprovalService,
    preview: &Value,
    leg: &str,
    account: &AccountId,
) -> Result<String, Box<dyn std::error::Error>> {
    let preview_id = OrderPreviewId::parse(
        preview[leg]["preview_id"]
            .as_str()
            .ok_or("preview id should be serialized")?,
    )?;
    let approval = service.create_for(
        preview_id,
        account.clone(),
        LocalUserId::from_static("operator"),
        300,
        ibkr_agent_gateway::testing::approval::ApprovalPurpose::LiveBracket,
    );
    writer.append_approval(&approval).await?;
    Ok(approval.approval_id.as_uuid().to_string())
}

#[tokio::test]
async fn live_bracket_submit_returns_three_broker_ids() -> Result<(), Box<dyn std::error::Error>> {
    let request = bracket_request()?;
    let mut store = IdempotencyStore::default();

    let lifecycle =
        submit_live_group_order(request, &LocalCandidateLiveGroupWriter, &mut store).await?;
    assert_eq!(lifecycle.broker_order_ids.len(), 3);
    assert!(
        lifecycle
            .broker_order_ids
            .iter()
            .all(|id: &BrokerOrderId| id.as_str().starts_with("live-bracket-"))
    );
    Ok(())
}

#[tokio::test]
async fn live_group_without_explicit_capability_refuses_before_parent_submit()
-> Result<(), Box<dyn std::error::Error>> {
    let account = AccountId::from_static("U1234567");
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: account.clone(),
        parent: live::validated_order(account.clone())?,
        take_profit: live::validated_order(account.clone())?,
        stop_loss: live::validated_order(account)?,
    };
    let broker = FailingAfterParentWriter {
        submit_calls: AtomicUsize::new(0),
    };
    let writer = SequentialLiveOrderGroupWriter::new(&broker);
    let error = writer
        .submit_live_group(&group, &IdempotencyKey::new("live-bracket-partial")?)
        .await
        .err()
        .ok_or("missing group capability must refuse before submitting any leg")?;

    assert_eq!(error.code, ErrorCode::BrokerCapabilityUnavailable);
    assert_eq!(broker.submit_calls.load(Ordering::SeqCst), 0);
    Ok(())
}

struct FailingAfterParentWriter {
    submit_calls: AtomicUsize,
}

#[async_trait]
impl LiveOrderWriter for FailingAfterParentWriter {
    async fn submit_live(
        &self,
        _order: &ValidatedOrder,
        idempotency_key: &IdempotencyKey,
    ) -> Result<LiveSubmitReceipt, GatewayError> {
        self.submit_calls.fetch_add(1, Ordering::SeqCst);
        if idempotency_key.as_str().ends_with("-parent") {
            return Ok(LiveSubmitReceipt {
                broker_order_id: BrokerOrderId::from_static("live-parent-submitted"),
                broker_status: Some("Submitted".to_string()),
            });
        }
        Err(GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "simulated later bracket leg failure",
            true,
            Some("retry after checking broker state".to_string()),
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
            broker_status: Some("Cancelled".to_string()),
        })
    }

    async fn modify_live(
        &self,
        _account_id: &ValidatedOrder,
        broker_order_id: &BrokerOrderId,
        _changes: &OrderModifyFields,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<LiveModifyReceipt, GatewayError> {
        Ok(LiveModifyReceipt {
            broker_order_id: broker_order_id.clone(),
            accepted: true,
            broker_status: Some("Modified".to_string()),
        })
    }
}

#[tokio::test]
async fn bundled_client_portal_writer_refuses_group_before_any_network_call()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::cpapi::{ClientPortalClient, ClientPortalLiveWriter};
    let client = ClientPortalClient::new(url::Url::parse("http://127.0.0.1:9/v1/api/")?, false)?;
    let broker = ClientPortalLiveWriter::new(client);
    let writer = SequentialLiveOrderGroupWriter::new(&broker);
    let account = AccountId::from_static("U1234567");
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: account.clone(),
        parent: live::validated_order(account.clone())?,
        take_profit: live::validated_order(account.clone())?,
        stop_loss: live::validated_order(account)?,
    };
    let error = writer
        .submit_live_group(&group, &IdempotencyKey::new("unsupported-cpapi-bracket")?)
        .await
        .err()
        .ok_or("CPAPI group must refuse")?;
    assert_eq!(error.code, ErrorCode::BrokerCapabilityUnavailable);
    Ok(())
}

#[tokio::test]
async fn local_candidate_writer_explicitly_supports_simulated_groups()
-> Result<(), Box<dyn std::error::Error>> {
    let account = AccountId::from_static("U1234567");
    let group = ValidatedOrderGroup {
        group_id: OrderGroupId::new(),
        account_id: account.clone(),
        parent: live::validated_order(account.clone())?,
        take_profit: live::validated_order(account.clone())?,
        stop_loss: live::validated_order(account)?,
    };
    let receipt: GroupSubmitReceipt = LiveOrderWriter::submit_live_group(
        &LocalCandidateLiveWriter,
        &group,
        &IdempotencyKey::new("simulated-bracket")?,
    )
    .await?;
    assert_eq!(receipt.broker_order_ids.len(), 3);
    assert!(
        receipt
            .broker_order_ids
            .iter()
            .all(|id| id.as_str().starts_with("live-bracket-simulated-bracket-"))
    );
    Ok(())
}
