//! MCP tool registry.

use super::capabilities::Capabilities;
use super::{
    schemas::{
        ToolSchema, object_schema, object_schema_with_optional, safe_array_output_schema,
        safe_output_schema,
    },
    tools::{
        approvals::approvals_create_schema,
        audit::{audit_export_schema, audit_tail_schema},
        order_groups::{
            bracket_order_preview_schema, live_bracket_order_submit_schema,
            paper_bracket_order_submit_schema,
        },
        order_preview::order_preview_schema,
        orders_live::{
            live_order_cancel_schema, live_order_modify_schema, live_order_submit_schema,
        },
        orders_paper::{
            paper_order_cancel_schema, paper_order_modify_schema, paper_order_simulate_schema,
            paper_order_submit_schema,
        },
    },
};
use crate::internal::auth::{
    ACCOUNTS_READ, AUDIT_READ, CALENDAR_READ, CURRENCY_READ, FUNDAMENTALS_READ, HEALTH_READ,
    MARKETDATA_DEPTH_READ, MARKETDATA_READ, NEWS_READ, OPTIONS_READ, ORDERS_PAPER_SUBMIT,
    ORDERS_PREVIEW, ORDERS_READ, PORTFOLIO_READ, POSITIONS_READ, RISK_READ, SCANNER_READ, ScopeSet,
    TRANSFERS_READ,
};
use crate::internal::domain::{ErrorCode, GatewayError};
use std::{collections::BTreeMap, sync::OnceLock};

static BASE_BROKER_TOOL_SCHEMAS: OnceLock<Vec<ToolSchema>> = OnceLock::new();
static INPUT_VALIDATORS: OnceLock<Result<BTreeMap<String, jsonschema::Validator>, GatewayError>> =
    OnceLock::new();

fn compile_input_validator(
    tool: ToolSchema,
) -> Result<(String, jsonschema::Validator), GatewayError> {
    jsonschema::options()
        .should_validate_formats(true)
        .build(&tool.input_schema)
        .map(|validator| (tool.name, validator))
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "MCP input schema could not be compiled",
                false,
                Some("Repair the gateway tool schema before accepting requests".to_string()),
            )
        })
}

/// Validates a tools/call argument object with cached schemas before dispatch.
/// External HTTP and file reference resolution is disabled in the validator dependency.
pub fn validate_tool_arguments(
    name: &str,
    arguments: &serde_json::Value,
) -> Result<(), GatewayError> {
    let validators = INPUT_VALIDATORS
        .get_or_init(|| {
            local_tool_schemas()
                .into_iter()
                .chain([paper_order_simulate_schema()])
                .map(compile_input_validator)
                .collect()
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let validator = validators.get(name).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Unknown MCP tool",
            false,
            Some("Choose an available tool from tools/list".to_string()),
        )
    })?;
    validator.validate(arguments).map_err(invalid_arguments)
}

fn invalid_arguments(error: jsonschema::ValidationError<'_>) -> GatewayError {
    use jsonschema::error::{TypeKind, ValidationErrorKind as Kind};

    // Only the compiled schema is trusted. The instance path, unknown keys and
    // the validator's Display output can all contain caller-supplied secrets.
    let field = error
        .schema_path()
        .as_str()
        .rsplit_once("/properties/")
        .and_then(|(_, path)| path.split_once('/'))
        .map_or("arguments", |(name, _)| name);
    let message = match error.kind() {
        Kind::Required { property } => format!("Missing required MCP argument {property}"),
        Kind::Type {
            kind: TypeKind::Single(expected),
        } => format!("MCP argument {field} must have type {expected}"),
        Kind::Format { format } => format!("MCP argument {field} must be a valid {format}"),
        Kind::Enum { options } => format!("MCP argument {field} must be one of {options}"),
        Kind::Minimum { limit } => format!("MCP argument {field} must be at least {limit}"),
        Kind::Maximum { limit } => format!("MCP argument {field} must be at most {limit}"),
        Kind::AdditionalProperties { .. } => {
            "Remove unexpected MCP arguments and use only fields in tools/list".to_string()
        }
        Kind::AnyOf { .. } => {
            "Provide at least one order change from the fields in tools/list".to_string()
        }
        Kind::Not { .. } => {
            "Use only one of stop_price, trailing_amount or trailing_percent".to_string()
        }
        _ => format!("MCP argument {field} has an invalid value. Check its format in tools/list"),
    };
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Check the input schema advertised by tools/list".to_string()),
    )
}

