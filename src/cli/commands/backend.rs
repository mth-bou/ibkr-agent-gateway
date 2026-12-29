//! Backend status and session commands.

use crate::cli::output::print_output;
use crate::internal::backend::IbkrBackend;
use crate::internal::domain::{BrokerSessionVisibility, GatewayError};

/// Runs `ibkr-agent backend status`.
pub async fn status(backend: &dyn IbkrBackend, json: bool) -> Result<(), GatewayError> {
    let status = backend.session_status().await?;
    if json {
        return print_output(true, "", &status);
    }
    let human = format!("backend: {:?}\nstatus: {:?}", status.backend, status.status);
    print_output(json, &human, &status)
}

/// Runs `ibkr-agent session requirements`.
pub async fn requirements(backend: &dyn IbkrBackend, json: bool) -> Result<(), GatewayError> {
    let status = backend.session_status().await?;
    if json {
        return print_output(true, "", &status);
    }
    let human = match status.status {
        BrokerSessionVisibility::Usable => "session: usable\nmanual_action: none".to_string(),
        BrokerSessionVisibility::ManualActionRequired | BrokerSessionVisibility::Unavailable => {
            format!(
                "session: {:?}\nmanual_action: {}",
                status.status,
                status
                    .user_action
                    .as_deref()
                    .unwrap_or("Complete broker login manually")
            )
        }
    };
    print_output(json, &human, &status)
}
