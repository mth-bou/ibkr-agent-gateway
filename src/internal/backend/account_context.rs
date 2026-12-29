//! Account context validation helpers.

use super::IbkrBackend;
use crate::internal::domain::{AccountId, AccountMode, ErrorCode, GatewayError};

/// Bind exactly one visible account. Neither an identifier prefix nor a caller's
/// permissions establish a paper or live environment.
pub(crate) async fn preview_account_mode(
    backend: &dyn IbkrBackend,
    account: &AccountId,
) -> Result<AccountMode, GatewayError> {
    let mut matches = backend
        .list_accounts()
        .await?
        .into_iter()
        .filter(|row| row.account_id == *account);
    let reported = matches.next().ok_or_else(unresolved_mode)?.account_mode;
    if matches.next().is_some() {
        return Err(unresolved_mode());
    }
    match (reported, backend.configured_account_mode(account)) {
        (AccountMode::Paper, None | Some(AccountMode::Paper))
        | (AccountMode::Unknown, Some(AccountMode::Paper)) => Ok(AccountMode::Paper),
        (AccountMode::Live, None | Some(AccountMode::Live))
        | (AccountMode::Unknown, Some(AccountMode::Live)) => Ok(AccountMode::Live),
        _ => Err(unresolved_mode()),
    }
}

fn unresolved_mode() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderPolicyRefused,
        "Cannot establish a unique paper or live mode for this account",
        false,
        Some(
            "Check the broker session and declare the account in only one of \
             paper_trading.allowed_accounts or live_trading.allowed_accounts. \
             Trading can remain disabled."
                .into(),
        ),
    )
}

/// Requires an explicit account id for account-scoped reads.
pub fn require_account_id(account_id: Option<AccountId>) -> Result<AccountId, GatewayError> {
    account_id.ok_or_else(|| {
        GatewayError::new(
            ErrorCode::InputMissingAccount,
            "Account context is required",
            false,
            Some("Select one account explicitly".to_string()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::backend::factory::create_demo_backend;

    #[tokio::test]
    async fn configuration_cannot_override_a_known_mode_or_create_an_account()
    -> Result<(), GatewayError> {
        let mut backend = create_demo_backend(Default::default())?;
        let paper = AccountId::from_static("DU1234567");
        let other = AccountId::from_static("U9999999");
        let accounts = std::slice::from_ref(&paper);
        backend.set_preview_accounts(accounts, std::slice::from_ref(&other));
        assert_eq!(
            preview_account_mode(&*backend, &paper).await?,
            AccountMode::Paper
        );
        assert!(preview_account_mode(&*backend, &other).await.is_err());
        backend.set_preview_accounts(accounts, accounts);
        assert!(preview_account_mode(&*backend, &paper).await.is_err());
        backend.set_preview_accounts(&[], accounts);
        assert!(preview_account_mode(&*backend, &paper).await.is_err());
        Ok(())
    }
}
