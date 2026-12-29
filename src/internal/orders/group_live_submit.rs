//! Live bracket submit flow.

use super::{
    IdempotencyKey, IdempotencyStore, KillSwitch, LiveOrderGroupWriter,
    PaperToLiveMigrationChecklist, idempotency::stable_request_hash, live_gate::LiveAction,
};
use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{ErrorCode, GatewayError, OrderGroupLifecycle, ValidatedOrderGroup};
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
    mut request: LiveGroupSubmitRequest,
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
    apply_group_exposure(&request.group, &mut request.live_limit_contexts)?;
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
    let response = writer
        .submit_live_group(&request.group, &request.idempotency_key)
        .await;
    let receipt = IdempotencyStore::writer_result(
        Some(idempotency_store),
        &request.idempotency_key,
        response,
    )?;
    let result = receipt.into_lifecycle(request.group)?;
    idempotency_store.complete(&request.idempotency_key, &result)?;
    Ok(result)
}

/// Each leg sees at least the preceding leg's exposure plus its own counters.
/// A caller that has already accounted for prior legs must not be double-charged.
pub(crate) fn apply_group_exposure(
    group: &ValidatedOrderGroup,
    contexts: &mut [LiveLimitContext],
) -> Result<(), GatewayError> {
    let [parent, target, stop] = contexts else {
        return Err(GatewayError::new(
            ErrorCode::LiveGateMissing,
            "Live group submit requires limit context for all three legs",
            false,
            Some("Load live limit context for parent, take-profit, and stop-loss".into()),
        ));
    };
    include_prior_leg(target, parent, &group.parent)?;
    include_prior_leg(stop, target, &group.take_profit)
}

fn include_prior_leg(
    next: &mut LiveLimitContext,
    prior: &LiveLimitContext,
    order: &crate::internal::domain::ValidatedOrder,
) -> Result<(), GatewayError> {
    next.submitted_in_window = next
        .submitted_in_window
        .max(prior.submitted_in_window.saturating_add(1));
    next.submitted_in_session = next
        .submitted_in_session
        .max(prior.submitted_in_session.saturating_add(1));
    if let (Some(exposure), Some(previous), Some(price)) = (
        &mut next.session_notional,
        &prior.session_notional,
        &order.limit_price,
    ) && previous.currency == price.currency
        && exposure.currency == price.currency
        && !exposure.amount.is_sign_negative()
    {
        let minimum = price
            .amount
            .checked_mul(order.quantity.value)
            .and_then(|amount| previous.amount.checked_add(amount))
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorCode::LiveLimitRefused,
                    "Bracket exposure exceeds decimal range",
                    false,
                    None,
                )
            })?;
        exposure.amount = exposure.amount.max(minimum);
    }
    Ok(())
}

fn evaluate_group_limits(
    group: &ValidatedOrderGroup,
    policy: &LiveLimitPolicy,
    contexts: &[LiveLimitContext],
) -> Result<(), GatewayError> {
    for (order, context) in [&group.parent, &group.take_profit, &group.stop_loss]
        .into_iter()
        .zip(contexts)
    {
        if let RiskDecision::Refuse { refusals } = evaluate_live_limits(order, policy, context) {
            return Err(super::live_gate::limit_error(refusals, "bracket leg"));
        }
    }
    Ok(())
}