/// Forbidden generic write-like MCP tool names.
pub const FORBIDDEN_TOOL_NAMES: &[&str] = &[
    "ibkr_order_intent_validate",
    "ibkr_order_preview_explain",
    "ibkr_order_submit",
    "ibkr_order_cancel",
    "ibkr_order_modify",
    "ibkr_order_approve",
];

/// Returns default local broker tool schemas.
#[must_use]
pub fn broker_tool_schemas() -> Vec<ToolSchema> {
    broker_tool_schemas_ref().to_vec()
}

/// Returns default local broker tool schemas without cloning.
#[must_use]
pub fn broker_tool_schemas_ref() -> &'static [ToolSchema] {
    base_broker_tool_schemas()
}

/// Returns local broker schemas with optional live trading tools.
#[must_use]
pub fn broker_tool_schemas_with_live(live_enabled: bool) -> Vec<ToolSchema> {
    let mut tools = broker_tool_schemas();
    if live_enabled {
        tools.push(live_order_submit_schema());
        tools.push(live_order_cancel_schema());
        tools.push(live_order_modify_schema());
        tools.push(live_bracket_order_submit_schema());
    }
    tools
}

/// Returns every explicit local MCP tool schema, including gated write tools.
#[must_use]
pub fn local_tool_schemas() -> Vec<ToolSchema> {
    let mut tools = broker_tool_schemas();
    tools.push(order_preview_schema());
    tools.push(bracket_order_preview_schema());
    tools.push(paper_order_submit_schema());
    tools.push(paper_order_cancel_schema());
    tools.push(paper_order_modify_schema());
    tools.push(paper_bracket_order_submit_schema());
    tools.push(live_order_submit_schema());
    tools.push(live_order_cancel_schema());
    tools.push(live_order_modify_schema());
    tools.push(live_bracket_order_submit_schema());
    tools.push(approvals_create_schema());
    tools
}

/// Returns local MCP tool schemas visible to the provided scope set.
#[must_use]
pub fn local_tool_schemas_for_scopes(scopes: &ScopeSet) -> Vec<ToolSchema> {
    transport_tool_schemas(scopes, Capabilities::CATALOG)
}

/// Filter discovery only. Direct calls still run the writer's capability checks.
pub(crate) fn transport_tool_schemas(
    scopes: &ScopeSet,
    capabilities: Capabilities,
) -> Vec<ToolSchema> {
    local_tool_schemas()
        .into_iter()
        .filter(|tool| scopes.contains(&tool.scope))
        .filter(|tool| capabilities.supports(&tool.name))
        .filter(|tool| tool.name != "ibkr_order_impact" || scopes.contains(MARKETDATA_READ))
        .map(|mut tool| {
            if tool.name == "ibkr_portfolio_performance"
                && !scopes.contains(MARKETDATA_READ)
                && let Some(properties) = tool.input_schema["properties"].as_object_mut()
            {
                properties.remove("benchmark_contract_id");
            }
            tool
        })
        .chain(paper_simulation_schema(scopes, capabilities.simulation))
        .collect()
}

pub(crate) fn paper_simulation_schema(scopes: &ScopeSet, enabled: bool) -> Option<ToolSchema> {
    (enabled && scopes.contains(ORDERS_PREVIEW) && scopes.contains(ORDERS_PAPER_SUBMIT))
        .then(paper_order_simulate_schema)
}

/// Returns the number of local broker tools without cloning schema values.
#[must_use]
pub fn broker_tool_schema_count() -> usize {
    broker_tool_schemas_ref().len()
}

/// Finds a local broker tool schema without rebuilding the registry.
#[must_use]
pub fn find_broker_tool_schema(name: &str) -> Option<&'static ToolSchema> {
    broker_tool_schemas_ref()
        .iter()
        .find(|tool| tool.name == name)
}

/// Finds any explicit local MCP tool schema.
#[must_use]
pub fn find_local_tool_schema(name: &str) -> Option<ToolSchema> {
    if let Some(tool) = find_broker_tool_schema(name) {
        return Some(tool.clone());
    }
    local_tool_schemas()
        .into_iter()
        .find(|tool| tool.name == name)
}

/// Finds a broker tool schema, optionally including live trading tools.
#[must_use]
pub fn find_broker_tool_schema_with_live(name: &str, live_enabled: bool) -> Option<ToolSchema> {
    if let Some(tool) = find_broker_tool_schema(name) {
        return Some(tool.clone());
    }
    if !live_enabled {
        return None;
    }
    broker_tool_schemas_with_live(true)
        .into_iter()
        .find(|tool| tool.name == name)
}

