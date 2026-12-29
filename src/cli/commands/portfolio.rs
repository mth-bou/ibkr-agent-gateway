//! Portfolio snapshot command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::{
    auth::{POSITIONS_READ, ScopeSet},
    backend::IbkrBackend,
    domain::{AccountId, GatewayError},
};
use serde_json::{Value, json};

pub(super) async fn scoped_snapshot(
    backend: &dyn IbkrBackend,
    account: &AccountId,
    scopes: &ScopeSet,
) -> Result<Value, GatewayError> {
    if scopes.contains(POSITIONS_READ) {
        return backend.portfolio_snapshot(account).await;
    }
    // The full broker snapshot also fetches all position pages.
    let summary = backend.account_summary(account).await?;
    Ok(json!({"account_id":account, "summary":summary, "positions_included":false}))
}

/// Runs `ibkr-agent portfolio snapshot`.
pub async fn snapshot(
    backend: &dyn IbkrBackend,
    account: &str,
    scopes: &ScopeSet,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = scoped_snapshot(backend, &account_id, scopes).await?;
    print_output(json, "portfolio snapshot returned", &value)
}
