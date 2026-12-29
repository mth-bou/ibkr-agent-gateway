//! CLI authorization and audit events for commands that use a gateway runtime.

use super::{arguments::*, dispatch, runtime::CliRuntime};
use crate::internal::audit::{AuditEvent, AuditEventType, AuditResultStatus};
use crate::internal::auth::{
    ACCOUNTS_READ, AUDIT_READ, HEALTH_READ, MARKETDATA_READ, ORDERS_LIVE_CANCEL,
    ORDERS_LIVE_MODIFY, ORDERS_LIVE_SUBMIT, ORDERS_PAPER_CANCEL, ORDERS_PAPER_SUBMIT,
    ORDERS_PREVIEW, ORDERS_READ, PORTFOLIO_READ, POSITIONS_READ,
};
use crate::internal::domain::{ErrorCode, GatewayError};

/// Uses the command-specific event type only for completed CLI operations.
#[must_use]
pub fn build_cli_audit_event(
    tool_name: impl Into<String>,
    scope: impl Into<String>,
    completed_type: AuditEventType,
    result_status: AuditResultStatus,
) -> AuditEvent {
    let mut event = AuditEvent::local_tool(tool_name, scope, result_status);
    if result_status == AuditResultStatus::Completed {
        event.event_type = completed_type;
    }
    event
}

/// Keep errors from scope checks and command execution inside one audit boundary.
pub(super) async fn run_guarded(cli: &Cli, runtime: &CliRuntime) -> Result<(), GatewayError> {
    let audit_metadata = command_audit_metadata(&cli.command);
    let result = if let Some(metadata) = audit_metadata
        && !runtime.scopes.contains(metadata.scope)
    {
        Err(GatewayError::new(
            ErrorCode::AuthMissingScope,
            format!("Missing required scope: {}", metadata.scope),
            false,
            Some("Enable the required local scope in config".to_string()),
        ))
    } else {
        dispatch::execute_command(cli, runtime).await
    };

    if let Some(metadata) = audit_metadata {
        let id = record_command_audit(runtime, &metadata, &result).await?;
        return result.map_err(|error| error.with_audit_event_id(id));
    }
    result
}

#[derive(Clone, Copy)]
struct CommandAuditMetadata<'a> {
    tool_name: &'static str,
    scope: &'static str,
    event_type: AuditEventType,
    account: Option<&'a str>,
}

