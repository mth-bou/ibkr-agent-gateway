//! Shared live submit and modify checks.

use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{ErrorCode, GatewayError};
use crate::internal::risk::{LiveLimitPolicy, LivePolicyRegistry};

pub(super) async fn load_policy(
    config: &LiveTradingConfig,
    registry: &dyn LivePolicyRegistry,
) -> Result<LiveLimitPolicy, GatewayError> {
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
    let policy = registry.load_policy(policy_id).await?;
    if policy.policy_id != policy_id {
        return Err(GatewayError::new(
            ErrorCode::LivePolicyUnknown,
            "Loaded live risk policy does not match the configured id",
            false,
            Some("Verify the live policy registry".to_string()),
        ));
    }
    Ok(policy)
}
