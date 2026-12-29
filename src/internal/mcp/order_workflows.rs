//! MCP handlers for explicit preview and paper order tools.

use super::tools::{
    order_preview::ORDER_PREVIEW_TOOL,
    orders_paper::{PAPER_ORDER_CANCEL_TOOL, PAPER_ORDER_MODIFY_TOOL, PAPER_ORDER_SUBMIT_TOOL},
};
use crate::cli::commands::account::parse_account_id;
use crate::internal::{
    approval::{ApprovalId, ApprovalService},
    audit::{
        OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
        SqliteAuditWriter,
    },
    auth::{
        ORDERS_PAPER_CANCEL, ORDERS_PAPER_MODIFY, ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet,
    },
    backend::IbkrBackend,
    config::{OrderPreviewConfig, PaperTradingConfig},
    domain::{
        AccountMode, AssetClass, BrokerOrderId, CurrencyCode, ErrorCode, GatewayError, LocalUserId,
        Money, OrderContractInput, OrderIntent, OrderIntentId, OrderPreviewId, OrderSide,
        PreviewOrderType, Quantity, TimeInForce,
    },
    mcp::enforce_scope,
    orders::{
        IdempotencyKey, IdempotencyStore, LocalCandidatePaperWriter, OrderModifyFields,
        PaperCancelRequest, PaperModifyRequest, PaperOrderWriter, PaperSubmitRequest,
        build_validated_order, cancel_paper_order, create_order_preview,
        handle_pending_order_error, modify_paper_order, stable_request_hash, submit_paper_order,
    },
    risk::{RiskDecision, RiskPolicy, validate_order_intent},
};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use std::str::FromStr;
use time::OffsetDateTime;

#[cfg(test)]
mod simulation_tests;

/// Server-owned dependencies for preview and paper MCP order handlers.
pub struct McpOrderWorkflowContext<'a> {
    /// Broker read backend used for contract resolution.
    pub backend: &'a dyn IbkrBackend,
    /// Durable audit and workflow state.
    pub audit_writer: &'a SqliteAuditWriter,
}

/// Server-owned paper execution capability and deployment policy.
pub struct McpPaperOrderRuntime<'a> {
    /// Enabled account allowlist loaded from configuration, never request arguments.
    pub config: &'a PaperTradingConfig,
    /// Explicitly selected broker or simulation writer.
    pub writer: &'a dyn PaperOrderWriter,
}

/// Dispatches paper tools through the selected writer and deployment policy.
pub async fn handle_order_workflow_tool_with_runtime(
    context: &McpOrderWorkflowContext<'_>,
    paper: &McpPaperOrderRuntime<'_>,
    scopes: &ScopeSet,
    tool_name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match tool_name {
        ORDER_PREVIEW_TOOL => handle_order_preview(context, scopes, args).await,
        PAPER_ORDER_SUBMIT_TOOL => {
            handle_paper_submit_with_runtime(context, paper, scopes, args).await
        }
        PAPER_ORDER_CANCEL_TOOL => {
            handle_paper_cancel_with_runtime(context, paper, scopes, args).await
        }
        PAPER_ORDER_MODIFY_TOOL => {
            handle_paper_modify_with_runtime(context, paper, scopes, args).await
        }
        _ => Err(GatewayError::new(
            ErrorCode::ReadonlyWriteForbidden,
            "Unknown preview or paper tool",
            false,
            None,
        )),
    }
}

/// Compatibility dispatcher for offline local-candidate simulations.
pub async fn handle_order_workflow_tool(
    context: &McpOrderWorkflowContext<'_>,
    scopes: &ScopeSet,
    tool_name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match tool_name {
        ORDER_PREVIEW_TOOL => handle_order_preview(context, scopes, args).await,
        PAPER_ORDER_SUBMIT_TOOL => handle_paper_submit(context, scopes, args).await,
        PAPER_ORDER_CANCEL_TOOL => handle_paper_cancel(context, scopes, args).await,
        PAPER_ORDER_MODIFY_TOOL => handle_paper_modify(context, scopes, args).await,
        _ => Err(GatewayError::new(
            ErrorCode::ReadonlyWriteForbidden,
            format!("MCP tool {tool_name} is not a preview or paper order tool"),
            false,
            Some("Use a registered preview or paper MCP tool".to_string()),
        )),
    }
}

