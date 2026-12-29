//! Portfolio snapshot command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::GatewayError;

/// Runs `ibkr-agent portfolio snapshot`.
pub async fn snapshot(
    backend: &dyn IbkrBackend,
    account: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = backend.portfolio_snapshot(&account_id).await?;
    print_output(json, "portfolio snapshot returned", &value)
}
