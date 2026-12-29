#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    approval::ApprovalPurpose,
    audit::{AuditHmacKey, SqliteAuditWriter},
    auth::{ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT, ScopeSet},
    backend::{FakeBackend, FakeFixtureStore},
    domain::{AccountMode, AuditEventId, BrokerOrderId, ErrorCode},
    mcp::live_orders::{McpLiveOrderContext, handle_live_order_tool},
    orders::{IdempotencyKey, LocalCandidateLiveWriter, create_order_preview},
    risk::StaticPolicyRegistry,
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn live_policy_lookup_fails_before_dispatch_and_releases_the_key_and_approval()
-> Result<(), Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let request = live::live_submit_request()?;
    let account = request.order.account_id.clone();
    let preview = create_order_preview(&request.order, AuditEventId::new(), None, None)?;
    audit
        .append_order_preview_for_mode(&preview, &request.order, AccountMode::Live)
        .await?;
    let mut context = McpLiveOrderContext {
        backend: &FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi")),
        audit_writer: &audit,
        writer: &LocalCandidateLiveWriter,
        policy_registry: &StaticPolicyRegistry::default(),
        live_config: request.live_config,
        kill_switch: request.kill_switch,
        migration_checklist: request.migration_checklist,
    };
    for (name, scope, purpose) in [
        (
            "ibkr_live_order_submit",
            ORDERS_LIVE_SUBMIT,
            ApprovalPurpose::LiveSubmit,
        ),
        (
            "ibkr_live_order_modify",
            ORDERS_LIVE_MODIFY,
            ApprovalPurpose::LiveModify(BrokerOrderId::from_static("broker-order")),
        ),
    ] {
        let scopes = ScopeSet::local_with_live([scope])?;
        let key = IdempotencyKey::new(format!("lookup-{name}"))?;
        let mut approval = live::approval_for_order(account.clone(), &request.order);
        approval.purpose = purpose;
        audit.append_approval(&approval).await?;
        let mut args = json!({
            "account_id":"wrong-account","preview_id":preview.preview_id,
            "approval_id":approval.approval_id,"idempotency_key":key.as_str()
        });
        if scope == ORDERS_LIVE_MODIFY {
            args["broker_order_id"] = json!("broker-order");
            args["limit_price"] = json!("100");
        }
        let denied = handle_live_order_tool(&context, &scopes, name, &args).await;
        assert_eq!(
            denied.err().map(|error| error.code),
            Some(ErrorCode::InputUnauthorizedAccount)
        );
        args["account_id"] = json!(account);
        let denied = handle_live_order_tool(&context, &scopes, name, &args).await;
        assert_eq!(
            denied.err().map(|error| error.code),
            Some(ErrorCode::LivePolicyUnknown)
        );
        let policy_id = context.live_config.risk_policy_id.take();
        let unconfigured = handle_live_order_tool(&context, &scopes, name, &args).await;
        assert_eq!(
            unconfigured.err().map(|error| error.code),
            Some(ErrorCode::LiveGateMissing)
        );
        context.live_config.risk_policy_id = policy_id;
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