/// Handles `ibkr_order_preview`.
pub async fn handle_order_preview(
    context: &McpOrderWorkflowContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PREVIEW)?;
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let symbol = arg_string(args, "symbol")?;
    let side = parse_side(arg_string(args, "side")?)?;
    let quantity = parse_decimal(arg_string(args, "quantity")?, "quantity")?;
    let order_type = parse_order_type(arg_string(args, "order_type")?)?;
    ensure_literal(args, "time_in_force", "day")?;
    let currency = parse_currency(
        args.get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD"),
    )?;
    let limit_price = parse_optional_money(args, "limit_price", "limit price", &currency)?;
    let stop_price = parse_optional_money(args, "stop_price", "stop price", &currency)?;
    let trailing_amount =
        parse_optional_money(args, "trailing_amount", "trailing amount", &currency)?;
    let trailing_percent = parse_optional_decimal(args, "trailing_percent", "trailing percent")?;

    let config = OrderPreviewConfig {
        enabled: true,
        ..OrderPreviewConfig::default()
    };
    let intent = OrderIntent {
        intent_id: OrderIntentId::new(),
        account_id,
        account_mode: AccountMode::Paper,
        contract: OrderContractInput::Query {
            symbol: symbol.to_string(),
            asset_class: AssetClass::Stock,
            currency: currency.clone(),
            exchange: Some("SMART".to_string()),
        },
        side,
        quantity: Quantity::new(quantity),
        order_type,
        limit_price,
        stop_price,
        trailing_amount,
        trailing_percent,
        time_in_force: TimeInForce::Day,
        rationale: None,
        created_by: LocalUserId::from_static("mcp-local-user"),
        created_at: OffsetDateTime::now_utc(),
    };

    let policy = RiskPolicy {
        enabled: true,
        ..RiskPolicy::default()
    };
    let decision = validate_order_intent(&intent, &policy)?;
    let RiskDecision::Allow { warnings } = decision else {
        return Err(GatewayError::new(
            ErrorCode::OrderPolicyRefused,
            "Order preview was refused by deterministic risk policy",
            false,
            Some("Inspect risk refusal details".to_string()),
        ));
    };

    let contract = context.backend.resolve_contract(symbol).await?;
    let validated = build_validated_order(
        &intent,
        &contract,
        warnings
            .into_iter()
            .map(|warning| warning.message)
            .collect(),
        config.preview_expiration_seconds,
    )?;
    let preview = create_order_preview(
        &validated,
        crate::internal::domain::AuditEventId::new(),
        None,
        None,
    )?;
    context
        .audit_writer
        .append_order_preview(&preview, &validated)
        .await?;
    serde_json::to_value(preview).map_err(output_error)
}

/// Simulates an existing preview for the opt-in local demo. There is no
/// broker capability here, and no approval or order is persisted.
pub(crate) async fn handle_paper_simulation(
    audit_writer: &SqliteAuditWriter,
    config: &PaperTradingConfig,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PREVIEW)?;
    enforce_scope(scopes, ORDERS_PAPER_SUBMIT)?;
    if args.as_object().is_none_or(|fields| fields.len() != 1) {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Paper simulation accepts only preview_id",
            false,
            None,
        ));
    }
    let preview_id = OrderPreviewId::parse(arg_string(args, "preview_id")?)?;
    let record = audit_writer
        .load_order_preview(&preview_id)
        .await?
        .filter(|record| {
            record.preview.preview_id == preview_id
                && record.validated_order.preview_id == preview_id
                && record.preview.validated_order_id == record.validated_order.validated_order_id
                && record.preview.expires_at > OffsetDateTime::now_utc()
        })
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::PaperApprovalRequired,
                "Paper simulation requires an existing, unexpired preview",
                false,
                Some("Create a fresh preview with ibkr_order_preview".to_string()),
            )
        })?;
    let order = record.validated_order;
    if !crate::internal::cpapi::orders_write::is_paper_account(&order.account_id) {
        return Err(GatewayError::new(
            ErrorCode::PaperTradingDisabled,
            "Paper simulation requires a DU paper account",
            false,
            None,
        ));
    }

    // Keep the synthetic approval and idempotency isolated from all durable
    // workflows. The receipt is deterministic for the lifetime of the preview.
    let approval = ApprovalService::default().create_approval(
        preview_id.clone(),
        order.account_id.clone(),
        LocalUserId::from_static("local-paper-simulation"),
        (order.expires_at - OffsetDateTime::now_utc()).whole_seconds(),
    );
    let request = PaperSubmitRequest {
        order,
        approval,
        idempotency_key: IdempotencyKey::new(format!("simulation:{}", preview_id.as_uuid()))?,
        paper_config: config.clone(),
    };
    let result = submit_paper_order(
        request,
        &LocalCandidatePaperWriter,
        &mut IdempotencyStore::default(),
    )
    .await?;
    Ok(serde_json::json!({
        "simulation": true,
        "broker_submitted": false,
        "status": "simulated",
        "preview_id": preview_id,
        "simulation_id": result.idempotency_key,
        "estimated_cost": record.preview.estimated_cost,
    }))
}

