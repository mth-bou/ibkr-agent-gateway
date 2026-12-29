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

fn daemon_settings(server: &MockServer) -> serde_json::Result<DaemonSettings> {
    serde_json::from_value(json!({
        "enabled":true, "sidecar_id":"device","remote_instance_id":"instance",
        "relay_url":server.uri(), "sidecar_token_env":"LOCAL",
        "local_client_portal_base_url":"https://127.0.0.1:5000/",
        "max_concurrent_reads":1
    }))
}

#[tokio::test]
async fn daemon_checks_configuration_and_credentials_before_handshake() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::network::http::WireClient;
    let server = MockServer::start().await;
    for (enabled, token) in [(false, TOKEN), (true, "short")] {
        let mut settings = daemon_settings(&server)?;
        settings.enabled = enabled;
        let backend = Arc::new(FakeBackend::new(FakeFixtureStore::new(
            "tests/fixtures/cpapi",
        )));
        let denied = daemon::run(settings, token, backend, std::future::ready(())).await;
        assert_eq!(
            denied.err().map(|error| error.code),
            Some(ErrorCode::ConfigInvalid)
        );
    }
    let unsupported = WireClient::new(format!("{}/private/", server.uri()).parse()?, TOKEN);
    assert_eq!(
        unsupported.err().map(|error| error.code),
        Some(ErrorCode::ConfigInvalid)
    );
    assert!(
        server
            .received_requests()
            .await
            .ok_or("no history")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn daemon_shutdown_interrupts_an_unanswered_handshake() -> TestResult {
    let server = MockServer::start().await;
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    Mock::given(method("POST"))
        .and(path("/v1/session"))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(503).set_delay(Duration::from_secs(10))
        })
        .expect(1)
        .mount(&server)
        .await;
    let backend = Arc::new(FakeBackend::new(FakeFixtureStore::new(
        "tests/fixtures/cpapi",
    )));
    tokio::time::timeout(
        Duration::from_secs(2),
        daemon::run(
            daemon_settings(&server)?,
            TOKEN,
            backend,
            started.notified(),
        ),
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn token_denial_is_terminal_at_handshake_renewal_poll_and_result_delivery() -> TestResult {
    for denied in ["session", "renew", "poll", "result"] {
        let server = MockServer::start().await;
        let settings = daemon_settings(&server)?;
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
            } else if endpoint == "poll" && denied == "renew" {
                ResponseTemplate::new(200)
                    .set_body_json(json!({"Ok":null}))
                    .set_delay(Duration::from_secs(3))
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

#[test]
fn malformed_identity_sessions_and_configuration_are_refused() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::{
        SidecarId, SidecarIdentity, create_relay_session,
        network::config::{load, secret},
        require_available_session,
    };
    assert!(SidecarId::from_string(" ").is_none());
    assert!(SidecarIdentity::new(String::from(" "), None).is_err());
    let id = SidecarId::default();
    assert!(id.as_str().starts_with("sidecar-"));
    let session = create_relay_session(id, "remote-instance", 300);
    let earlier = session.heartbeat_at - time::Duration::SECOND;
    assert_eq!(
        require_available_session(Some(&session), earlier)
            .err()
            .map(|e| e.code),
        Some(ErrorCode::SidecarUnavailable)
    );
    let absent = format!("MISSING_SIDECAR_KEY_{}", uuid::Uuid::new_v4().simple());
    let missing = secret(&absent).err().ok_or("missing secret accepted")?;
    assert_eq!(missing.code, ErrorCode::ConfigInvalid);
    assert!(!missing.message.contains(&absent));
    let path = std::env::temp_dir().join(format!("{absent}.yaml"));
    let invalid = load::<DaemonSettings>(&path)
        .err()
        .ok_or("missing config accepted")?;
    assert_eq!(invalid.code, ErrorCode::ConfigInvalid);
    assert!(!invalid.message.contains(&absent));
    Ok(())
}

#[tokio::test]
async fn relay_rejects_non_json_keys_and_incomplete_or_unbounded_streams() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::network::http::{MAX_BODY, WireClient};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let malformed = std::collections::BTreeMap::from([(vec![1, 2], true)]);
    let wire = WireClient::new("http://127.0.0.1:1/".parse()?, TOKEN)?;
    let error = wire
        .post::<_, ()>("v1/broker", &malformed)
        .await
        .err()
        .ok_or("bad payload accepted")?;
    assert_eq!(error.code, ErrorCode::SidecarSessionInvalid);
    for (chunked, expected) in [
        (true, ErrorCode::SidecarSessionInvalid),
        (false, ErrorCode::SidecarUnavailable),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let wire = WireClient::new(
            format!("http://{}/", listener.local_addr()?).parse()?,
            TOKEN,
        )?;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut request = [0u8; 4096];
            let mut size = 0;
            while !request[..size].ends_with(b"\r\n\r\n{}") {
                let count = stream.read(&mut request[size..]).await?;
                assert!(count > 0, "missing relay POST body");
                size += count;
            }
            if chunked {
                let count = MAX_BODY + 1;
                let header =
                    format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{count:x}\r\n");
                stream.write_all(header.as_bytes()).await?;
                stream.write_all(&vec![b'x'; count]).await?;
                let _ = stream.write_all(b"\r\n0\r\n\r\n").await;
            } else {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\n\r\n{}")
                    .await?;
            }
            let _ = stream.shutdown().await;
            Ok::<_, std::io::Error>(())
        });
        let outcome = wire.post::<_, ()>("v1/broker", &json!({})).await;
        server.await??;
        assert_eq!(outcome.err().map(|e| e.code), Some(expected));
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
async fn relay_startup_refuses_shared_credentials_and_an_occupied_port() -> TestResult {
    let root = std::env::temp_dir().join(format!("ibkr-start-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let config = root.join("relay.json");
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let settings = json!({
        "enabled":true, "sidecar_id":"device","remote_instance_id":"instance",
        "database_url":format!("sqlite://{}?mode=rwc", root.join("relay.sqlite").display()),
        "sidecar_token_env":"LOCAL", "gateway_token_env":"GATEWAY","audit_key_env":"AUDIT",
        "bind_address":occupied.local_addr()?.to_string()
    });
    std::fs::write(&config, serde_json::to_vec(&settings)?)?;
    for (gateway_token, expected) in [
        (TOKEN, "CONFIG_INVALID"),
        (
            "synthetic-gateway-token-for-local-test",
            "SIDECAR_UNAVAILABLE",
        ),
    ] {
        let output = tokio::time::timeout(
            Duration::from_secs(8),
            tokio::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
                .args(["--json", "sidecar", "serve", "--settings"])
                .arg(&config)
                .env("AUDIT", "synthetic-audit-key-for-local-test")
                .env("LOCAL", TOKEN)
                .env("GATEWAY", gateway_token)
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        assert!(!output.status.success());
        let diagnostics = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(diagnostics.contains(expected), "{diagnostics}");
        assert!(!diagnostics.contains("synthetic-"));
    }
    std::fs::remove_dir_all(root)?;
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
