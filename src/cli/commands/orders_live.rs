//! Live order commands.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::approval::ApprovalId;
use crate::internal::audit::{
    OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
    SqliteAuditWriter,
};
use crate::internal::backend::IbkrBackend;
use crate::internal::config::LiveTradingConfig;
use crate::internal::domain::{
    BrokerOrderId, ErrorCode, GatewayError, LocalUserId, MarketSnapshot, ValidatedOrder,
};
use crate::internal::orders::{
    IdempotencyKey, IdempotencyStore, LiveCancelRequest, LiveOrderWriter, LiveSubmitRequest,
    PaperToLiveMigrationChecklist, cancel_live_order, handle_pending_order_error,
    stable_request_hash, submit_live_order,
};
use crate::internal::risk::{
    LiveLimitContext, LiveLimitPolicy, StaticPolicyRegistry, apply_live_rate_counters,
    live_limit_context_for_order,
};

use serde::Serialize;

const LIVE_SUBMIT_HUMAN_OUTPUT: &str = "live order candidate recorded";
const LIVE_CANCEL_HUMAN_OUTPUT: &str = "live cancel candidate recorded";

/// Runs a live submit command.
pub async fn submit(
    runtime: LiveOrderCommandRuntime<'_>,
    account: &str,
    approval_id: &str,
    idempotency_key: &str,
    gates: LiveCommandGates,
    json: bool,
) -> Result<(), GatewayError> {
    validate_live_command_flags(gates)?;
    let audit_writer = runtime.audit_writer;
    let account_id = parse_account_id(account)?;
    let approval_id = ApprovalId::parse(approval_id)?;
    let approval = audit_writer
        .load_approval(&approval_id)
        .await?
        .ok_or_else(missing_approval)?;
    let preview_record = audit_writer
        .load_order_preview(&approval.preview_id)
        .await?
        .ok_or_else(missing_preview)?;
    if approval.account_id != account_id || preview_record.validated_order.account_id != account_id
    {
        return Err(GatewayError::new(
            ErrorCode::InputUnauthorizedAccount,
            "Requested account does not match the approved live order",
            false,
            Some("Use the account associated with the approval and preview".to_string()),
        ));
    }
    let idempotency_key = IdempotencyKey::new(idempotency_key)?;
    let request_hash = stable_request_hash(
        "cli.live.submit",
        &LiveSubmitCliFingerprint {
            account,
            approval_id: approval_id.as_uuid().to_string(),
            gates,
        },
    )?;
    if let Some(payload) = audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return print_output(json, "live order candidate replayed", &payload);
    }

    let market_snapshot = runtime
        .backend
        .market_snapshot(&preview_record.validated_order.contract_id)
        .await?;
    let live_config = live_config_for_invocation(runtime.live_config, gates.enable_live);
    let live_policy = configured_live_limit_policy(&live_config, runtime.live_policy)?;
    let mut live_limit_context =
        live_limit_context(&preview_record.validated_order, market_snapshot)?;
    apply_live_rate_counters(
        audit_writer,
        &account_id,
        &live_policy,
        &mut live_limit_context,
    )
    .await?;
    let mut request = LiveSubmitRequest {
        order: preview_record.validated_order,
        approval,
        idempotency_key: idempotency_key.clone(),
        live_config,
        live_scope_granted: gates.live_scope,
        live_limit_context,
        kill_switch: audit_writer.live_kill_switch().await?,
        audit_available: true,
        migration_checklist: migration_checklist(gates.acknowledge_migration),
    };
    let mut idempotency_store = IdempotencyStore::default();
    let policy_registry = StaticPolicyRegistry::single(live_policy.clone());
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Live,
        operation: OrderIdempotencyOperation::Submit,
        account_id: request.order.account_id.clone(),
        broker_order_id: None,
    };
    audit_writer
        .insert_order_pending_with_approvals(
            &idempotency_key,
            &request_hash,
            Some(&recovery_context),
            std::slice::from_ref(&request.approval),
        )
        .await?;
    if let Err(error) = apply_live_rate_counters(
        audit_writer,
        &request.order.account_id,
        &live_policy,
        &mut request.live_limit_context,
    )
    .await
    {
        handle_pending_order_error(audit_writer, &idempotency_key, &request_hash, &error).await?;
        return Err(error);
    }
    let result = match submit_live_order(
        request,
        runtime.writer,
        &policy_registry,
        &mut idempotency_store,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            handle_pending_order_error(audit_writer, &idempotency_key, &request_hash, &error)
                .await?;
            return Err(error);
        }
    };
    let payload = serde_json::to_value(&result.lifecycle).map_err(|_| output_payload_error())?;
    audit_writer
        .complete_live_order_workflow(
            &idempotency_key,
            &request_hash,
            &payload,
            &result.lifecycle,
            std::slice::from_ref(&result.consumed_approval),
        )
        .await?;
    print_output(json, LIVE_SUBMIT_HUMAN_OUTPUT, &result.lifecycle)
}

