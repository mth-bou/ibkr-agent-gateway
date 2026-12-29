//! Operator CLI library for tests and the `ibkr-agent` binary.

mod arguments;
pub mod audit;
pub mod commands;
mod dispatch;
mod doctor;
mod init;
pub mod output;
mod profile;
pub mod runtime;
mod secret_file;

pub use arguments::*;

use crate::internal::domain::{ErrorCode, GatewayError};
use clap::Parser;
use runtime::CliRuntime;

/// Parses command line args and runs the CLI.
pub async fn run_from_args(
    args: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
) -> Result<(), GatewayError> {
    let cli = Cli::parse_from(args);
    run(cli).await
}

/// Runs the parsed CLI.
pub async fn run(cli: Cli) -> Result<(), GatewayError> {
    if let Command::Init(options) = cli.command {
        if cli.config.is_some() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Use --directory to initialize a new profile without --config",
                false,
                None,
            ));
        }
        return init::run(options, cli.json);
    }
    if let Command::State { command } = &cli.command {
        if cli.config.is_some() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "State maintenance uses explicit files and does not accept --config",
                false,
                None,
            ));
        }
        return commands::state::run(command, cli.json).await;
    }
    if let Command::CompatProbe {
        endpoint,
        issuer,
        token_env,
    } = &cli.command
    {
        return commands::compat::run(endpoint, issuer, token_env, cli.json).await;
    }
    if let Command::Sidecar { command } = &cli.command
        && let Some(result) = commands::sidecar::network_command(command).await
    {
        return result;
    }
    let selected = match (&cli.command, &cli.config) {
        (Command::Doctor, None) => profile::installed_config()?,
        _ => cli.config.clone(),
    };
    let mut runtime = CliRuntime::load(selected.as_deref()).await?;
    if selected.is_none() && matches!(cli.command, Command::Mcp { .. } | Command::Doctor) {
        // Standalone CLI smoke commands keep their existing simulated workflows.
        runtime.scopes = profile::Profile::ReadOnly.scopes(false, false)?;
    }
    audit::run_guarded(&cli, &runtime).await
}

/// Maps a gateway error to CLI process exit code.
#[must_use]
pub fn exit_code(error: &GatewayError) -> i32 {
    match error.code {
        ErrorCode::InputMissingAccount
        | ErrorCode::InputUnauthorizedAccount
        | ErrorCode::InputAmbiguousAccount
        | ErrorCode::InputAmbiguousContract
        | ErrorCode::InputUnsupportedAssetClass
        | ErrorCode::InputInvalidContract
        | ErrorCode::InputInvalidTimeRange
        | ErrorCode::MarketDataStale
        | ErrorCode::AuditChainInvalid => 2,
        ErrorCode::BrokerSessionRequired
        | ErrorCode::BrokerSessionExpired
        | ErrorCode::BrokerRequestNotSent
        | ErrorCode::BrokerBackendUnavailable => 3,
        ErrorCode::AuthMissingScope
        | ErrorCode::AuthTokenMissing
        | ErrorCode::AuthTokenInvalid
        | ErrorCode::AuthTokenExpired
        | ErrorCode::AuthInvalidIssuer
        | ErrorCode::AuthInvalidAudience
        | ErrorCode::AuthScopeNotAllowedInMvp
        | ErrorCode::AuditReadForbidden => 4,
        ErrorCode::BrokerRateLimited
        | ErrorCode::BrokerCapabilityUnavailable
        | ErrorCode::BrokerResponseInvalid => 5,
        ErrorCode::OutputUnsafe => 6,
        ErrorCode::ConfigInvalid
        | ErrorCode::ConfigMissingBrokerBaseUrl
        | ErrorCode::ConfigTlsBypassNonLocalhost
        | ErrorCode::ConfigWriteToolsForbidden
        | ErrorCode::ConfigRemoteMcpForbidden
        | ErrorCode::ConfigSidecarForbidden
        | ErrorCode::ConfigLiveTradingForbidden
        | ErrorCode::AuthLocalOnlyMvp => 7,
        _ => 1,
    }
}

#[cfg(test)]
mod operator_tests;
