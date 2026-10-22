//! Backend factory.

use super::{ClientPortalBackend, FakeBackend, FakeFixtureStore, IbkrBackend};
use crate::internal::audit::AuditHmacKey;
use crate::internal::cpapi::ClientPortalClient;
use crate::internal::domain::{BrokerBackendKind, ErrorCode, GatewayError};
use std::path::PathBuf;
use std::sync::Arc;
use url::Url;

/// Backend factory input.
#[derive(Clone, Debug)]
pub struct BackendFactoryConfig {
    /// Backend kind.
    pub backend: BrokerBackendKind,
    /// Fixture root for fake backend.
    pub fixture_root: PathBuf,
    /// Client Portal Gateway base URL.
    pub client_portal_base_url: Option<Url>,
    /// Whether TLS is verified.
    pub verify_tls: bool,
    /// Key used to HMAC account identifiers in audit records.
    pub audit_hmac_key: Arc<AuditHmacKey>,
}

/// Creates a boxed backend from configuration.
pub fn create_backend(config: BackendFactoryConfig) -> Result<Box<dyn IbkrBackend>, GatewayError> {
    create_backend_with_market_policy(config, crate::internal::domain::MarketDataPolicy::default())
}

/// Creates a backend with operator-owned market-data read rules.
pub fn create_backend_with_market_policy(
    config: BackendFactoryConfig,
    policy: crate::internal::domain::MarketDataPolicy,
) -> Result<Box<dyn IbkrBackend>, GatewayError> {
    crate::internal::config::validate_market_data_policy(&policy)?;
    let inner: Box<dyn IbkrBackend> =
        match config.backend {
            BrokerBackendKind::Fake => Ok::<Box<dyn IbkrBackend>, GatewayError>(Box::new(
                FakeBackend::new(FakeFixtureStore::new(config.fixture_root)),
            )),
            BrokerBackendKind::SidecarRelay => {
                let url = config
                    .client_portal_base_url
                    .ok_or_else(crate::internal::sidecar::network::config::configuration_error)?;
                if !config.verify_tls {
                    return Err(crate::internal::sidecar::network::config::configuration_error());
                }
                let token =
                    crate::internal::sidecar::network::config::secret("IBKR_RELAY_GATEWAY_TOKEN")?;
                Ok(Box::new(
                    crate::internal::sidecar::network::backend::RelayBackend::new(url, &token)?,
                ) as Box<dyn IbkrBackend>)
            }
            BrokerBackendKind::ClientPortalGateway => {
                let Some(base_url) = config.client_portal_base_url else {
                    return Err(GatewayError::new(
                        ErrorCode::ConfigMissingBrokerBaseUrl,
                        "Client Portal Gateway base URL is required",
                        false,
                        Some("Configure broker.client_portal_gateway.base_url".to_string()),
                    ));
                };
                Ok::<Box<dyn IbkrBackend>, GatewayError>(Box::new(ClientPortalBackend::new(
                    ClientPortalClient::new(base_url, config.verify_tls)?,
                    config.audit_hmac_key,
                )))
            }
        }?;
    Ok(Box::new(super::policy::PolicyBackend { inner, policy }))
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    #[tokio::test]
    async fn factory_applies_read_policy_before_returning_market_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = BackendFactoryConfig {
            backend: BrokerBackendKind::Fake,
            fixture_root: PathBuf::from("tests/fixtures/cpapi"),
            client_portal_base_url: None,
            verify_tls: true,
            audit_hmac_key: Arc::new(AuditHmacKey::ephemeral()?),
        };
        let backend = create_backend_with_market_policy(
            config,
            crate::internal::domain::MarketDataPolicy {
                stale_policy: crate::internal::domain::StalePolicy::Refuse,
                ..Default::default()
            },
        )?;
        let result = backend
            .market_snapshot(&crate::internal::domain::ContractId::from_static("265598"))
            .await;
        assert_eq!(
            result.err().map(|error| error.code),
            Some(ErrorCode::MarketDataStale)
        );
        assert!(!backend.list_accounts().await?.is_empty());
        Ok(())
    }
}