/// Runs a live cancel command.
pub async fn cancel(
    runtime: LiveOrderCommandRuntime<'_>,
    account: &str,
    broker_order_id: &str,
    idempotency_key: &str,
    gates: LiveCommandGates,
    json: bool,
) -> Result<(), GatewayError> {
    validate_live_command_flags(gates)?;
    let audit_writer = runtime.audit_writer;
    let account_id = parse_account_id(account)?;
    let Some(broker_order_id) = BrokerOrderId::new(broker_order_id) else {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Broker order id is required",
            false,
            Some("Provide a broker order id".to_string()),
        ));
    };
    let idempotency_key = IdempotencyKey::new(idempotency_key)?;
    let request_hash = stable_request_hash(
        "cli.live.cancel",
        &LiveCancelCliFingerprint {
            account,
            broker_order_id: broker_order_id.as_str(),
            gates,
        },
    )?;
    if let Some(payload) = audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return print_output(json, "live cancel candidate replayed", &payload);
    }

    let request = LiveCancelRequest {
        account_id: account_id.clone(),
        broker_order_id,
        idempotency_key: idempotency_key.clone(),
        live_config: live_config_for_invocation(runtime.live_config, gates.enable_live),
        live_scope_granted: gates.live_scope,
        kill_switch: audit_writer.live_kill_switch().await?,
        audit_available: true,
        migration_checklist: migration_checklist(gates.acknowledge_migration),
    };
    let mut idempotency_store = IdempotencyStore::default();
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Live,
        operation: OrderIdempotencyOperation::Cancel,
        account_id: request.account_id.clone(),
        broker_order_id: Some(request.broker_order_id.clone()),
    };
    audit_writer
        .insert_order_pending_with_context(&idempotency_key, &request_hash, Some(&recovery_context))
        .await?;
    let result = match cancel_live_order(request, runtime.writer, &mut idempotency_store).await {
        Ok(result) => result,
        Err(error) => {
            handle_pending_order_error(audit_writer, &idempotency_key, &request_hash, &error)
                .await?;
            return Err(error);
        }
    };
    let payload = serde_json::to_value(&result.lifecycle).map_err(|_| output_payload_error())?;
    audit_writer
        .complete_live_order_workflow(
            &idempotency_key,
            &request_hash,
            &payload,
            &result.lifecycle,
            &[],
        )
        .await?;
    print_output(json, LIVE_CANCEL_HUMAN_OUTPUT, &result.lifecycle)
}

/// Live CLI gate flags.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct LiveCommandGates {
    /// Explicit live enablement.
    pub enable_live: bool,
    /// Simulated live scope.
    pub live_scope: bool,
    /// Simulated kill switch state.
    pub open_kill_switch: bool,
    /// Paper-to-live checklist acknowledgement.
    pub acknowledge_migration: bool,
}

