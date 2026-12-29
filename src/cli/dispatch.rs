//! Route authorized commands to the gateway and the selected order writers.

use super::{
    arguments::*,
    commands, doctor,
    runtime::{self, CliRuntime},
};
use crate::internal::{
    auth::{ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW},
    domain::{ErrorCode, GatewayError},
    orders::{LiveOrderWriter, PaperOrderWriter},
};

pub(super) async fn execute_command(cli: &Cli, runtime: &CliRuntime) -> Result<(), GatewayError> {
    // MCP performs recovery only when starting a server, after checking transport flags.
    if !matches!(
        cli.command,
        Command::KillSwitch { .. }
            | Command::Doctor
            | Command::Mcp { .. }
            | Command::Sidecar { .. }
            | Command::Audit {
                command: AuditCommand::Tail {
                    recent_only: true,
                    ..
                }
            }
    ) {
        runtime::recover_orders(&runtime.audit_writer, runtime.backend.as_ref()).await?;
    }
    match &cli.command {
        Command::Init(_) | Command::State { .. } | Command::CompatProbe { .. } => {
            Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Standalone commands must run before broker startup",
                false,
                None,
            ))
        }
        Command::Doctor => doctor::run(runtime, cli.json).await,
        Command::Health => commands::health::run(cli.json),
        Command::KillSwitch { command } => {
            commands::kill_switch::run(
                &runtime.audit_writer,
                command,
                runtime.live_trading_config.enabled,
                cli.json,
            )
            .await
        }
        Command::Backend {
            command: BackendCommand::Status,
        } => commands::backend::status(runtime.backend.as_ref(), cli.json).await,
        Command::Session {
            command: SessionCommand::Requirements,
        } => commands::backend::requirements(runtime.backend.as_ref(), cli.json).await,
        Command::Accounts {
            command: AccountsCommand::List,
        } => commands::accounts::list(runtime.backend.as_ref(), cli.json).await,
        Command::Approvals {
            command:
                ApprovalsCommand::Create {
                    account,
                    preview_id,
                    ttl_seconds,
                    live_submit,
                    live_modify,
                    live_bracket,
                },
        } => {
            use crate::internal::approval::ApprovalPurpose;
            let purpose = if let Some(id) = live_modify {
                ApprovalPurpose::LiveModify(
                    crate::internal::domain::BrokerOrderId::new(id.clone()).ok_or_else(|| {
                        GatewayError::new(
                            ErrorCode::OrderValidationFailed,
                            "Invalid broker order ID",
                            false,
                            None,
                        )
                    })?,
                )
            } else if *live_submit {
                ApprovalPurpose::LiveSubmit
            } else if *live_bracket {
                ApprovalPurpose::LiveBracket
            } else {
                ApprovalPurpose::Paper
            };
            if purpose != ApprovalPurpose::Paper
                && (!runtime.live_trading_config.enabled
                    || !runtime
                        .live_trading_config
                        .allowed_accounts
                        .iter()
                        .any(|a| a.as_str() == account))
            {
                return Err(GatewayError::new(
                    ErrorCode::LiveTradingDisabled,
                    "Live approval requires an enabled allowlisted account",
                    false,
                    None,
                ));
            }
            commands::approvals::create_for(
                &runtime.audit_writer,
                account,
                preview_id,
                *ttl_seconds,
                purpose,
                cli.json,
            )
            .await
        }
        Command::Account {
            command: AccountCommand::Summary { account },
        } => commands::account::summary(runtime.backend.as_ref(), account, cli.json).await,
        Command::Portfolio {
            command: PortfolioCommand::Snapshot { account },
        } => {
            commands::portfolio::snapshot(
                runtime.backend.as_ref(),
                account,
                &runtime.scopes,
                cli.json,
            )
            .await
        }
        Command::Positions {
            command: PositionsCommand::List { account },
        } => commands::positions::list(runtime.backend.as_ref(), account, cli.json).await,
        Command::Contracts {
            command:
                ContractsCommand::Search {
                    query,
                    asset_class,
                    currency,
                    exchange,
                },
        } => {
            commands::contracts::search(
                runtime.backend.as_ref(),
                query,
                commands::contracts::ContractFilters {
                    asset_class: *asset_class,
                    currency: currency.as_ref(),
                    exchange: exchange.as_deref(),
                },
                cli.json,
            )
            .await
        }
        Command::Contracts {
            command:
                ContractsCommand::Resolve {
                    query,
                    asset_class,
                    currency,
                    exchange,
                },
        } => {
            commands::contracts::resolve(
                runtime.backend.as_ref(),
                query,
                commands::contracts::ContractFilters {
                    asset_class: *asset_class,
                    currency: currency.as_ref(),
                    exchange: exchange.as_deref(),
                },
                cli.json,
            )
            .await
        }
        Command::Market {
            command: MarketCommand::Snapshot { contract_id },
        } => commands::market::snapshot(runtime.backend.as_ref(), contract_id, cli.json).await,
        Command::Market {
            command:
                MarketCommand::Bars {
                    contract_id,
                    duration,
                    bar_size,
                },
        } => {
            commands::market::bars(
                runtime.backend.as_ref(),
                contract_id,
                duration,
                bar_size,
                cli.json,
            )
            .await
        }
        Command::Orders { command } => execute_orders(command, runtime, cli.json).await,
        Command::Executions {
            command: ExecutionsCommand::List { account, from },
        } => {
            commands::orders::executions_from(
                runtime.backend.as_ref(),
                account,
                from.as_deref(),
                cli.json,
            )
            .await
        }
        Command::Audit {
            command:
                AuditCommand::Tail {
                    limit,
                    database_url,
                    recent_only,
                },
        } => {
            if *recent_only {
                commands::audit::tail_recent(&runtime.audit_writer, *limit, cli.json).await
            } else {
                commands::audit::tail(&runtime.audit_writer, database_url, *limit, cli.json).await
            }
        }
        Command::Audit {
            command:
                AuditCommand::Export {
                    limit,
                    database_url,
                },
        } => commands::audit::export(&runtime.audit_writer, database_url, *limit, cli.json).await,
        Command::Audit {
            command:
                AuditCommand::Verify {
                    database_url,
                    hmac_secret_env,
                },
        } => {
            commands::audit::verify(
                &runtime.audit_writer,
                database_url,
                hmac_secret_env,
                cli.json,
            )
            .await
        }
        Command::Mcp {
            command:
                McpCommand::Serve {
                    transport,
                    describe,
                    enable_remote_mcp,
                    enable_paper_simulation,
                    bind,
                    live_broker,
                    paper_broker,
                    open_live_kill_switch,
                },
        } => {
            let live_broker = runtime.writer_choice(*live_broker);
            let paper_broker = runtime.writer_choice(*paper_broker);
            if *enable_paper_simulation
                && (cli.config.is_none()
                    || runtime.backend_kind != crate::internal::domain::BrokerBackendKind::Fake
                    || transport != "stdio"
                    || *enable_remote_mcp
                    || paper_broker != PaperBrokerChoice::LocalCandidate
                    || live_broker != LiveBrokerChoice::LocalCandidate
                    || !runtime.paper_trading_config.enabled
                    || !runtime.scopes.contains(ORDERS_PREVIEW)
                    || !runtime.scopes.contains(ORDERS_PAPER_SUBMIT))
            {
                return Err(GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "Paper simulation requires an explicit fake stdio profile and local candidate writers",
                    false,
                    Some("Use the profile generated by init --profile paper --backend fake".into()),
                ));
            }
            let live_writer = runtime.live_order_writer(live_broker)?;
            let paper_writer = runtime.paper_order_writer(paper_broker)?;
            commands::mcp::serve(
                runtime.backend.as_ref(),
                &runtime.audit_writer,
                &runtime.scopes,
                &runtime.live_trading_config,
                live_writer.as_ref(),
                commands::mcp::McpServeOptions {
                    transport,
                    describe: *describe,
                    enable_remote_mcp: *enable_remote_mcp,
                    enable_paper_simulation: *enable_paper_simulation,
                    bind,
                    remote_mcp_config: &runtime.remote_mcp_config,
                    json: cli.json,
                    live_reconciler_interval_seconds: runtime.live_reconciler_interval_seconds,
                    open_live_kill_switch: *open_live_kill_switch,
                    live_limit_policy: runtime.live_limit_policy.as_ref(),
                    paper_writer: paper_writer.as_ref(),
                    paper_trading_config: &runtime.paper_trading_config,
                    simulate_paper_groups: paper_broker == PaperBrokerChoice::LocalCandidate,
                },
            )
            .await
        }
        Command::Sidecar { command } => simulate_sidecar(command, cli.json),
    }
}

