use ibkr_agent_gateway::prelude::*;
use url::Url;

#[tokio::test]
async fn public_gateway_fake_backend_session_and_accounts_work() -> Result<(), GatewayError> {
    let gateway = Gateway::new(GatewayConfig::fake_local())?;

    let status = gateway.session_status().await?;
    assert_eq!(status.backend, BrokerBackendKind::Fake);
    assert_eq!(status.status, BrokerSessionVisibility::Usable);

    let accounts = gateway.list_accounts().await?;
    assert!(!accounts.is_empty());

    let contracts = gateway.search_contracts("AAPL").await?;
    assert!(contracts.iter().any(|contract| contract.is_unique_match));

    Ok(())
}

#[test]
fn public_gateway_rejects_loopback_tls_bypass() -> Result<(), Box<dyn std::error::Error>> {
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        let url = Url::parse(&format!("https://{host}:5000/v1/api"))?;
        let error = Gateway::new(GatewayConfig::client_portal(url).with_verify_tls(false))
            .err()
            .ok_or("loopback TLS bypass accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }
    Ok(())
}

#[test]
fn public_gateway_rejects_remote_tls_bypass() -> Result<(), Box<dyn std::error::Error>> {
    let url = Url::parse("https://broker.example.com/v1/api")?;
    let Err(error) = Gateway::new(GatewayConfig::client_portal(url).with_verify_tls(false)) else {
        unreachable!("Remote TLS bypass must be refused");
    };

    assert_eq!(error.code, ErrorCode::ConfigTlsBypassNonLocalhost);
    Ok(())
}

#[test]
fn public_order_adapters_can_bind_an_approval_to_a_target() -> Result<(), Box<dyn std::error::Error>>
{
    use ibkr_agent_gateway::orders::{ApprovalPurpose, LiveModifyReceipt, OrderModifyFields};
    let target = BrokerOrderId::from_static("123");
    let purpose = ApprovalPurpose::LiveModify(target.clone());
    let receipt = LiveModifyReceipt {
        broker_order_id: target,
        accepted: true,
        broker_status: Some("Submitted".into()),
    };
    let fields: OrderModifyFields =
        serde_json::from_value(serde_json::json!({"time_in_force":"day"}))?;
    assert!(fields.has_changes());
    assert_eq!(
        purpose,
        ApprovalPurpose::LiveModify(receipt.broker_order_id)
    );
    Ok(())
}

#[test]
fn gateway_configuration_debug_omits_paths_and_url_secrets()
-> Result<(), Box<dyn std::error::Error>> {
    let url = Url::parse(
        "https://private-name:private-pass@broker.example/private-path?key=private-value",
    )?;
    for config in [
        GatewayConfig::client_portal(url.clone()),
        GatewayConfig::sidecar_relay(url),
        GatewayConfig::fake_with_fixture_root("private-fixtures"),
    ] {
        assert!(!format!("{config:?}").contains("private-"));
    }
    Ok(())
}

#[tokio::test]
async fn gateway_keeps_the_operator_key_and_uses_an_isolated_default()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::audit::AuditHmacKey;
    let key = AuditHmacKey::new(vec![77; 32])?;
    let gateway = Gateway::new(GatewayConfig::default().with_audit_hmac_key(key.clone()))?;
    assert_eq!(gateway.config().audit_hmac_key.as_deref(), Some(&key));
    assert_ne!(
        gateway.config(),
        Gateway::new(GatewayConfig::default())?.config()
    );
    assert!(!format!("{gateway:?}").contains("77"));
    let status = gateway.keepalive().await?;
    assert_eq!(status.status, BrokerSessionVisibility::Usable);
    assert!(status.last_keepalive_at.is_some());
    let relay = GatewayConfig::sidecar_relay(Url::parse("https://relay.example")?);
    assert_eq!(relay.backend, BrokerBackendKind::SidecarRelay);
    assert!(relay.verify_tls);
    assert!(Gateway::new(relay.with_verify_tls(false)).is_err());
    Ok(())
}