fn validate_live_command_flags(gates: LiveCommandGates) -> Result<(), GatewayError> {
    if gates.open_kill_switch {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "--open-kill-switch is deprecated; it cannot override the durable operator gate",
            false,
            Some(
                "Run kill-switch open --reason before live commands and omit --open-kill-switch"
                    .to_string(),
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod legacy_gate_flag_tests {
    use super::*;
    #[test]
    fn obsolete_open_flag_is_refused_instead_of_silently_overriding_operator_state() {
        let mut flags = LiveCommandGates {
            enable_live: true,
            live_scope: true,
            open_kill_switch: true,
            acknowledge_migration: true,
        };
        assert_eq!(
            validate_live_command_flags(flags)
                .err()
                .map(|error| error.code),
            Some(ErrorCode::ConfigInvalid)
        );
        flags.open_kill_switch = false;
        assert!(validate_live_command_flags(flags).is_ok());
    }
}

/// Runtime dependencies for live order CLI commands.
#[derive(Clone, Copy)]
pub struct LiveOrderCommandRuntime<'a> {
    /// Durable audit and workflow state.
    pub audit_writer: &'a SqliteAuditWriter,
    /// Broker read backend.
    pub backend: &'a dyn IbkrBackend,
    /// Selected live writer.
    pub writer: &'a dyn LiveOrderWriter,
    /// Validated live trading configuration.
    pub live_config: &'a LiveTradingConfig,
    /// Operator-owned live limits selected from validated runtime config.
    pub live_policy: Option<&'a LiveLimitPolicy>,
}

fn live_config_for_invocation(
    config: &LiveTradingConfig,
    invocation_enabled: bool,
) -> LiveTradingConfig {
    let mut config = config.clone();
    config.enabled = config.enabled && invocation_enabled;
    config
}

#[cfg(test)]
pub(crate) fn kill_switch(open: bool) -> crate::internal::orders::KillSwitch {
    use crate::internal::orders::KillSwitch;
    if open {
        KillSwitch::open(LocalUserId::from_static("local-user"), "cli live smoke")
    } else {
        KillSwitch::closed(LocalUserId::from_static("local-user"), "closed by default")
    }
}

pub(crate) fn migration_checklist(acknowledged: bool) -> PaperToLiveMigrationChecklist {
    if acknowledged {
        PaperToLiveMigrationChecklist::acknowledged(LocalUserId::from_static("local-user"))
    } else {
        PaperToLiveMigrationChecklist {
            paper_trading_validated: false,
            approvals_reviewed: false,
            limits_reviewed: false,
            kill_switch_tested: false,
            incident_runbook_reviewed: false,
            acknowledged_by: None,
            acknowledged_at: None,
        }
    }
}

pub(crate) fn configured_live_limit_policy(
    config: &LiveTradingConfig,
    policy: Option<&LiveLimitPolicy>,
) -> Result<LiveLimitPolicy, GatewayError> {
    let policy = policy
        .filter(|policy| {
            policy.enabled && Some(policy.policy_id.as_str()) == config.risk_policy_id.as_deref()
        })
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "A matching enabled live_trading.limit_policy is required",
                false,
                Some(
                    "Configure explicit symbol, quantity, notional, frequency and session limits"
                        .to_string(),
                ),
            )
        })?;
    if policy.allowed_symbols.is_empty()
        || policy.allowed_asset_classes.is_empty()
        || policy
            .max_quantity
            .as_ref()
            .is_none_or(|limit| limit.value <= rust_decimal::Decimal::ZERO)
        || policy
            .max_notional
            .as_ref()
            .is_some_and(|limit| limit.amount <= rust_decimal::Decimal::ZERO)
        || policy
            .frequency_limit
            .is_none_or(|limit| limit.max_orders == 0 || limit.window_seconds == 0)
        || policy.session_limit.as_ref().is_none_or(|limit| {
            limit.max_orders_per_session == 0
                || limit
                    .max_session_notional
                    .as_ref()
                    .is_some_and(|money| money.amount <= rust_decimal::Decimal::ZERO)
        })
        || policy
            .max_quote_age_seconds
            .is_none_or(|seconds| seconds == 0)
        || policy.max_price_deviation_bps.is_none()
    {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Live policy requires positive bounded quantity, frequency, session and quote guards",
            false,
            None,
        ));
    }
    Ok(policy.clone())
}

pub(crate) fn live_limit_context(
    order: &ValidatedOrder,
    market_snapshot: MarketSnapshot,
) -> Result<LiveLimitContext, GatewayError> {
    live_limit_context_for_order(order, Some(market_snapshot))
}

#[cfg(test)]
mod tests {
    use super::{
        LIVE_CANCEL_HUMAN_OUTPUT, LIVE_SUBMIT_HUMAN_OUTPUT, configured_live_limit_policy,
        live_config_for_invocation,
    };
    use crate::internal::config::LiveTradingConfig;
    use crate::internal::domain::AccountId;

    #[test]
    fn live_human_outputs_describe_local_candidates_not_broker_execution() {
        assert_eq!(LIVE_SUBMIT_HUMAN_OUTPUT, "live order candidate recorded");
        assert_eq!(LIVE_CANCEL_HUMAN_OUTPUT, "live cancel candidate recorded");
        assert!(!LIVE_SUBMIT_HUMAN_OUTPUT.contains("submitted"));
        assert!(!LIVE_CANCEL_HUMAN_OUTPUT.contains("cancelled"));
    }

