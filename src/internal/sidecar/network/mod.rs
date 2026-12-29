//! Authenticated reverse relay. Broker credentials and write operations stay local.
pub mod backend;
pub mod config;
pub mod daemon;
pub mod http;
pub mod protocol;
pub mod server;
pub mod store;
use crate::internal::domain::{ErrorCode, GatewayError};

fn redact_error(mut error: GatewayError) -> GatewayError {
    use crate::internal::audit::redaction::scrub_text;
    error.message = scrub_text(&error.message);
    error.user_action = error.user_action.map(|action| scrub_text(&action));
    error
}

pub(crate) fn invalid() -> GatewayError {
    GatewayError::new(
        ErrorCode::SidecarSessionInvalid,
        "Invalid sidecar network message",
        false,
        None,
    )
}
pub(crate) fn unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::SidecarUnavailable,
        "Paired sidecar is unavailable",
        true,
        Some("Check the local daemon and manual IBKR session".to_string()),
    )
}
