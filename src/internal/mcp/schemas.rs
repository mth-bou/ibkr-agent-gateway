//! MCP tool schema descriptions.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Schema metadata for a local MCP tool.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolSchema {
    /// Tool name.
    pub name: String,
    /// Required scope.
    pub scope: String,
    /// Input JSON schema.
    pub input_schema: Value,
    /// Output JSON schema.
    pub output_schema: Value,
}

/// Creates a closed object schema with typed required arguments.
#[must_use]
pub fn object_schema(required: &[&str]) -> Value {
    object_schema_with_optional(required, &[])
}

/// Creates a closed object schema with typed required and optional arguments.
#[must_use]
pub fn object_schema_with_optional(required: &[&str], optional: &[&str]) -> Value {
    let properties = required
        .iter()
        .chain(optional)
        .map(|name| ((*name).to_string(), argument_schema(name)))
        .collect::<Map<_, _>>();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn argument_schema(name: &str) -> Value {
    match name {
        "limit" => json!({"type":"integer", "minimum":0, "maximum":u32::MAX,
            "default":100, "description":"Requested result limit; the gateway bounds it to at most 500."}),
        "ttl_seconds" => json!({"type":"integer", "minimum":i64::MIN, "maximum":i64::MAX,
            "default":300, "description":"Approval lifetime in seconds, bounded by the approval service."}),
        "side" => json!({"type":"string", "enum":["buy", "sell"]}),
        "order_type" => json!({"type":"string", "enum":["limit", "market", "stop",
            "stop_limit", "stop-limit", "trailing_stop", "trailing-stop"]}),
        "time_in_force" => json!({"type":"string", "enum":["day"]}),
        "quantity"
        | "limit_price"
        | "stop_price"
        | "trailing_amount"
        | "trailing_percent"
        | "entry_limit_price"
        | "take_profit_limit_price"
        | "stop_loss_stop_price" => json!({"type":"string",
            "pattern":r"^[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)$",
            "description":"Decimal string; numeric values are not accepted. Deterministic risk validation applies."}),
        "currency" | "base" | "quote" => json!({"type":"string", "pattern":"^[A-Z]{3}$"}),
        "preview_id"
        | "approval_id"
        | "parent_approval_id"
        | "take_profit_approval_id"
        | "stop_loss_approval_id" => json!({"type":"string", "format":"uuid"}),
        "from" | "to" => json!({"type":"string", "format":"date-time"}),
        "status" => {
            json!({"type":"string", "enum":["open", "filled", "cancelled", "canceled", "unknown"]})
        }
        _ => json!({"type":"string", "minLength":1, "pattern":r"\S"}),
    }
}

/// Creates a schema for bounded modifications, including optional changed fields.
#[must_use]
pub fn order_modify_input_schema(required: &[&str]) -> Value {
    let changes = [
        "quantity",
        "limit_price",
        "stop_price",
        "time_in_force",
        "trailing_amount",
        "trailing_percent",
    ];
    let mut optional = changes.to_vec();
    optional.push("currency");
    let mut schema = object_schema_with_optional(required, &optional);
    schema["properties"]["time_in_force"] = json!({"type":"string",
        "enum":["day", "gtc", "good_till_cancelled", "good-till-cancelled"]});
    schema["anyOf"] = json!(
        changes
            .iter()
            .map(|field| json!({"required":[field]}))
            .collect::<Vec<_>>()
    );
    schema["not"] = json!({"anyOf":[
        {"required":["stop_price", "trailing_amount"]},
        {"required":["stop_price", "trailing_percent"]},
        {"required":["trailing_amount", "trailing_percent"]}
    ]});
    schema
}

/// Creates a structured tool result schema for object-valued broker data.
///
/// MCP requires structuredContent itself to be an object. The data member keeps
/// that transport envelope consistent for both object and collection results.
/// Redaction metadata documents the policy; it does not perform redaction.
#[must_use]
pub fn safe_output_schema() -> Value {
    structured_output_schema(json!({"type":"object", "additionalProperties":true}))
}

/// Creates a structured tool result schema for collection-valued broker data.
#[must_use]
pub fn safe_array_output_schema() -> Value {
    structured_output_schema(
        json!({"type":"array", "items":{"type":"object", "additionalProperties":true}}),
    )
}

fn structured_output_schema(data: Value) -> Value {
    json!({
        "type":"object",
        "properties":{"data":data},
        "required":["data"],
        "additionalProperties":false,
        "x-redaction":"tokens,cookies,credentials,headers,local_paths"
    })
}

/// Creates the preview tool input schema.
#[must_use]
pub fn order_preview_input_schema() -> Value {
    object_schema_with_optional(
        &[
            "account_id",
            "symbol",
            "side",
            "quantity",
            "order_type",
            "time_in_force",
        ],
        &[
            "currency",
            "limit_price",
            "stop_price",
            "trailing_amount",
            "trailing_percent",
        ],
    )
}