    #[test]
    fn live_cli_uses_runtime_allowlist_instead_of_target_account() {
        let config = LiveTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("U1111111")],
            risk_policy_id: Some("configured-policy".to_string()),
            paper_to_live_checklist_acknowledged: true,
            reconciler_interval_seconds: 5,
        };

        let effective = live_config_for_invocation(&config, true);

        assert_eq!(effective.allowed_accounts, config.allowed_accounts);
        assert!(
            !effective
                .allowed_accounts
                .contains(&AccountId::from_static("U2222222"))
        );
    }

    #[test]
    fn live_cli_policy_id_comes_from_runtime_config()
    -> Result<(), crate::internal::domain::GatewayError> {
        let config = LiveTradingConfig {
            enabled: true,
            allowed_accounts: vec![AccountId::from_static("U1111111")],
            risk_policy_id: Some("configured-policy".to_string()),
            paper_to_live_checklist_acknowledged: true,
            reconciler_interval_seconds: 5,
        };

        assert!(configured_live_limit_policy(&config, None).is_err());
        Ok(())
    }
}

#[derive(Serialize)]
struct LiveSubmitCliFingerprint<'a> {
    account: &'a str,
    approval_id: String,
    gates: LiveCommandGates,
}

#[derive(Serialize)]
struct LiveCancelCliFingerprint<'a> {
    account: &'a str,
    broker_order_id: &'a str,
    gates: LiveCommandGates,
}

fn missing_approval() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Live submit requires an existing approval record",
        false,
        Some("Run approvals create and pass its approval_id".to_string()),
    )
}

fn missing_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Live submit requires the approved preview to be present",
        false,
        Some("Create a fresh preview and approval before live submit".to_string()),
    )
}

fn output_payload_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Unable to serialize live lifecycle for idempotency",
        true,
        Some("Retry the live workflow".to_string()),
    )
}

#[cfg(test)]
mod configured_policy_tests {
    use crate::internal::{
        domain::{CurrencyCode, Money, Quantity},
        risk::{LiveFrequencyLimit, LiveLimitPolicy, LiveSessionLimit},
    };
    use rust_decimal::Decimal;

    fn sample_policy() -> LiveLimitPolicy {
        LiveLimitPolicy {
            policy_id: "operator-policy".to_string(),
            enabled: true,
            max_notional: Some(Money {
                amount: Decimal::new(500, 0),
                currency: CurrencyCode::new("EUR").unwrap_or_else(|| unreachable!()),
            }),
            max_quantity: Some(Quantity::new(Decimal::new(3, 0))),
            allowed_symbols: vec!["MSFT".to_string()],
            allowed_asset_classes: vec![crate::internal::domain::AssetClass::Stock],
            frequency_limit: Some(LiveFrequencyLimit {
                max_orders: 2,
                window_seconds: 60,
            }),
            session_limit: Some(LiveSessionLimit {
                max_orders_per_session: 3,
                max_session_notional: None,
            }),
            max_price_deviation_bps: Some(100),
            max_quote_age_seconds: Some(5),
        }
    }

    #[test]
    fn explicit_live_limits_are_preserved_and_must_match_the_policy_id()
    -> Result<(), crate::internal::domain::GatewayError> {
        let config = crate::internal::config::LiveTradingConfig {
            risk_policy_id: Some("operator-policy".to_string()),
            ..Default::default()
        };
        let policy = sample_policy();
        assert_eq!(
            super::configured_live_limit_policy(&config, Some(&policy))?,
            policy
        );
        let other = crate::internal::config::LiveTradingConfig {
            risk_policy_id: Some("different".to_string()),
            ..config
        };
        assert!(super::configured_live_limit_policy(&other, Some(&policy)).is_err());
        Ok(())
    }

    #[test]
    fn zero_or_missing_live_bounds_are_configuration_errors() {
        let config = crate::internal::config::LiveTradingConfig {
            risk_policy_id: Some("operator-policy".to_string()),
            ..Default::default()
        };
        let mut policy = sample_policy();
        policy.max_quantity = None;
        assert!(super::configured_live_limit_policy(&config, Some(&policy)).is_err());
        let mut policy = sample_policy();
        policy.max_quote_age_seconds = Some(0);
        assert!(super::configured_live_limit_policy(&config, Some(&policy)).is_err());
    }

    #[test]
    fn an_unknown_policy_id_never_synthesizes_a_trading_policy() {
        let config = crate::internal::config::LiveTradingConfig {
            risk_policy_id: Some("not-registered".to_string()),
            ..Default::default()
        };
        assert!(super::configured_live_limit_policy(&config, None).is_err());
    }
}