fn command_audit_metadata(command: &Command) -> Option<CommandAuditMetadata<'_>> {
    match command {
        Command::Init(_) | Command::State { .. } | Command::CompatProbe { .. } => None,
        Command::KillSwitch { command } => Some(meta(
            "ibkr_kill_switch_control",
            match command {
                KillSwitchCommand::Status => HEALTH_READ,
                KillSwitchCommand::Open { .. } => ORDERS_LIVE_SUBMIT,
                KillSwitchCommand::Close { .. } => ORDERS_LIVE_CANCEL,
            },
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Doctor => Some(meta(
            "ibkr_doctor",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Health => Some(meta(
            "ibkr_health",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Backend { .. } => Some(meta(
            "ibkr_backend_status",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Session { .. } => Some(meta(
            "ibkr_session_requirements",
            HEALTH_READ,
            AuditEventType::BackendSessionChecked,
            None,
        )),
        Command::Accounts { .. } => Some(meta(
            "ibkr_accounts_list",
            ACCOUNTS_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Approvals {
            command:
                ApprovalsCommand::Create {
                    account,
                    live_submit,
                    live_modify,
                    live_bracket,
                    ..
                },
        } if *live_submit || *live_bracket || live_modify.is_some() => Some(meta(
            "ibkr_live_approval_create",
            if live_modify.is_some() {
                ORDERS_LIVE_MODIFY
            } else {
                ORDERS_LIVE_SUBMIT
            },
            AuditEventType::LiveApprovalRecorded,
            Some(account),
        )),
        Command::Approvals {
            command: ApprovalsCommand::Create { account, .. },
        } => Some(meta(
            "ibkr_approval_create",
            ORDERS_PAPER_SUBMIT,
            AuditEventType::PaperApprovalRecorded,
            Some(account),
        )),
        Command::Account {
            command: AccountCommand::Summary { account },
        } => Some(meta(
            "ibkr_account_summary",
            PORTFOLIO_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Portfolio {
            command: PortfolioCommand::Snapshot { account },
        } => Some(meta(
            "ibkr_portfolio_snapshot",
            PORTFOLIO_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Positions {
            command: PositionsCommand::List { account },
        } => Some(meta(
            "ibkr_positions_list",
            POSITIONS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Contracts { .. } => Some(meta(
            "ibkr_contracts",
            MARKETDATA_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Market { .. } => Some(meta(
            "ibkr_marketdata",
            MARKETDATA_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Orders {
            command: OrdersCommand::List { account },
        } => Some(meta(
            "ibkr_orders_list",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Orders {
            command:
                OrdersCommand::Status {
                    account,
                    broker_order_id: _,
                },
        } => Some(meta(
            "ibkr_order_status",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Orders {
            command: OrdersCommand::Preview(request),
        } => Some(meta(
            "ibkr_order_preview",
            ORDERS_PREVIEW,
            AuditEventType::OrderPreviewCreated,
            Some(&request.account),
        )),
        Command::Orders {
            command: OrdersCommand::Submit { account, .. },
        } => Some(meta(
            "ibkr_paper_order_submit",
            ORDERS_PAPER_SUBMIT,
            AuditEventType::PaperOrderSubmitted,
            account.as_deref(),
        )),
        Command::Orders {
            command: OrdersCommand::Cancel { account, .. },
        } => Some(meta(
            "ibkr_paper_order_cancel",
            ORDERS_PAPER_CANCEL,
            AuditEventType::PaperOrderCancelled,
            account.as_deref(),
        )),
        Command::Orders {
            command: OrdersCommand::LiveSubmit { account, .. },
        } => Some(meta(
            "ibkr_live_order_submit",
            ORDERS_LIVE_SUBMIT,
            AuditEventType::LiveOrderLifecycleChanged,
            Some(account),
        )),
        Command::Orders {
            command: OrdersCommand::LiveCancel { account, .. },
        } => Some(meta(
            "ibkr_live_order_cancel",
            ORDERS_LIVE_CANCEL,
            AuditEventType::LiveOrderLifecycleChanged,
            Some(account),
        )),
        Command::Orders { .. } => Some(meta(
            "ibkr_order_write_refusal",
            ORDERS_READ,
            AuditEventType::ToolRefused,
            None,
        )),
        Command::Executions {
            command: ExecutionsCommand::List { account, .. },
        } => Some(meta(
            "ibkr_executions_list",
            ORDERS_READ,
            AuditEventType::ToolCompleted,
            Some(account),
        )),
        Command::Audit { .. } => Some(meta(
            "ibkr_audit",
            AUDIT_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Mcp { .. } => Some(meta(
            "ibkr_mcp_serve",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
        Command::Sidecar { .. } => Some(meta(
            "ibkr_sidecar",
            HEALTH_READ,
            AuditEventType::ToolCompleted,
            None,
        )),
    }
}

const fn meta<'a>(
    tool_name: &'static str,
    scope: &'static str,
    event_type: AuditEventType,
    account: Option<&'a str>,
) -> CommandAuditMetadata<'a> {
    CommandAuditMetadata {
        tool_name,
        scope,
        event_type,
        account,
    }
}

async fn record_command_audit(
    runtime: &CliRuntime,
    metadata: &CommandAuditMetadata<'_>,
    result: &Result<(), GatewayError>,
) -> Result<crate::internal::domain::AuditEventId, GatewayError> {
    let error_code = result.as_ref().err().map(|error| error.code);
    let status = error_code.map_or(
        AuditResultStatus::Completed,
        AuditResultStatus::for_tool_error,
    );
    let mut event = build_cli_audit_event(
        metadata.tool_name,
        metadata.scope,
        metadata.event_type,
        status,
    );
    event.error_code = error_code;
    if let Some(account) = metadata.account
        && let Some(account_id) = crate::internal::domain::AccountId::new(account)
    {
        event.account_id_hash = Some(
            runtime
                .audit_hmac_key
                .compute_account_id_hash(account_id.as_str())?,
        );
    }
    let audit_event_id = event.event_id.clone();
    runtime.audit_writer.append(&event).await?;
    Ok(audit_event_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn audit_commands_require_audit_read_scope() {
        let command = Command::Audit {
            command: AuditCommand::Tail {
                recent_only: false,
                limit: 10,
                database_url: String::new(),
            },
        };
        let metadata = command_audit_metadata(&command);

        let Some(metadata) = metadata else {
            unreachable!("audit commands must be guarded by audit metadata");
        };
        assert_eq!(metadata.scope, AUDIT_READ);
    }

    #[test]
    fn live_approvals_use_matching_operator_scopes() -> Result<(), Box<dyn std::error::Error>> {
        let args = [
            "ibkr-agent",
            "approvals",
            "create",
            "--account",
            "U1234567",
            "--preview-id",
            "preview",
        ];
        for (extra, scope) in [
            (vec![], ORDERS_PAPER_SUBMIT),
            (vec!["--live-submit"], ORDERS_LIVE_SUBMIT),
            (vec!["--live-bracket"], ORDERS_LIVE_SUBMIT),
            (vec!["--live-modify", "123"], ORDERS_LIVE_MODIFY),
        ] {
            let cli = Cli::try_parse_from(args.into_iter().chain(extra))?;
            assert_eq!(
                command_audit_metadata(&cli.command).ok_or("scope")?.scope,
                scope
            );
        }
        assert!(
            Cli::try_parse_from(
                args.into_iter()
                    .chain(["--live-submit", "--live-modify", "123"])
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn operator_can_address_the_running_gate_through_durable_control_commands() {
        assert!(
            Cli::try_parse_from([
                "ibkr-agent",
                "kill-switch",
                "close",
                "--reason",
                "operator stop"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["ibkr-agent", "kill-switch", "status"]).is_ok());
    }
}
