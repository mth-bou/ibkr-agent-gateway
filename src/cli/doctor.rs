//! Read-only diagnostics for the configured backend and local MCP capabilities.

use super::{output::print_output, profile::StdioMode, runtime::CliRuntime};
use crate::internal::{
    auth::ACCOUNTS_READ,
    domain::{BrokerBackendKind, BrokerSessionVisibility, ErrorCode, GatewayError},
    mcp::{capabilities::Capabilities, registry::transport_tool_schemas},
};
use serde_json::json;
use std::time::Duration;
use tokio::time::timeout;

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) async fn run(runtime: &CliRuntime, json: bool) -> Result<(), GatewayError> {
    let chain = timeout(CHECK_TIMEOUT, runtime.audit_writer.verify_chain())
        .await
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::AuditWriteFailed,
                "Audit verification timed out",
                true,
                Some("Check local storage and run audit verify".into()),
            )
        })??;
    if !chain.chain_valid {
        return Err(GatewayError::new(
            ErrorCode::AuditChainInvalid,
            "Audit chain verification failed",
            false,
            Some("Verify the configured audit key and investigate the audit database".into()),
        ));
    }

    let backend = runtime.backend_kind;
    let session = probe(backend, runtime.backend.session_status()).await?;
    if let Some(code) = session.error_code {
        return Err(backend_error(backend, code));
    }
    match session.status {
        BrokerSessionVisibility::Usable => {}
        BrokerSessionVisibility::ManualActionRequired => {
            return Err(backend_error(backend, ErrorCode::BrokerSessionRequired));
        }
        BrokerSessionVisibility::Unavailable => {
            return Err(backend_error(backend, ErrorCode::BrokerBackendUnavailable));
        }
    }

    let (accounts, account_check) = if runtime.scopes.contains(ACCOUNTS_READ) {
        if probe(backend, runtime.backend.list_accounts())
            .await?
            .is_empty()
        {
            return Err(GatewayError::new(
                ErrorCode::InputMissingAccount,
                "The configured backend returned no accounts",
                false,
                Some("Check the selected backend and account permissions".into()),
            ));
        }
        ("available", "Accounts available".to_string())
    } else {
        (
            "skipped_missing_scope",
            format!("Account check skipped without {ACCOUNTS_READ}"),
        )
    };

    let (mode, description) = match backend {
        BrokerBackendKind::Fake => ("demo", "Offline demo with simulated broker data"),
        BrokerBackendKind::ClientPortalGateway => ("broker", "Client Portal Gateway"),
        BrokerBackendKind::SidecarRelay => ("relay", "Read-only sidecar relay"),
    };
    let tools = transport_tool_schemas(
        &runtime.scopes,
        Capabilities::new(
            backend,
            &runtime.live_trading_config,
            runtime.live_limit_policy.as_ref(),
            &runtime.paper_trading_config,
            runtime.stdio_mode != StdioMode::BrokerPaper,
            runtime.stdio_mode == StdioMode::Simulation,
        ),
    )
    .len();
    let oauth = if runtime.remote_mcp_config.enabled {
        "configured"
    } else {
        "disabled"
    };
    let human = format!(
        "{description}\nAudit chain valid\nSession usable\n{account_check}\nLocal MCP stdio profile provides {tools} tools without OAuth\nRemote OAuth {oauth}. Remote deployment was not tested."
    );
    print_output(
        json,
        &human,
        &json!({
            "status": "ok",
            "backend": backend,
            "mode": mode,
            "audit_chain": "valid",
            "session": session.status,
            "accounts": accounts,
            "stdio_tools": tools,
            "stdio_oauth": "not_required",
            "remote_oauth": oauth,
            "remote_deployment": "not_tested",
        }),
    )
}

async fn probe<T>(
    backend: BrokerBackendKind,
    request: impl Future<Output = Result<T, GatewayError>>,
) -> Result<T, GatewayError> {
    match timeout(CHECK_TIMEOUT, request).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(backend_error(backend, error.code)),
        Err(_) => Err(backend_error(backend, ErrorCode::BrokerBackendUnavailable)),
    }
}

// Only report fixed guidance. Backend error text and session hints are untrusted.
fn backend_error(backend: BrokerBackendKind, code: ErrorCode) -> GatewayError {
    let (message, action) = match (backend, code) {
        (BrokerBackendKind::Fake, _) => (
            "The offline demo check failed",
            "Check the configured fake fixtures under broker.fixture_root",
        ),
        (_, ErrorCode::BrokerSessionRequired | ErrorCode::BrokerSessionExpired) => (
            "Broker login is required",
            "Complete manual login in Client Portal Gateway and retry",
        ),
        (BrokerBackendKind::SidecarRelay, _) => (
            "The sidecar check failed",
            "Check relay connectivity, pairing and authorization",
        ),
        (_, ErrorCode::BrokerResponseInvalid) => (
            "Client Portal Gateway returned an invalid response",
            "Check broker.base_url and the Client Portal Gateway version",
        ),
        _ => (
            "Client Portal Gateway is unavailable",
            "Check the gateway process, broker.base_url and TLS trust. For a private loopback CA, check broker.local_ca_file",
        ),
    };
    GatewayError::new(code, message, true, Some(action.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        backend::{FakeBackend, FakeFixtureStore},
        domain::BrokerSessionStatus,
    };

    #[tokio::test(start_paused = true)]
    async fn stalled_relay_and_malformed_broker_responses_have_distinct_guidance()
    -> Result<(), Box<dyn std::error::Error>> {
        let timeout = probe(
            BrokerBackendKind::SidecarRelay,
            std::future::pending::<Result<(), GatewayError>>(),
        )
        .await
        .err()
        .ok_or("relay probe should time out")?;
        assert!(timeout.retryable);
        assert_eq!(timeout.code, ErrorCode::BrokerBackendUnavailable);
        assert!(
            timeout
                .user_action
                .ok_or("missing guidance")?
                .contains("pairing")
        );
        let error = backend_error(
            BrokerBackendKind::ClientPortalGateway,
            ErrorCode::BrokerResponseInvalid,
        );
        assert!(
            error
                .user_action
                .ok_or("missing guidance")?
                .contains("base_url")
        );
        Ok(())
    }

    #[tokio::test]
    async fn nonusable_sessions_without_an_error_code_are_never_reported_as_healthy()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut runtime = CliRuntime::load(None).await?;
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root)?;
        for (status, expected) in [
            (
                BrokerSessionVisibility::ManualActionRequired,
                ErrorCode::BrokerSessionRequired,
            ),
            (
                BrokerSessionVisibility::Unavailable,
                ErrorCode::BrokerBackendUnavailable,
            ),
        ] {
            let session = BrokerSessionStatus {
                status,
                backend: BrokerBackendKind::Fake,
                checked_at: time::OffsetDateTime::now_utc(),
                last_keepalive_at: None,
                user_action: None,
                error_code: None,
            };
            std::fs::write(
                root.join("session_status_usable.json"),
                serde_json::to_vec(&session)?,
            )?;
            runtime.backend = Box::new(FakeBackend::new(FakeFixtureStore::new(&root)));
            let error = run(&runtime, true)
                .await
                .err()
                .ok_or("invalid session accepted")?;
            assert_eq!(error.code, expected);
            assert!(
                error
                    .user_action
                    .ok_or("missing fixture guidance")?
                    .contains("fixture_root")
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
