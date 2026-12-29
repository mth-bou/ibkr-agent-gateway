//! Live bracket submit flow.

use super::{
    IdempotencyKey, IdempotencyStore, KillSwitch, LiveOrderGroupWriter,
    PaperToLiveMigrationChecklist, idempotency::stable_request_hash, live_gate::LiveAction,
};
use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{
    ErrorCode, GatewayError, OrderGroupLifecycle, OrderGroupStatus, ValidatedOrderGroup,
};
use crate::internal::risk::{
    LiveLimitContext, LiveLimitPolicy, RiskDecision, evaluate_live_limits,
};

/// Live group submit request.
#[derive(Clone, Debug)]
pub struct LiveGroupSubmitRequest {
    /// Validated group.
    pub group: ValidatedOrderGroup,
    /// Idempotency key.
    pub idempotency_key: IdempotencyKey,
    /// Live trading config.
    pub live_config: LiveTradingConfig,
    /// Whether caller has live submit scope.
    pub live_scope_granted: bool,
    /// Kill switch.
    pub kill_switch: KillSwitch,
    /// Whether audit storage is available.
    pub audit_available: bool,
    /// Live hard-limit policy loaded from trusted runtime configuration.
    pub live_limit_policy: LiveLimitPolicy,
    /// Live hard-limit contexts for parent, take-profit, and stop-loss legs.
    pub live_limit_contexts: Vec<LiveLimitContext>,
    /// Migration acknowledgement.
    pub migration_checklist: PaperToLiveMigrationChecklist,
}

/// Submits a live group through the configured writer.
///
/// # Safety
///
/// This lower-level service assumes the caller already loaded an approved,
/// unexpired bracket group and supplied the trusted live limit policy plus
/// per-leg contexts. MCP handlers enforce the approval and preview-expiration
/// gates before building this request; additional call-sites must do the same
/// before invoking the live writer.
pub async fn submit_live_group_order(
    request: LiveGroupSubmitRequest,
    writer: &dyn LiveOrderGroupWriter,
    idempotency_store: &mut IdempotencyStore,
) -> Result<OrderGroupLifecycle, GatewayError> {
    LiveAction::GroupSubmit.validate_access(
        &request.live_config,
        &request.group.account_id,
        request.live_scope_granted,
        &request.kill_switch,
        request.audit_available,
        &request.migration_checklist,
    )?;
    let policy_id = super::live_gate::required_policy_id(&request.live_config)?;
    super::live_gate::verify_policy_id(policy_id, &request.live_limit_policy)?;
    evaluate_group_limits(
        &request.group,
        &request.live_limit_policy,
        &request.live_limit_contexts,
    )?;

    let request_hash = stable_request_hash("live.group.submit", &request.group)?;
    if let Some(result) =
        idempotency_store.begin_or_replay(request.idempotency_key.clone(), request_hash)?
    {
        return Ok(result);
    }
    let receipt = writer
        .submit_live_group(&request.group, &request.idempotency_key)
        .await?;
    let result = OrderGroupLifecycle {
        group_id: request.group.group_id,
        account_id: request.group.account_id,
        broker_order_ids: receipt.broker_order_ids,
        status: OrderGroupStatus::Submitted,
    };
    idempotency_store.complete(&request.idempotency_key, &result)?;
    Ok(result)
}

fn evaluate_group_limits(
    group: &ValidatedOrderGroup,
    policy: &LiveLimitPolicy,
    contexts: &[LiveLimitContext],
) -> Result<(), GatewayError> {
    if contexts.len() != 3 {
        return Err(GatewayError::new(
            ErrorCode::LiveGateMissing,
            "Live group submit requires limit context for all three legs",
            false,
            Some("Load live limit context for parent, take-profit, and stop-loss".into()),
        ));
    }
    for (order, context) in [
        (&group.parent, &contexts[0]),
        (&group.take_profit, &contexts[1]),
        (&group.stop_loss, &contexts[2]),
    ] {
        if let RiskDecision::Refuse { refusals } = evaluate_live_limits(order, policy, context) {
            return Err(super::live_gate::limit_error(refusals, "bracket leg"));
        }
    }
    Ok(())
}
