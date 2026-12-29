use ibkr_agent_gateway::testing::backend::{FakeBackend, FakeFixtureStore, IbkrBackend};
use ibkr_agent_gateway::testing::domain::{BrokerBackendKind, BrokerSessionVisibility};

#[tokio::test]
async fn fake_backend_returns_usable_status() -> Result<(), Box<dyn std::error::Error>> {
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    let status = backend.session_status().await?;

    assert_eq!(status.backend, BrokerBackendKind::Fake);
    assert_eq!(status.status, BrokerSessionVisibility::Usable);
    assert!(status.user_action.is_none());
    Ok(())
}

#[test]
fn backend_configuration_keeps_private_paths_out_of_diagnostics()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        audit::AuditHmacKey,
        backend::{BackendFactoryConfig, create_backend},
        domain::ErrorCode,
    };
    let config = BackendFactoryConfig {
        backend: BrokerBackendKind::ClientPortalGateway,
        fixture_root: "private-fixtures".into(),
        client_portal_base_url: None,
        verify_tls: true,
        audit_hmac_key: std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    };
    let diagnostics = format!("{config:?}");
    assert!(!diagnostics.contains("private-fixtures"));
    assert!(!diagnostics.contains("audit_hmac_key"));
    assert!(diagnostics.contains("ClientPortalGateway"));
    let error = create_backend(config)
        .err()
        .ok_or("unconfigured client accepted")?;
    assert_eq!(error.code, ErrorCode::ConfigMissingBrokerBaseUrl);
    assert!(!error.retryable);
    Ok(())
}

#[test]
fn a_relay_cannot_relabel_old_or_missing_quotes_as_fresh() -> Result<(), Box<dyn std::error::Error>>
{
    use ibkr_agent_gateway::testing::{
        backend::market_data_policy::apply_snapshot_policy,
        domain::{ErrorCode, MarketDataPolicy, MarketDataStatus, MarketSnapshot},
    };
    let mut quote: MarketSnapshot =
        serde_json::from_str(include_str!("fixtures/cpapi/market_snapshot_live.json"))?;
    let policy = MarketDataPolicy {
        allow_delayed: true,
        ..Default::default()
    };
    let now = quote.received_at;
    quote.data_status = MarketDataStatus::Unavailable;
    let error = apply_snapshot_policy(&policy, &mut quote, now)
        .err()
        .ok_or("missing quote accepted")?;
    assert_eq!(error.code, ErrorCode::MarketDataUnavailable);
    assert!(error.retryable);
    quote.data_status = MarketDataStatus::Delayed;
    quote.staleness_seconds = policy.max_snapshot_age_seconds + 1;
    apply_snapshot_policy(&policy, &mut quote, now)?;
    apply_snapshot_policy(&policy, &mut quote, now)?;
    assert_eq!(quote.data_status, MarketDataStatus::Stale);
    assert_eq!(quote.warnings.len(), 1);
    Ok(())
}
