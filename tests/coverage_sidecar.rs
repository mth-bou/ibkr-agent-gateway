#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    backend::{FakeBackend, FakeFixtureStore},
    domain::ErrorCode,
    sidecar::network::{config::DaemonSettings, daemon},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const TOKEN: &str = "synthetic-sidecar-role-credential-32bytes";

#[tokio::test]
async fn token_denial_is_terminal_at_handshake_poll_and_result_delivery() -> TestResult {
    for denied in ["session", "poll", "result"] {
        let server = MockServer::start().await;
        let settings: DaemonSettings = serde_json::from_value(json!({
            "enabled":true, "sidecar_id":"device","remote_instance_id":"instance",
            "relay_url":server.uri(), "sidecar_token_env":"LOCAL",
            "local_client_portal_base_url":"https://127.0.0.1:5000/",
            "max_concurrent_reads":1
        }))?;
        let proof = json!({"session_id":"fixture"});
        for (endpoint, body) in [
            ("session", proof.clone()),
            ("renew", proof),
            (
                "poll",
                json!({"request_id":"read","request":{"operation":"session_status"}}),
            ),
            ("result", json!(null)),
            ("disconnect", json!(null)),
        ] {
            let response = if endpoint == denied {
                ResponseTemplate::new(401)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"Ok":body}))
            };
            Mock::given(method("POST"))
                .and(path(format!("/v1/{endpoint}")))
                .respond_with(response)
                .mount(&server)
                .await;
        }
        let backend = Arc::new(FakeBackend::new(FakeFixtureStore::new(
            "tests/fixtures/cpapi",
        )));
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            daemon::run(settings, TOKEN, backend, std::future::pending()),
        )
        .await;
        assert!(
            result.is_ok(),
            "daemon retried after {denied} denied its credentials"
        );
        assert_eq!(
            result?.err().map(|e| e.code),
            Some(ErrorCode::AuthTokenInvalid)
        );
        let requests = server
            .received_requests()
            .await
            .ok_or("no requests captured")?;
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.url.path() == "/v1/session")
                .count(),
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn overload_and_transient_failures_are_retryable_without_a_json_body() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::network::http::WireClient;
    for status in [408, 429, 500, 503] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/broker"))
            .respond_with(ResponseTemplate::new(status).set_body_string("private backend status"))
            .expect(1)
            .mount(&server)
            .await;
        let client = WireClient::new(server.uri().parse()?, TOKEN)?;
        let error = client
            .post::<_, serde_json::Value>("v1/broker", &json!({"operation":"list_accounts"}))
            .await
            .err()
            .ok_or("false success")?;
        assert_eq!(error.code, ErrorCode::SidecarUnavailable, "{status}");
        assert!(error.retryable);
        assert!(!error.message.contains("private backend"));
    }
    Ok(())
}

#[tokio::test]
async fn revoke_requires_an_existing_durable_binding_and_never_creates_one() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::network::{
        config::RelaySettings, store::PairingStore,
    };
    let root = std::env::temp_dir().join(format!("ibkr-revoke-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let config = root.join("relay.json");
    let path = root.join("relay.sqlite");
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let mut settings = json!({
        "enabled":true, "sidecar_id":"device","remote_instance_id":"instance",
        "database_url":"sqlite::memory:", "sidecar_token_env":"LOCAL",
        "gateway_token_env":"GATEWAY","audit_key_env":"AUDIT"
    });
    let revoke = |value: &serde_json::Value| -> Result<_, Box<dyn std::error::Error>> {
        std::fs::write(&config, serde_json::to_vec(value)?)?;
        Ok(std::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .args(["sidecar", "revoke", "--settings"])
            .arg(&config)
            .output()?)
    };
    assert!(
        !revoke(&settings)?.status.success(),
        "temporary revocation reported as durable"
    );
    settings["database_url"] = json!(url);
    assert!(
        !revoke(&settings)?.status.success(),
        "missing database created"
    );
    assert!(!path.exists());
    let configured: RelaySettings = serde_json::from_value(settings.clone())?;
    let store = PairingStore::open(&configured).await?;
    settings["remote_instance_id"] = json!("typo");
    assert!(
        !revoke(&settings)?.status.success(),
        "unknown binding created"
    );
    store.require_active().await?;
    settings["remote_instance_id"] = json!("instance");
    for _ in 0..2 {
        let response = revoke(&settings)?;
        assert!(
            response.status.success(),
            "{}",
            String::from_utf8_lossy(&response.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&response.stdout)?["status"],
            "revoked"
        );
        assert_eq!(
            store.require_active().await.err().map(|e| e.code),
            Some(ErrorCode::SidecarPairingRequired)
        );
    }
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn gateway_sanitizes_raw_relay_reads_and_rejects_malformed_typed_replies() -> TestResult {
    use ibkr_agent_gateway::testing::{
        backend::IbkrBackend, domain::AccountId, sidecar::network::backend::RelayBackend,
    };
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/broker"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Ok":{"ok":"safe","authorization":"Bearer private-token","details":["/home/private-user/file"]}
        })))
        .expect(2).mount(&server).await;
    let backend = RelayBackend::new(server.uri().parse()?, TOKEN)?;
    let value = backend
        .account_summary(&AccountId::from_static("DU1234567"))
        .await?;
    assert_eq!(value["ok"], "safe");
    assert!(!value.to_string().contains("private-"));
    let error = backend
        .list_accounts()
        .await
        .err()
        .ok_or("malformed typed reply accepted")?;
    assert_eq!(error.code, ErrorCode::SidecarSessionInvalid);
    assert!(!error.message.contains("private-"));
    Ok(())
}