/// Offline simulation helper for `ibkr_paper_order_submit`.
pub async fn handle_paper_submit(
    context: &McpOrderWorkflowContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_SUBMIT)?;
    let config = offline_paper_config(args)?;
    handle_paper_submit_with_runtime(
        context,
        &McpPaperOrderRuntime {
            config: &config,
            writer: &LocalCandidatePaperWriter,
        },
        scopes,
        args,
    )
    .await
}

/// Handles paper submit with an explicit server-owned writer and policy.
pub async fn handle_paper_submit_with_runtime(
    context: &McpOrderWorkflowContext<'_>,
    paper: &McpPaperOrderRuntime<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_SUBMIT)?;
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let approval_id = ApprovalId::parse(arg_string(args, "approval_id")?)?;
    let approval = context
        .audit_writer
        .load_approval(&approval_id)
        .await?
        .ok_or_else(missing_approval)?;
    let preview_record = context
        .audit_writer
        .load_order_preview(&approval.preview_id)
        .await?
        .ok_or_else(missing_preview)?;
    if preview_record.validated_order.account_id != account_id {
        return Err(GatewayError::new(
            ErrorCode::PaperApprovalRequired,
            "Requested account does not match the approved paper preview",
            false,
            None,
        ));
    }
    let idempotency_key = IdempotencyKey::new(arg_string(args, "idempotency_key")?)?;
    let request_hash = stable_request_hash(
        "mcp.paper.submit",
        &PaperSubmitMcpFingerprint {
            account_id: account_id.as_str(),
            approval_id: approval_id.as_uuid().to_string(),
        },
    )?;
    if let Some(payload) = context
        .audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return Ok(payload);
    }

    let request = PaperSubmitRequest {
        order: preview_record.validated_order,
        approval,
        idempotency_key: idempotency_key.clone(),
        paper_config: paper.config.clone(),
    };
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Paper,
        operation: OrderIdempotencyOperation::Submit,
        account_id: request.order.account_id.clone(),
        broker_order_id: None,
    };
    context
        .audit_writer
        .insert_order_pending_with_approvals(
            &idempotency_key,
            &request_hash,
            Some(&recovery_context),
            std::slice::from_ref(&request.approval),
        )
        .await?;

    let mut idempotency_store = IdempotencyStore::default();
    let result = match submit_paper_order(request, paper.writer, &mut idempotency_store).await {
        Ok(result) => result,
        Err(error) => {
            handle_pending_order_error(
                context.audit_writer,
                &idempotency_key,
                &request_hash,
                &error,
            )
            .await?;
            return Err(error);
        }
    };
    let payload = serde_json::to_value(&result.lifecycle).map_err(output_error)?;
    context
        .audit_writer
        .complete_order_workflow(
            &idempotency_key,
            &request_hash,
            &payload,
            std::slice::from_ref(&result.consumed_approval),
        )
        .await?;
    Ok(payload)
}

/// Offline simulation helper for `ibkr_paper_order_cancel`.
pub async fn handle_paper_cancel(
    context: &McpOrderWorkflowContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_CANCEL)?;
    let config = offline_paper_config(args)?;
    handle_paper_cancel_with_runtime(
        context,
        &McpPaperOrderRuntime {
            config: &config,
            writer: &LocalCandidatePaperWriter,
        },
        scopes,
        args,
    )
    .await
}

/// Handles paper cancel with an explicit server-owned writer and policy.
pub async fn handle_paper_cancel_with_runtime(
    context: &McpOrderWorkflowContext<'_>,
    paper: &McpPaperOrderRuntime<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_CANCEL)?;
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let broker_order_id = parse_broker_order_id(arg_string(args, "broker_order_id")?)?;
    let idempotency_key = IdempotencyKey::new(arg_string(args, "idempotency_key")?)?;
    let request_hash = stable_request_hash(
        "mcp.paper.cancel",
        &PaperCancelMcpFingerprint {
            account_id: account_id.as_str(),
            broker_order_id: broker_order_id.as_str(),
        },
    )?;
    if let Some(payload) = context
        .audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return Ok(payload);
    }

    let request = PaperCancelRequest {
        account_id: account_id.clone(),
        broker_order_id: broker_order_id.clone(),
        idempotency_key: idempotency_key.clone(),
        paper_config: paper.config.clone(),
    };
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Paper,
        operation: OrderIdempotencyOperation::Cancel,
        account_id: request.account_id.clone(),
        broker_order_id: Some(broker_order_id),
    };
    context
        .audit_writer
        .insert_order_pending_with_context(&idempotency_key, &request_hash, Some(&recovery_context))
        .await?;

    let mut idempotency_store = IdempotencyStore::default();
    let result = match cancel_paper_order(request, paper.writer, &mut idempotency_store).await {
        Ok(result) => result,
        Err(error) => {
            handle_pending_order_error(
                context.audit_writer,
                &idempotency_key,
                &request_hash,
                &error,
            )
            .await?;
            return Err(error);
        }
    };
    let payload = serde_json::to_value(&result.lifecycle).map_err(output_error)?;
    context
        .audit_writer
        .insert_order_idempotency(&idempotency_key, &request_hash, &payload)
        .await?;
    Ok(payload)
}

