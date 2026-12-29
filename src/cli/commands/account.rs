//! Account summary command.

use crate::cli::output::print_output;
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::GatewayError;
pub(crate) use crate::internal::orders::inputs::parse_account_id;

/// Runs `ibkr-agent account summary`.
pub async fn summary(
    backend: &dyn IbkrBackend,
    account: &str,
    json: bool,
) -> Result<(), GatewayError> {
    let account_id = parse_account_id(account)?;
    let value = backend.account_summary(&account_id).await?;
    print_output(json, "account summary returned", &value)
}
