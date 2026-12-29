//! Dispatch validated tools and convert their typed arguments and results.

#[cfg(all(test, feature = "unstable-internal-test-support"))]
mod tests;

use super::{
    ErrorCode, GatewayError, PAPER_ORDER_SIMULATE_TOOL, StdioToolRuntime, invalid_mcp_request,
    output_error, unavailable_mcp_tool,
};
use crate::cli::commands::{account::parse_account_id, market::parse_contract_id, portfolio};
use crate::internal::audit::AuditTailRequest;
use crate::internal::domain::{HistoricalBarsRequest, OrdersHistoryRequest, ReadOnlyOrderStatus};
use serde_json::{Value, json};
use time::OffsetDateTime;

pub(super) async fn execute_tool(
    runtime: &StdioToolRuntime<'_>,
    name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match name {
        "ibkr_health" => Ok(json!({ "gateway": "ok", "read_only": true })),
        "ibkr_backend_status" | "ibkr_session_requirements" => Ok(serde_json::to_value(
            runtime.backend.session_status().await?,
        )
        .map_err(output_error)?),
        "ibkr_session_renew" => {
            Ok(serde_json::to_value(runtime.backend.keepalive().await?).map_err(output_error)?)
        }
        "ibkr_kill_switch_status" => Ok(serde_json::to_value(
            runtime.audit_writer.live_kill_switch().await?,
        )
        .map_err(output_error)?),
        "ibkr_accounts_list" => {
            Ok(serde_json::to_value(runtime.backend.list_accounts().await?)
                .map_err(output_error)?)
        }
        "ibkr_account_metadata" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.account_metadata(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_account_summary" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(runtime.backend.account_summary(&account).await?)
        }
        "ibkr_pnl_daily" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_daily(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_pnl_realtime" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_realtime(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_positions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.positions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_portfolio_snapshot" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            portfolio::scoped_snapshot(runtime.backend, &account, runtime.scopes).await
        }
        "ibkr_contracts_search" => Ok(serde_json::to_value(
            runtime
                .backend
                .search_contracts(arg_string(args, "query")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_contract_resolve" => Ok(serde_json::to_value(
            runtime
                .backend
                .resolve_contract(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_snapshot" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_snapshot(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_historical_bars" => {
            let request = HistoricalBarsRequest {
                contract_id: parse_contract_id(arg_string(args, "contract_id")?)?,
                duration: arg_string(args, "duration")?.to_string(),
                bar_size: arg_string(args, "bar_size")?.to_string(),
                outside_regular_trading_hours: false,
            };
            Ok(
                serde_json::to_value(runtime.backend.historical_bars(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_options_chain" => Ok(serde_json::to_value(
            runtime
                .backend
                .options_chain(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_option_greeks" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.option_greeks(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_market_depth" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_depth(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_scanner_run" => Ok(serde_json::to_value(
            runtime
                .backend
                .scanner_run(arg_string(args, "scanner_code")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_list" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_list(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_article" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_article(arg_string(args, "article_id")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_fundamentals_get" => Ok(serde_json::to_value(
            runtime
                .backend
                .fundamentals_get(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_session" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_session(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_holidays" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_holidays(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_currency_rate" => Ok(serde_json::to_value(
            runtime
                .backend
                .currency_rate(arg_string(args, "base")?, arg_string(args, "quote")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_transfer_history" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.transfer_history(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.orders(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_history" => {
            let request = parse_orders_history_request(args)?;
            Ok(
                serde_json::to_value(runtime.backend.orders_history(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_order_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(serde_json::to_value(
                runtime
                    .backend
                    .order_status(&account, arg_string(args, "broker_order_id")?)
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_executions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.executions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_limits_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            let policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let counts = runtime
                .audit_writer
                .session_counts(
                    &account,
                    policy
                        .frequency_limit
                        .map(|frequency| frequency.window_seconds),
                    policy
                        .session_limit
                        .as_ref()
                        .and_then(|limit| limit.max_session_notional.as_ref())
                        .map(|notional| &notional.currency),
                    policy
                        .session_limit
                        .as_ref()
                        .is_some_and(|s| s.reset_daily_utc),
                )
                .await?;
            Ok(
                serde_json::to_value(build_limits_status(account, &policy, counts)?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_audit_tail" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .tail_verified(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_audit_export" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .export_jsonl(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        PAPER_ORDER_SIMULATE_TOOL if runtime.enable_paper_simulation => {
            crate::internal::mcp::order_workflows::handle_paper_simulation(
                runtime.audit_writer,
                runtime.paper_trading_config,
                runtime.scopes,
                args,
            )
            .await
        }
        "ibkr_approvals_create" => {
            crate::internal::mcp::enforce_scope(
                runtime.scopes,
                crate::internal::auth::APPROVALS_CREATE,
            )?;
            let account_id = parse_account_id(arg_string(args, "account_id")?)?;
            let preview_id =
                crate::internal::domain::OrderPreviewId::parse(arg_string(args, "preview_id")?)?;
            let ttl_seconds = args
                .get("ttl_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(300);
            let preview_record = runtime
                .audit_writer
                .load_order_preview(&preview_id)
                .await?
                .ok_or_else(missing_mcp_approval_preview)?;
            if preview_record.validated_order.account_id != account_id {
                return Err(GatewayError::new(
                    ErrorCode::ApprovalPreviewMismatch,
                    "Approval account does not match the preview account",
                    false,
                    Some("Create the approval for the account used by the preview".to_string()),
                ));
            }
            preview_record.require_mode(crate::internal::domain::AccountMode::Paper)?;
            if preview_record.preview.expires_at <= OffsetDateTime::now_utc() {
                return Err(GatewayError::new(
                    ErrorCode::PaperApprovalRequired,
                    "Cannot approve an expired order preview",
                    false,
                    Some("Create a fresh preview before approval".to_string()),
                ));
            }
            let mut service = crate::internal::approval::ApprovalService::default();
            let approval = service.create_approval(
                preview_id,
                account_id,
                runtime.user_id.clone(),
                ttl_seconds,
            );
            runtime.audit_writer.append_approval(&approval).await?;
            serde_json::to_value(approval).map_err(output_error)
        }
        "ibkr_order_preview"
        | "ibkr_bracket_order_preview"
        | "ibkr_paper_order_submit"
        | "ibkr_paper_order_cancel"
        | "ibkr_paper_order_modify"
        | "ibkr_paper_bracket_order_submit" => {
            if name == "ibkr_paper_bracket_order_submit" {
                if !runtime.simulate_paper_groups {
                    return Err(GatewayError::new(
                        ErrorCode::BrokerCapabilityUnavailable,
                        "Selected paper writer has no broker-linked bracket capability",
                        false,
                        None,
                    ));
                }
                let account = parse_account_id(arg_string(args, "account_id")?)?;
                if !runtime.paper_trading_config.enabled
                    || !runtime
                        .paper_trading_config
                        .allowed_accounts
                        .contains(&account)
                {
                    return Err(GatewayError::new(
                        ErrorCode::PaperTradingDisabled,
                        "Paper account is not enabled in operator configuration",
                        false,
                        None,
                    ));
                }
            }
            if name == "ibkr_bracket_order_preview" || name == "ibkr_paper_bracket_order_submit" {
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: crate::internal::risk::LiveLimitPolicy::default(),
                    live_group_writer: &crate::internal::orders::LocalCandidateLiveGroupWriter,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let context = crate::internal::mcp::order_workflows::McpOrderWorkflowContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
            };
            let paper = crate::internal::mcp::order_workflows::McpPaperOrderRuntime {
                config: runtime.paper_trading_config,
                writer: runtime.paper_writer,
            };
            crate::internal::mcp::order_workflows::handle_order_workflow_tool_with_runtime(
                &context,
                &paper,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        "ibkr_live_order_submit"
        | "ibkr_live_order_cancel"
        | "ibkr_live_order_modify"
        | "ibkr_live_bracket_order_submit" => {
            if name == "ibkr_live_bracket_order_submit" {
                let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                    runtime.live_config,
                    runtime.live_limit_policy,
                )?;
                let live_group_writer =
                    crate::internal::orders::SequentialLiveOrderGroupWriter::new(
                        runtime.live_writer,
                    );
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: live_policy,
                    live_group_writer: &live_group_writer,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let policy_registry = crate::internal::risk::StaticPolicyRegistry::single(live_policy);
            let context = crate::internal::mcp::live_orders::McpLiveOrderContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
                writer: runtime.live_writer,
                policy_registry: &policy_registry,
                live_config: runtime.live_config.clone(),
                kill_switch: runtime.audit_writer.live_kill_switch().await?,
                migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                    runtime.live_config.paper_to_live_checklist_acknowledged,
                ),
            };
            crate::internal::mcp::live_orders::handle_live_order_tool(
                &context,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        _ => {
            let report = crate::internal::mcp::insights::find(name)
                .ok_or_else(|| unavailable_mcp_tool(name))?;
            report
                .execute(runtime.backend, runtime.audit_writer, runtime.scopes, args)
                .await
        }
    }
}

fn arg_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid_mcp_request(&format!("Missing MCP argument: {key}")))
}

fn parse_orders_history_request(args: &Value) -> Result<OrdersHistoryRequest, GatewayError> {
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(100)
        .clamp(
            OrdersHistoryRequest::MIN_LIMIT,
            OrdersHistoryRequest::MAX_LIMIT,
        );
    Ok(OrdersHistoryRequest {
        account_id,
        from: parse_optional_rfc3339(args, "from")?,
        to: parse_optional_rfc3339(args, "to")?,
        status: parse_optional_order_status(args)?,
        limit,
    })
}

fn parse_optional_rfc3339(
    args: &Value,
    key: &str,
) -> Result<Option<time::OffsetDateTime>, GatewayError> {
    let Some(value) = args.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(Some)
        .map_err(|_| invalid_mcp_request(&format!("{key} must be an RFC3339 timestamp")))
}

fn parse_optional_order_status(args: &Value) -> Result<Option<ReadOnlyOrderStatus>, GatewayError> {
    let Some(value) = args.get("status").and_then(Value::as_str) else {
        return Ok(None);
    };
    let status = match value {
        "open" => ReadOnlyOrderStatus::Open,
        "filled" => ReadOnlyOrderStatus::Filled,
        "cancelled" | "canceled" => ReadOnlyOrderStatus::Cancelled,
        "unknown" => ReadOnlyOrderStatus::Unknown,
        _ => {
            return Err(invalid_mcp_request(
                "status must be open, filled, cancelled, or unknown",
            ));
        }
    };
    Ok(Some(status))
}

fn build_limits_status(
    account_id: crate::internal::domain::AccountId,
    policy: &crate::internal::risk::LiveLimitPolicy,
    counts: crate::internal::audit::LiveRateCounts,
) -> Result<crate::internal::risk::LimitsStatus, GatewayError> {
    let remaining_window_orders = policy
        .frequency_limit
        .map(|limit| limit.max_orders.saturating_sub(counts.submitted_in_window));
    let remaining_session_orders = policy.session_limit.as_ref().map(|limit| {
        limit
            .max_orders_per_session
            .saturating_sub(counts.submitted_in_session)
    });
    let remaining_session_notional = match (
        policy
            .session_limit
            .as_ref()
            .and_then(|limit| limit.max_session_notional.as_ref()),
        counts.session_notional.as_ref(),
    ) {
        (Some(max), Some(used)) if max.currency == used.currency => {
            Some(crate::internal::domain::Money {
                amount: (max.amount - used.amount).max(rust_decimal::Decimal::ZERO),
                currency: max.currency.clone(),
            })
        }
        (Some(max), None) => Some(max.clone()),
        _ => None,
    };
    Ok(crate::internal::risk::LimitsStatus {
        account_id,
        policy_id: policy.policy_id.clone(),
        submitted_in_window: counts.submitted_in_window,
        submitted_in_session: counts.submitted_in_session,
        session_notional: counts.session_notional,
        remaining_window_orders,
        remaining_session_orders,
        remaining_session_notional,
        timestamp: time::OffsetDateTime::now_utc(),
    })
}

fn missing_mcp_approval_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "MCP approval creation requires an existing order preview",
        false,
        Some("Call ibkr_order_preview and pass its preview_id".to_string()),
    )
}
