//! Shared checks for live order operations.

use super::{
    KillSwitch, PaperToLiveMigrationChecklist, live_migration::validate_paper_to_live_migration,
};

use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{AccountId, ErrorCode, GatewayError};
use crate::internal::risk::{
    LiveGate, LiveLimitPolicy, LivePolicyRegistry, LiveTradingGate, RiskDecision, RiskRefusal,
    refusal_for_gate,
};

/// These operations share access checks, but only group submission adds per-leg limits.
pub(super) enum LiveAction {
    Cancel,
    GroupSubmit,
}

impl LiveAction {
    pub(super) fn validate_access(
        self,
        config: &LiveTradingConfig,
        account: &AccountId,
        scope_granted: bool,
        kill_switch: &KillSwitch,
        audit_available: bool,
        checklist: &PaperToLiveMigrationChecklist,
    ) -> Result<(), GatewayError> {
        let missing = if !config.enabled {
            LiveGate::FeatureEnabled
        } else if !config.allowed_accounts.contains(account) {
            LiveGate::AccountAllowlisted
        } else if !scope_granted {
            LiveGate::LiveScopeGranted
        } else if !kill_switch.is_open() {
            LiveGate::KillSwitchOpen
        } else if !audit_available {
            LiveGate::AuditAvailable
        } else {
            return validate_paper_to_live_migration(checklist);
        };
        let mut refusal = refusal_for_gate(missing);
        let (action, scope) = match self {
            Self::Cancel => ("cancel", "cancel"),
            Self::GroupSubmit => ("group submit", "submit"),
        };
        if missing == LiveGate::LiveScopeGranted {
            refusal.message = format!("Live {action} scope is missing");
            refusal.user_action = Some(format!("Grant the live {scope} scope"));
        } else if missing == LiveGate::AuditAvailable {
            refusal.message = format!("Live {action} requires audit storage");
        }
        Err(GatewayError::new(
            gate_error_code(missing),
            refusal.message,
            false,
            refusal.user_action,
        ))
    }
}

fn gate_error_code(gate: LiveGate) -> ErrorCode {
    match gate {
        LiveGate::FeatureEnabled => ErrorCode::LiveTradingDisabled,
        LiveGate::KillSwitchOpen => ErrorCode::LiveKillSwitchClosed,
        LiveGate::PaperToLiveChecklist => ErrorCode::LiveMigrationRequired,
        _ => ErrorCode::LiveGateMissing,
    }
}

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
    let refusal = refusal_for_gate(*first);
    Err(GatewayError::new(
        gate_error_code(*first),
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
