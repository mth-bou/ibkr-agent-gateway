//! Read-only order and execution commands.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::{ErrorCode, GatewayError};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Runs `ibkr-agent orders list`.
pub async fn list(
    backend: &dyn IbkrBackend,
    account: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = backend.orders(&account_id).await?;
    print_output(json, "orders returned", &value)
}

/// Runs `ibkr-agent orders status`.
pub async fn status(
    backend: &dyn IbkrBackend,
    account: &str,
    broker_order_id: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = backend.order_status(&account_id, broker_order_id).await?;
    print_output(json, "order status returned", &value)
}

/// Runs `ibkr-agent executions list`.
pub async fn executions(
    backend: &dyn IbkrBackend,
    account: &str,
    json: bool,
) -> Result<(), GatewayError> {
    executions_from(backend, account, None, json).await
}

pub(crate) async fn executions_from(
    backend: &dyn IbkrBackend,
    account: &str,
    from: Option<&str>,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let from = from
        .map(|value| OffsetDateTime::parse(value, &Rfc3339))
        .transpose()
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::InputInvalidTimeRange,
                "--from must be an RFC 3339 timestamp",
                false,
                None,
            )
        })?;
    let rows = backend.executions(&account_id).await?;
    let Some(from) = from else {
        return print_output(json, "executions returned", &rows);
    };
    let mut matching = Vec::new();
    for row in &rows {
        let timestamp = row["executed_at"]
            .as_str()
            .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
            .ok_or_else(|| {
                GatewayError::new(
                    ErrorCode::BrokerResponseInvalid,
                    "Missing or invalid execution timestamp",
                    false,
                    None,
                )
            })?;
        if timestamp >= from {
            matching.push(row);
        }
    }
    print_output(json, "executions returned", &matching)
}

/// Refuses generic write-like order commands that have explicit safer flows.
pub fn refuse_write(action: &str) -> Result<(), GatewayError> {
    Err(GatewayError::new(
        ErrorCode::ReadonlyWriteForbidden,
        format!("Order {action} is forbidden; use explicit preview, paper, or live-gated flows"),
        false,
        Some("Use explicit preview, paper, or live-gated commands".to_string()),
    ))
}
