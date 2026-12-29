//! Permission presets for local clients. Explicit scope lists remain supported.
use crate::internal::auth::{
    ACCOUNTS_READ, HEALTH_READ, LIVE_SCOPES, MARKETDATA_READ, ORDERS_READ, PAPER_SCOPES,
    PORTFOLIO_READ, POSITIONS_READ, PREVIEW_SCOPES, ScopeSet,
};
use crate::internal::domain::GatewayError;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    /// Account discovery, positions, portfolio and session checks.
    #[default]
    ReadOnly,
    /// Also allow market data, order history and non-executable previews.
    Research,
    /// Add paper-only workflows when enabled by the operator.
    Paper,
    /// Prepare live workflows. Write permissions require enabled live settings.
    Live,
}

impl Profile {
    pub(super) fn scopes(
        self,
        paper_enabled: bool,
        live_enabled: bool,
    ) -> Result<ScopeSet, GatewayError> {
        let mut scopes = vec![HEALTH_READ, ACCOUNTS_READ, POSITIONS_READ, PORTFOLIO_READ];
        if self != Self::ReadOnly {
            scopes.extend([MARKETDATA_READ, ORDERS_READ]);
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
