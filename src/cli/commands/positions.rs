//! Positions command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::GatewayError;

/// Runs `ibkr-agent positions list`.
pub async fn list(
    backend: &dyn IbkrBackend,
    account: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = backend.positions(&account_id).await?;
    print_output(json, "positions returned", &value)
}
