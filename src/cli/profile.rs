//! Permission presets for local clients. Explicit scope lists remain supported.
use crate::internal::auth::{
    ACCOUNTS_READ, HEALTH_READ, LIVE_SCOPES, MARKETDATA_READ, OPTIONS_READ, ORDERS_READ,
    PAPER_SCOPES, PORTFOLIO_READ, POSITIONS_READ, PREVIEW_SCOPES, ScopeSet, TRANSACTIONS_READ,
};
use crate::internal::domain::{BrokerBackendKind, ErrorCode, GatewayError};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(super) const CONFIG_FILE: &str = "gateway.json";

pub(super) fn home_directory() -> Result<PathBuf, GatewayError> {
    std::env::home_dir()
        .filter(|home| home.is_absolute())
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Cannot determine a home directory",
                false,
                Some("Specify an explicit directory or configuration file".into()),
            )
        })
}

pub(super) fn default_directory() -> Result<PathBuf, GatewayError> {
    Ok(home_directory()?.join(".ibkr-agent"))
}

pub(super) fn installed_config() -> Result<Option<PathBuf>, GatewayError> {
    let directory = default_directory()?;
    match std::fs::symlink_metadata(&directory) {
        Ok(_) => Ok(Some(directory.join(CONFIG_FILE))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Cannot access the local gateway profile",
            false,
            Some("Check profile permissions or pass --config".into()),
        )),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    /// Account discovery, positions, portfolio and session checks.
    #[default]
    ReadOnly,
    /// Include market, option, order and transaction reads and non-executable previews.
    Research,
    /// Add paper-only workflows when enabled by the operator.
    Paper,
    /// Prepare live workflows. Write permissions require enabled live settings.
    Live,
}

/// Launch options used by generated clients. These never enable a writer at runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StdioMode {
    Standard,
    Simulation,
    BrokerPaper,
    RefuseLive,
}

impl Profile {
    pub(super) fn stdio_mode(self, backend: BrokerBackendKind) -> StdioMode {
        match (self, backend) {
            (Self::Paper, BrokerBackendKind::Fake) => StdioMode::Simulation,
            (Self::Paper, BrokerBackendKind::ClientPortalGateway) => StdioMode::BrokerPaper,
            (Self::Live, _) => StdioMode::RefuseLive,
            _ => StdioMode::Standard,
        }
    }

    pub(super) fn scopes(
        self,
        paper_enabled: bool,
        live_enabled: bool,
    ) -> Result<ScopeSet, GatewayError> {
        let mut scopes = vec![HEALTH_READ, ACCOUNTS_READ, POSITIONS_READ, PORTFOLIO_READ];
        if self != Self::ReadOnly {
            scopes.extend([
                MARKETDATA_READ,
                ORDERS_READ,
                OPTIONS_READ,
                TRANSACTIONS_READ,
            ]);
            scopes.extend_from_slice(PREVIEW_SCOPES);
        }
        match self {
            Self::Paper if paper_enabled => scopes.extend_from_slice(PAPER_SCOPES),
            Self::Live if live_enabled => scopes.extend_from_slice(LIVE_SCOPES),
            _ => {}
        }
        ScopeSet::local_with_live(scopes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::auth::{AUDIT_EXPORT, ORDERS_PREVIEW};

    #[test]
    fn presets_keep_paper_live_and_audit_permissions_separate() -> Result<(), GatewayError> {
        for profile in Profile::value_variants() {
            for enabled in [false, true] {
                let scopes = profile.scopes(enabled, enabled)?;
                assert!(scopes.contains(HEALTH_READ));
                assert!(scopes.contains(POSITIONS_READ));
                assert!(!scopes.contains(AUDIT_EXPORT));
                for scope in [OPTIONS_READ, TRANSACTIONS_READ] {
                    assert_eq!(scopes.contains(scope), *profile != Profile::ReadOnly);
                }
                assert_eq!(
                    scopes.contains(ORDERS_PREVIEW),
                    *profile != Profile::ReadOnly
                );
                for scope in PAPER_SCOPES {
                    assert_eq!(
                        scopes.contains(scope),
                        enabled && *profile == Profile::Paper
                    );
                }
                for scope in LIVE_SCOPES {
                    assert_eq!(scopes.contains(scope), enabled && *profile == Profile::Live);
                }
            }
        }
        Ok(())
    }
}