/// Offline simulation helper for `ibkr_paper_order_modify`.
pub async fn handle_paper_modify(
    context: &McpOrderWorkflowContext<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_MODIFY)?;
    let config = offline_paper_config(args)?;
    handle_paper_modify_with_runtime(
        context,
        &McpPaperOrderRuntime {
            config: &config,
            writer: &LocalCandidatePaperWriter,
        },
        scopes,
        args,
    )
    .await
}

/// Handles paper modify with an explicit server-owned writer and policy.
pub async fn handle_paper_modify_with_runtime(
    context: &McpOrderWorkflowContext<'_>,
    paper: &McpPaperOrderRuntime<'_>,
    scopes: &ScopeSet,
    args: &Value,
) -> Result<Value, GatewayError> {
    enforce_scope(scopes, ORDERS_PAPER_MODIFY)?;
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let broker_order_id = parse_broker_order_id(arg_string(args, "broker_order_id")?)?;
    let idempotency_key = IdempotencyKey::new(arg_string(args, "idempotency_key")?)?;
    let changes = parse_modify_fields(args)?;
    let request_hash = stable_request_hash(
        "mcp.paper.modify",
        &PaperModifyMcpFingerprint {
            account_id: account_id.as_str(),
            broker_order_id: broker_order_id.as_str(),
            changes: &changes,
        },
    )?;
    if let Some(payload) = context
        .audit_writer
        .replay_order_idempotency(&idempotency_key, &request_hash)
        .await?
    {
        return Ok(payload);
    }

    let request = PaperModifyRequest {
        account_id: account_id.clone(),
        broker_order_id: broker_order_id.clone(),
        changes,
        idempotency_key: idempotency_key.clone(),
        paper_config: paper.config.clone(),
    };
    let recovery_context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Paper,
        operation: OrderIdempotencyOperation::Modify,
        account_id: request.account_id.clone(),
        broker_order_id: Some(broker_order_id),
    };
    context
        .audit_writer
        .insert_order_pending_with_context(&idempotency_key, &request_hash, Some(&recovery_context))
        .await?;

    let mut idempotency_store = IdempotencyStore::default();
    let result = match modify_paper_order(request, paper.writer, &mut idempotency_store).await {
        Ok(result) => result,
        Err(error) => {
            handle_pending_order_error(
                context.audit_writer,
                &idempotency_key,
                &request_hash,
                &error,
            )
            .await?;
            return Err(error);
        }
    };
    let payload = serde_json::to_value(&result.lifecycle).map_err(output_error)?;
    context
        .audit_writer
        .insert_order_idempotency(&idempotency_key, &request_hash, &payload)
        .await?;
    Ok(payload)
}

// Legacy direct handler entrypoints are explicit offline simulation helpers.
// Served MCP tools must use handle_order_workflow_tool_with_runtime instead.
fn offline_paper_config(args: &Value) -> Result<PaperTradingConfig, GatewayError> {
    Ok(PaperTradingConfig {
        enabled: true,
        allowed_accounts: vec![parse_account_id(arg_string(args, "account_id")?)?],
    })
}

#[derive(Serialize)]
struct PaperSubmitMcpFingerprint<'a> {
    account_id: &'a str,
    approval_id: String,
}

#[derive(Serialize)]
struct PaperCancelMcpFingerprint<'a> {
    account_id: &'a str,
    broker_order_id: &'a str,
}

#[derive(Serialize)]
struct PaperModifyMcpFingerprint<'a> {
    account_id: &'a str,
    broker_order_id: &'a str,
    changes: &'a OrderModifyFields,
}

fn arg_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                format!("Missing MCP argument: {key}"),
                false,
                Some("Send a valid MCP tools/call request".to_string()),
            )
        })
}