fn base_broker_tool_schemas() -> &'static [ToolSchema] {
    BASE_BROKER_TOOL_SCHEMAS.get_or_init(|| {
        let mut tools = vec![
            tool("ibkr_health", HEALTH_READ, &[]),
            tool("ibkr_backend_status", HEALTH_READ, &[]),
            tool("ibkr_session_requirements", HEALTH_READ, &[]),
            tool("ibkr_session_renew", HEALTH_READ, &[]),
            tool("ibkr_kill_switch_status", HEALTH_READ, &[]),
            tool("ibkr_accounts_list", ACCOUNTS_READ, &[]),
            tool("ibkr_account_metadata", ACCOUNTS_READ, &["account_id"]),
            tool("ibkr_account_summary", PORTFOLIO_READ, &["account_id"]),
            tool("ibkr_pnl_daily", PORTFOLIO_READ, &["account_id"]),
            tool("ibkr_pnl_realtime", PORTFOLIO_READ, &["account_id"]),
            tool("ibkr_positions_list", POSITIONS_READ, &["account_id"]),
            tool("ibkr_portfolio_snapshot", PORTFOLIO_READ, &["account_id"]),
            tool("ibkr_contracts_search", MARKETDATA_READ, &["query"]),
            tool("ibkr_contract_resolve", MARKETDATA_READ, &["symbol"]),
            tool("ibkr_market_snapshot", MARKETDATA_READ, &["contract_id"]),
            tool(
                "ibkr_historical_bars",
                MARKETDATA_READ,
                &["contract_id", "duration", "bar_size"],
            ),
            tool("ibkr_options_chain", OPTIONS_READ, &["symbol"]),
            tool("ibkr_option_greeks", OPTIONS_READ, &["contract_id"]),
            tool("ibkr_market_depth", MARKETDATA_DEPTH_READ, &["contract_id"]),
            tool("ibkr_scanner_run", SCANNER_READ, &["scanner_code"]),
            tool("ibkr_news_list", NEWS_READ, &["symbol"]),
            tool("ibkr_news_article", NEWS_READ, &["article_id"]),
            tool("ibkr_fundamentals_get", FUNDAMENTALS_READ, &["symbol"]),
            tool("ibkr_market_session", CALENDAR_READ, &["exchange"]),
            tool("ibkr_market_holidays", CALENDAR_READ, &["exchange"]),
            tool("ibkr_currency_rate", CURRENCY_READ, &["base", "quote"]),
            tool("ibkr_transfer_history", TRANSFERS_READ, &["account_id"]),
            tool("ibkr_orders_list", ORDERS_READ, &["account_id"]),
            tool("ibkr_orders_history", ORDERS_READ, &["account_id"]),
            tool(
                "ibkr_order_status",
                ORDERS_READ,
                &["account_id", "broker_order_id"],
            ),
            tool("ibkr_executions_list", ORDERS_READ, &["account_id"]),
            tool("ibkr_limits_status", RISK_READ, &["account_id"]),
            audit_tail_schema(),
            audit_export_schema(),
        ];
        tools.extend(super::insights::schemas());
        tools
    })
}

/// Returns true when the tool is forbidden in this phase.
#[must_use]
pub fn is_forbidden_tool_name(name: &str) -> bool {
    FORBIDDEN_TOOL_NAMES.contains(&name)
}

/// Refuses a forbidden write-like tool call.
pub fn refuse_forbidden_tool(name: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ReadonlyWriteForbidden,
        format!("MCP tool {name} is forbidden; use explicit preview, paper, or live-gated tools"),
        false,
        Some("Use a later feature spec for preview or trading".to_string()),
    )
}

/// Audit tool scope.
#[must_use]
pub const fn audit_scope() -> &'static str {
    AUDIT_READ
}

fn tool(name: &str, scope: &str, required: &[&str]) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        scope: scope.to_string(),
        input_schema: match name {
            "ibkr_orders_history" => {
                object_schema_with_optional(required, &["from", "to", "status", "limit"])
            }
            _ => object_schema(required),
        },
        output_schema: match name {
            "ibkr_accounts_list"
            | "ibkr_positions_list"
            | "ibkr_contracts_search"
            | "ibkr_historical_bars"
            | "ibkr_orders_list"
            | "ibkr_executions_list" => safe_array_output_schema(),
            _ => safe_output_schema(),
        },
    }
}

#[test]
fn malformed_schema_refuses_compilation_without_echoing_its_contents()
-> Result<(), Box<dyn std::error::Error>> {
    let mut schema = audit_tail_schema();
    schema.input_schema["type"] = serde_json::json!("private-schema-marker");
    let error = compile_input_validator(schema)
        .err()
        .ok_or("schema accepted")?;
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(!serde_json::to_string(&error)?.contains("private-schema-marker"));
    Ok(())
}
