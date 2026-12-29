//! Shared live submit and modify checks.

use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::risk::{
    LiveGate, LiveLimitPolicy, LivePolicyRegistry, LiveTradingGate, RiskDecision, RiskRefusal,
    refusal_for_gate,
};

pub(super) async fn load_policy(
    config: &LiveTradingConfig,
    registry: &dyn LivePolicyRegistry,
) -> Result<LiveLimitPolicy, GatewayError> {
    let policy_id = required_policy_id(config)?;
    let policy = registry.load_policy(policy_id).await?;
    verify_policy_id(policy_id, &policy)?;
    Ok(policy)
}

pub(super) fn required_policy_id(config: &LiveTradingConfig) -> Result<&str, GatewayError> {
    let Some(policy_id) = config
        .risk_policy_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    else {
        return Err(GatewayError::new(
            ErrorCode::LiveGateMissing,
            "Live risk policy id is missing",
            false,
            Some("Configure live_trading.risk_policy_id".to_string()),
        ));
    };
    Ok(policy_id)
}

pub(super) fn verify_policy_id(
    policy_id: &str,
    policy: &LiveLimitPolicy,
) -> Result<(), GatewayError> {
    if policy.policy_id != policy_id {
        return Err(GatewayError::new(
            ErrorCode::LivePolicyUnknown,
            "Loaded live risk policy does not match the configured id",
            false,
            Some("Verify the live policy registry".to_string()),
        ));
    }
    Ok(())
}

/// Keep detailed approval and risk errors when they are the only refusal.
/// For multiple failures the gate model defines the reporting priority.
pub(super) fn enforce(
    gate: LiveTradingGate,
    decision: RiskDecision,
    approval: Result<(), GatewayError>,
    operation: &str,
) -> Result<(), GatewayError> {
    let gate = LiveTradingGate {
        approval_record: approval.is_ok(),
        risk_policy_pass: matches!(decision, RiskDecision::Allow { .. }),
        // Submit and modify requests already contain a validated IdempotencyKey.
        idempotency_key: true,
        ..gate
    };
    let missing = gate.missing_gates();
    let Some(first) = missing.first() else {
        return Ok(());
    };
    if missing.len() == 1 {
        if *first == LiveGate::ApprovalRecord {
            approval?;
        }
        if *first == LiveGate::RiskPolicyPass
            && let RiskDecision::Refuse { refusals } = decision
        {
            return Err(limit_error(refusals, operation));
        }
    }
    let code = match first {
        LiveGate::FeatureEnabled => ErrorCode::LiveTradingDisabled,
        LiveGate::KillSwitchOpen => ErrorCode::LiveKillSwitchClosed,
        LiveGate::PaperToLiveChecklist => ErrorCode::LiveMigrationRequired,
        _ => ErrorCode::LiveGateMissing,
    };
    let refusal = refusal_for_gate(*first);
    Err(GatewayError::new(
        code,
        format!("Live gate refused {operation}: {}", refusal.code),
        false,
        refusal.user_action,
    ))
}

pub(super) fn limit_error(refusals: Vec<RiskRefusal>, operation: &str) -> GatewayError {
    let refusal = refusals
        .into_iter()
        .next()
        .unwrap_or_else(|| refusal_for_gate(LiveGate::RiskPolicyPass));
    GatewayError::new(
        ErrorCode::LiveLimitRefused,
        format!("Live limit refused {operation}: {}", refusal.code),
        false,
        refusal.user_action,
    )
}