fn parse_decimal(value: &str, label: &str) -> Result<Decimal, GatewayError> {
    Decimal::from_str(value).map_err(|_| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            format!("Invalid decimal {label}"),
            false,
            Some(format!("Provide a valid decimal {label}")),
        )
    })
}

fn parse_side(value: &str) -> Result<OrderSide, GatewayError> {
    match value {
        "buy" => Ok(OrderSide::Buy),
        "sell" => Ok(OrderSide::Sell),
        _ => Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Side must be buy or sell",
            false,
            Some("Use side buy or sell".to_string()),
        )),
    }
}

fn parse_order_type(value: &str) -> Result<PreviewOrderType, GatewayError> {
    match value {
        "limit" => Ok(PreviewOrderType::Limit),
        "market" => Ok(PreviewOrderType::Market),
        "stop" => Ok(PreviewOrderType::Stop),
        "stop_limit" | "stop-limit" => Ok(PreviewOrderType::StopLimit),
        "trailing_stop" | "trailing-stop" => Ok(PreviewOrderType::TrailingStop),
        _ => Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Unsupported order type",
            false,
            Some("Use limit, market, stop, stop_limit, or trailing_stop".to_string()),
        )),
    }
}

fn parse_optional_decimal(
    args: &Value,
    key: &str,
    label: &str,
) -> Result<Option<Decimal>, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|value| parse_decimal(value, label))
        .transpose()
}

fn parse_optional_money(
    args: &Value,
    key: &str,
    label: &str,
    currency: &CurrencyCode,
) -> Result<Option<Money>, GatewayError> {
    parse_optional_decimal(args, key, label).map(|amount| {
        amount.map(|amount| Money {
            amount,
            currency: currency.clone(),
        })
    })
}

pub(crate) fn parse_modify_fields(args: &Value) -> Result<OrderModifyFields, GatewayError> {
    let currency = parse_currency(
        args.get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD"),
    )?;
    let quantity = parse_optional_decimal(args, "quantity", "quantity")?.map(Quantity::new);
    let time_in_force = args
        .get("time_in_force")
        .and_then(Value::as_str)
        .map(parse_time_in_force)
        .transpose()?;
    let fields = OrderModifyFields {
        quantity,
        limit_price: parse_optional_money(args, "limit_price", "limit price", &currency)?,
        stop_price: parse_optional_money(args, "stop_price", "stop price", &currency)?,
        time_in_force,
        trailing_amount: parse_optional_money(
            args,
            "trailing_amount",
            "trailing amount",
            &currency,
        )?,
        trailing_percent: parse_optional_decimal(args, "trailing_percent", "trailing percent")?,
    };
    fields.validate()?;
    if !fields.has_changes() {
        return Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Order modify requires at least one bounded change",
            false,
            Some("Provide quantity, price, time-in-force, or trailing changes".to_string()),
        ));
    }
    Ok(fields)
}

fn parse_time_in_force(value: &str) -> Result<TimeInForce, GatewayError> {
    match value {
        "day" => Ok(TimeInForce::Day),
        "gtc" | "good_till_cancelled" | "good-till-cancelled" => Ok(TimeInForce::GoodTillCancelled),
        _ => Err(GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Unsupported time-in-force",
            false,
            Some("Use day or gtc".to_string()),
        )),
    }
}

fn parse_currency(value: &str) -> Result<CurrencyCode, GatewayError> {
    CurrencyCode::new(value).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Currency must be a three-letter code",
            false,
            Some("Use a valid ISO currency code".to_string()),
        )
    })
}

fn parse_broker_order_id(value: &str) -> Result<BrokerOrderId, GatewayError> {
    BrokerOrderId::new(value).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::OrderValidationFailed,
            "Broker order id is required",
            false,
            Some("Provide a broker order id".to_string()),
        )
    })
}

fn ensure_literal(args: &Value, key: &str, expected: &str) -> Result<(), GatewayError> {
    let value = arg_string(args, key)?;
    if value.eq_ignore_ascii_case(expected) {
        return Ok(());
    }
    Err(GatewayError::new(
        ErrorCode::OrderValidationFailed,
        format!("{key} must be {expected}"),
        false,
        Some(format!("Use {key}: {expected}")),
    ))
}

fn missing_approval() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Paper submit requires an existing approval record",
        false,
        Some("Create an approval and pass its approval_id".to_string()),
    )
}

fn missing_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "Paper submit requires the approved preview to be present",
        false,
        Some("Create a fresh preview and approval before paper submit".to_string()),
    )
}

fn output_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::OutputUnsafe,
        "Failed to serialize MCP order workflow result",
        false,
        Some("Retry the MCP request".to_string()),
    )
}
