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
