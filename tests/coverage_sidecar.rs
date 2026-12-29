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