async fn execute_orders(
    command: &OrdersCommand,
    runtime: &CliRuntime,
    json: bool,
) -> Result<(), GatewayError> {
    match command {
        OrdersCommand::List { account } => {
            commands::orders::list(runtime.backend.as_ref(), account, json).await
        }
        OrdersCommand::Status {
            account,
            broker_order_id,
        } => {
            commands::orders::status(runtime.backend.as_ref(), account, broker_order_id, json).await
        }
        OrdersCommand::Preview(request) => {
            commands::orders_preview::preview(
                &runtime.audit_writer,
                runtime.backend.as_ref(),
                request,
                json,
            )
            .await
        }
        OrdersCommand::Submit {
            account,
            approval_id,
            idempotency_key,
            enable_paper,
            paper_broker,
        } => match (
            account.as_deref(),
            approval_id.as_deref(),
            idempotency_key.as_deref(),
        ) {
            (Some(account), Some(approval_id), Some(idempotency_key)) => {
                let writer = runtime.paper_order_writer(runtime.writer_choice(*paper_broker))?;
                commands::orders_paper::submit_with_runtime(
                    paper_order_runtime(runtime, writer.as_ref()),
                    account,
                    approval_id,
                    idempotency_key,
                    *enable_paper,
                    json,
                )
                .await
            }
            (_, None, _) => Err(GatewayError::new(
                ErrorCode::PaperApprovalRequired,
                "Paper submit requires an approval id",
                false,
                Some("Run `ibkr-agent approvals create` and pass --approval-id".to_string()),
            )),
            _ => commands::orders::refuse_write("submit"),
        },
        OrdersCommand::Cancel {
            account,
            broker_order_id,
            idempotency_key,
            enable_paper,
            paper_broker,
        } => match (
            account.as_deref(),
            broker_order_id.as_deref(),
            idempotency_key.as_deref(),
        ) {
            (Some(account), Some(broker_order_id), Some(idempotency_key)) => {
                let writer = runtime.paper_order_writer(runtime.writer_choice(*paper_broker))?;
                commands::orders_paper::cancel_with_runtime(
                    paper_order_runtime(runtime, writer.as_ref()),
                    account,
                    broker_order_id,
                    idempotency_key,
                    *enable_paper,
                    json,
                )
                .await
            }
            _ => commands::orders::refuse_write("cancel"),
        },
        OrdersCommand::LiveSubmit {
            account,
            approval_id,
            idempotency_key,
            enable_live,
            live_scope,
            open_kill_switch,
            acknowledge_paper_to_live,
            live_broker,
        } => {
            let writer = runtime.live_order_writer(runtime.writer_choice(*live_broker))?;
            commands::orders_live::submit(
                live_order_runtime(runtime, writer.as_ref()),
                account,
                approval_id,
                idempotency_key,
                commands::orders_live::LiveCommandGates {
                    enable_live: *enable_live,
                    live_scope: *live_scope,
                    open_kill_switch: *open_kill_switch,
                    acknowledge_migration: *acknowledge_paper_to_live,
                },
                json,
            )
            .await
        }
        OrdersCommand::LiveCancel {
            account,
            broker_order_id,
            idempotency_key,
            enable_live,
            live_scope,
            open_kill_switch,
            acknowledge_paper_to_live,
            live_broker,
        } => {
            let writer = runtime.live_order_writer(runtime.writer_choice(*live_broker))?;
            commands::orders_live::cancel(
                live_order_runtime(runtime, writer.as_ref()),
                account,
                broker_order_id,
                idempotency_key,
                commands::orders_live::LiveCommandGates {
                    enable_live: *enable_live,
                    live_scope: *live_scope,
                    open_kill_switch: *open_kill_switch,
                    acknowledge_migration: *acknowledge_paper_to_live,
                },
                json,
            )
            .await
        }
        OrdersCommand::Modify => commands::orders::refuse_write("modify"),
        OrdersCommand::Approve => commands::orders::refuse_write("approve"),
    }
}

fn live_order_runtime<'a>(
    runtime: &'a CliRuntime,
    writer: &'a dyn LiveOrderWriter,
) -> commands::orders_live::LiveOrderCommandRuntime<'a> {
    commands::orders_live::LiveOrderCommandRuntime {
        audit_writer: &runtime.audit_writer,
        backend: runtime.backend.as_ref(),
        writer,
        live_config: &runtime.live_trading_config,
        live_policy: runtime.live_limit_policy.as_ref(),
    }
}

fn paper_order_runtime<'a>(
    runtime: &'a CliRuntime,
    writer: &'a dyn PaperOrderWriter,
) -> commands::orders_paper::PaperOrderCommandRuntime<'a> {
    commands::orders_paper::PaperOrderCommandRuntime {
        audit_writer: &runtime.audit_writer,
        writer,
        config: &runtime.paper_trading_config,
    }
}

fn simulate_sidecar(command: &SidecarCommand, json: bool) -> Result<(), GatewayError> {
    match command {
        SidecarCommand::Serve { .. }
        | SidecarCommand::Run { .. }
        | SidecarCommand::Revoke { .. } => {
            Err(crate::internal::sidecar::network::config::configuration_error())
        }
        SidecarCommand::Identity {
            command:
                SidecarIdentityCommand::Create {
                    display_name,
                    public_key,
                },
        } => commands::sidecar::identity_create(display_name.clone(), public_key, json),
        SidecarCommand::Pairing {
            command:
                SidecarPairingCommand::Create {
                    remote_instance_id,
                    sidecar_id,
                    user_id,
                    ttl_seconds,
                },
        } => commands::sidecar::pairing_create(
            remote_instance_id,
            sidecar_id,
            user_id,
            *ttl_seconds,
            json,
        ),
        SidecarCommand::Pairing {
            command: SidecarPairingCommand::Revoke { pairing_id },
        } => commands::sidecar::pairing_revoke(pairing_id, json),
        SidecarCommand::Session {
            command:
                SidecarSessionCommand::Create {
                    remote_instance_id,
                    sidecar_id,
                    ttl_seconds,
                },
        } => commands::sidecar::session_create(remote_instance_id, sidecar_id, *ttl_seconds, json),
        SidecarCommand::Relay {
            command:
                SidecarRelayCommand::Accept {
                    remote_instance_id,
                    sidecar_id,
                    ttl_seconds,
                    tool_name,
                    scope,
                    payload_json,
                },
        } => commands::sidecar::relay_accept(
            remote_instance_id,
            sidecar_id,
            *ttl_seconds,
            tool_name,
            scope,
            payload_json,
            json,
        ),
    }
}
