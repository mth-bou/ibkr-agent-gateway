#![cfg(feature = "unstable-internal-test-support")]
use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    backend::{FakeBackend, FakeFixtureStore, IbkrBackend},
    sidecar::network::{
        backend::RelayBackend,
        config::{DaemonSettings, RelaySettings},
        daemon,
        http::WireClient,
        protocol::{Hello, ReadRequest, SessionProof},
        server::{self, RelayHub},
        store::PairingStore,
    },
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
const LOCAL: &str = "synthetic-local-role-credential-32bytes-abc";
const GATEWAY: &str = "synthetic-gateway-role-credential-32bytes-abc";
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn relay_settings(db: &str) -> Result<RelaySettings, Box<dyn std::error::Error>> {
    Ok(serde_json::from_value(
        json!({"enabled":true,"sidecar_id":"device-test","remote_instance_id":"instance-test","database_url":db,"audit_key_env":"unused","sidecar_token_env":"unused-local","gateway_token_env":"unused-gateway","heartbeat_timeout_seconds":4,"session_ttl_seconds":6,"max_pending_requests":32}),
    )?)
}
fn daemon_settings(url: &str) -> Result<DaemonSettings, Box<dyn std::error::Error>> {
    Ok(serde_json::from_value(
        json!({"enabled":true,"sidecar_id":"device-test","remote_instance_id":"instance-test","relay_url":url,"sidecar_token_env":"unused-local","local_client_portal_base_url":"https://127.0.0.1:5000/","heartbeat_interval_seconds":1,"max_concurrent_reads":32}),
    )?)
}
struct RelayTest {
    url: String,
    stop: oneshot::Sender<()>,
    server: JoinHandle<()>,
    hub: Arc<RelayHub>,
}
async fn start(
    listener: TcpListener,
    settings: RelaySettings,
) -> Result<RelayTest, Box<dyn std::error::Error>> {
    let url = format!("http://{}/", listener.local_addr()?);
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let hub = RelayHub::new(settings, LOCAL, GATEWAY, audit).await?;
    let app = server::router(hub.clone());
    let (stop, done) = oneshot::channel();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = done.await;
            })
            .await;
    });
    Ok(RelayTest {
        url,
        stop,
        server,
        hub,
    })
}
fn fake() -> Arc<dyn IbkrBackend> {
    Arc::new(FakeBackend::new(FakeFixtureStore::new(format!(
        "{}/tests/fixtures/cpapi",
        env!("CARGO_MANIFEST_DIR")
    ))))
}
async fn ready(backend: &RelayBackend) -> TestResult {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if backend.session_status().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}
#[tokio::test]
async fn reverse_network_relay_reads_concurrently_renews_and_shuts_down_cleanly() -> TestResult {
    let relay = start(
        TcpListener::bind("127.0.0.1:0").await?,
        relay_settings("sqlite::memory:")?,
    )
    .await?;
    let settings = daemon_settings(&relay.url)?;
    let (stop, done) = oneshot::channel();
    let daemon = tokio::spawn(daemon::run(settings, LOCAL, fake(), async {
        let _ = done.await;
    }));
    let backend = Arc::new(RelayBackend::new(url::Url::parse(&relay.url)?, GATEWAY)?);
    ready(&backend).await?;
    let started = std::time::Instant::now();
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..24 {
        let backend = backend.clone();
        jobs.spawn(async move { backend.list_accounts().await });
    }
    while let Some(result) = jobs.join_next().await {
        assert!(!result??.is_empty());
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "24 pooled concurrent reads exceeded local budget"
    );
    // More than the original lease TTL proves repeated authenticated renewal.
    tokio::time::sleep(Duration::from_millis(6500)).await;
    assert!(!backend.list_accounts().await?.is_empty());
    stop.send(()).map_err(|_| "daemon stopped early")?;
    tokio::time::timeout(Duration::from_secs(2), daemon).await???;
    assert!(backend.list_accounts().await.is_err());
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    Ok(())
}
#[tokio::test]
async fn auth_roles_json_limits_and_unsupported_operations_fail_before_dispatch() -> TestResult {
    let relay = start(
        TcpListener::bind("127.0.0.1:0").await?,
        relay_settings("sqlite::memory:")?,
    )
    .await?;
    let client = reqwest::Client::new();
    for (path, token) in [
        ("v1/broker", LOCAL),
        ("v1/session", GATEWAY),
        ("v1/session", "bad"),
    ] {
        let response = client
            .post(format!("{}{path}", relay.url))
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?;
        assert_eq!(response.status(), 401);
    }
    for body in [
        json!({"operation":"submit_live"}),
        json!({"operation":"list_accounts","authorization":"Bearer synthetic"}),
        json!({"operation":"search_contracts","query":"x".repeat(1025)}),
    ] {
        let response = client
            .post(format!("{}v1/broker", relay.url))
            .bearer_auth(GATEWAY)
            .json(&body)
            .send()
            .await?;
        assert_eq!(response.status(), 400);
    }
    let response = client
        .post(format!("{}v1/broker", relay.url))
        .bearer_auth(GATEWAY)
        .header("origin", "https://evil.test")
        .json(&json!({"operation":"list_accounts"}))
        .send()
        .await?;
    assert_eq!(response.status(), 400);
    let response = client
        .post(format!("{}v1/broker", relay.url))
        .bearer_auth(GATEWAY)
        .header("content-type", "application/json")
        .body("x".repeat(1024 * 1024 + 1))
        .send()
        .await?;
    assert_eq!(response.status(), 400);
    let response = client
        .get(format!("{}v1/session", relay.url))
        .send()
        .await?;
    assert_eq!(response.status(), 405);
    let wire = WireClient::new(url::Url::parse(&relay.url)?, LOCAL)?;
    assert!(
        wire.post::<_, Value>("https://evil.test/", &json!({}))
            .await
            .is_err()
    );
    assert!(
        wire.post::<_, Value>("v1/result", &"x".repeat(1024 * 1024 + 1))
            .await
            .is_err()
    );
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    Ok(())
}
#[tokio::test]
async fn revocation_persists_across_relay_restart_and_denies_a_connected_daemon() -> TestResult {
    let path = std::env::temp_dir().join(format!(
        "ibkr-sidecar-binding-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let db = format!("sqlite://{}?mode=rwc", path.display());
    let settings = relay_settings(&db)?;
    let relay = start(TcpListener::bind("127.0.0.1:0").await?, settings.clone()).await?;
    let wire = WireClient::new(url::Url::parse(&relay.url)?, LOCAL)?;
    let proof: SessionProof = wire
        .post(
            "v1/session",
            &Hello {
                sidecar_id: "device-test".into(),
                remote_instance_id: "instance-test".into(),
            },
        )
        .await?;
    PairingStore::open(&settings).await?.revoke().await?;
    assert!(
        wire.post::<_, SessionProof>("v1/renew", &proof)
            .await
            .is_err()
    );
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    let relay = start(TcpListener::bind("127.0.0.1:0").await?, settings).await?;
    let wire = WireClient::new(url::Url::parse(&relay.url)?, LOCAL)?;
    assert!(
        wire.post::<_, SessionProof>(
            "v1/session",
            &Hello {
                sidecar_id: "device-test".into(),
                remote_instance_id: "instance-test".into()
            }
        )
        .await
        .is_err()
    );
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    drop(relay.hub);
    let _ = std::fs::remove_file(path);
    Ok(())
}
#[tokio::test]
async fn daemon_reconnects_after_initial_network_outage_and_honors_shutdown_during_backoff()
-> TestResult {
    let reservation = TcpListener::bind("127.0.0.1:0").await?;
    let address = reservation.local_addr()?;
    drop(reservation);
    let settings = daemon_settings(&format!("http://{address}/"))?;
    let (stop, done) = oneshot::channel();
    let daemon = tokio::spawn(daemon::run(settings.clone(), LOCAL, fake(), async {
        let _ = done.await;
    }));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let relay = start(
        TcpListener::bind(address).await?,
        relay_settings("sqlite::memory:")?,
    )
    .await?;
    let backend = RelayBackend::new(url::Url::parse(&relay.url)?, GATEWAY)?;
    ready(&backend).await?;
    assert!(!backend.list_accounts().await?.is_empty());
    stop.send(()).map_err(|_| "daemon stopped early")?;
    daemon.await??;
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    let (stop, done) = oneshot::channel();
    let task = tokio::spawn(daemon::run(settings, LOCAL, fake(), async {
        let _ = done.await;
    }));
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.send(()).map_err(|_| "daemon stopped early")?;
    tokio::time::timeout(Duration::from_secs(1), task).await???;
    Ok(())
}
#[tokio::test]
async fn every_read_adapter_preserves_typed_results_through_the_reverse_tunnel() -> TestResult {
    use ibkr_agent_gateway::testing::domain::{
        AccountId, ContractId, HistoricalBarsRequest, OrdersHistoryRequest,
    };
    let relay = start(
        TcpListener::bind("127.0.0.1:0").await?,
        relay_settings("sqlite::memory:")?,
    )
    .await?;
    let (stop, done) = oneshot::channel();
    let task = tokio::spawn(daemon::run(
        daemon_settings(&relay.url)?,
        LOCAL,
        fake(),
        async {
            let _ = done.await;
        },
    ));
    let backend = RelayBackend::new(url::Url::parse(&relay.url)?, GATEWAY)?;
    ready(&backend).await?;
    let account = AccountId::from_static("DU1234567");
    let contract = ContractId::from_static("265598");
    backend.keepalive().await?;
    backend.list_accounts().await?;
    backend.account_summary(&account).await?;
    backend.portfolio_snapshot(&account).await?;
    backend.positions(&account).await?;
    backend.search_contracts("AAPL").await?;
    backend.resolve_contract("AAPL").await?;
    backend.market_snapshot(&contract).await?;
    backend
        .historical_bars(&HistoricalBarsRequest {
            contract_id: contract.clone(),
            duration: "1 D".into(),
            bar_size: "5 mins".into(),
            outside_regular_trading_hours: false,
        })
        .await?;
    backend.orders(&account).await?;
    backend.order_status(&account, "123").await?;
    backend.executions(&account).await?;
    backend.pnl_daily(&account).await?;
    backend.pnl_realtime(&account).await?;
    backend
        .orders_history(&OrdersHistoryRequest {
            account_id: account.clone(),
            from: None,
            to: None,
            status: None,
            limit: 10,
        })
        .await?;
    backend.account_metadata(&account).await?;
    backend.options_chain("AAPL").await?;
    backend.option_greeks(&contract).await?;
    backend.market_depth(&contract).await?;
    backend.scanner_run("TOP_PERC_GAIN").await?;
    backend.news_list("AAPL").await?;
    backend.news_article("article-1").await?;
    backend.fundamentals_get("AAPL").await?;
    backend.market_session("NASDAQ").await?;
    backend.market_holidays("NASDAQ").await?;
    backend.currency_rate("USD", "EUR").await?;
    backend.transfer_history(&account).await?;
    let invalid = ReadRequest::SearchContracts {
        query: "Bearer fake-token".into(),
    };
    assert!(relay.hub.dispatch(invalid).await.is_err());
    stop.send(()).map_err(|_| "daemon stopped")?;
    task.await??;
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    Ok(())
}
#[tokio::test]
async fn real_mcp_stdio_uses_relay_backend_and_keeps_credentials_out_of_output() -> TestResult {
    let relay = start(
        TcpListener::bind("127.0.0.1:0").await?,
        relay_settings("sqlite::memory:")?,
    )
    .await?;
    let (stop, done) = oneshot::channel();
    let task = tokio::spawn(daemon::run(
        daemon_settings(&relay.url)?,
        LOCAL,
        fake(),
        async {
            let _ = done.await;
        },
    ));
    let backend = RelayBackend::new(url::Url::parse(&relay.url)?, GATEWAY)?;
    ready(&backend).await?;
    let root = std::env::temp_dir().join(format!("ibkr-sidecar-mcp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let config = root.join("gateway.yaml");
    std::fs::write(
        &config,
        format!(
            "broker:\n  backend: sidecar_relay\n  base_url: {}\nauth:\n  enabled_scopes: [ibkr:health:read,ibkr:accounts:read]\naudit:\n  sqlite_path: {}\n  hmac_secret_env: SIDECAR_MCP_AUDIT_KEY\nsafety: {{}}\n",
            relay.url,
            root.join("audit.sqlite3").display()
        ),
    )?;
    let output=tokio::task::spawn_blocking(move||->Result<_,std::io::Error>{
  use std::{io::Write,process::{Command,Stdio}};
  let mut child=Command::new(env!("CARGO_BIN_EXE_ibkr-agent")).args(["--config",config.to_str().unwrap_or_default(),"mcp","serve","--transport","stdio"])
   .env("IBKR_RELAY_GATEWAY_TOKEN",GATEWAY).env("SIDECAR_MCP_AUDIT_KEY","synthetic-stable-audit-key-32-bytes").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
  let request=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_accounts_list","arguments":{}}});
  if let Some(mut stdin)=child.stdin.take(){writeln!(stdin,"{request}")?;}child.wait_with_output()
 }).await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert!(!value["result"]["isError"].as_bool().unwrap_or(false));
    assert!(
        value["result"]["structuredContent"]["data"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    );
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(LOCAL));
        assert!(!text.contains(GATEWAY));
    }
    stop.send(()).map_err(|_| "daemon stopped")?;
    task.await??;
    relay.stop.send(()).map_err(|_| "server stopped")?;
    relay.server.await?;
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}
#[tokio::test]
async fn missing_local_manual_login_is_reported_without_dispatching_account_reads() -> TestResult {
    let root = std::env::temp_dir().join(format!("ibkr-sidecar-login-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    std::fs::copy(
        format!(
            "{}/tests/fixtures/cpapi/session_required.json",
            env!("CARGO_MANIFEST_DIR")
        ),
        root.join("session_status.json"),
    )?;
    // Fake session status reads the explicit configured fixture name.
    std::fs::copy(
        root.join("session_status.json"),
        root.join("session_status_usable.json"),
    )?;
    let backend = FakeBackend::new(FakeFixtureStore::new(&root));
    let result = ReadRequest::ListAccounts {}.execute(&backend).await;
    assert_eq!(
        result.err().ok_or("expected manual login refusal")?.code,
        ibkr_agent_gateway::testing::domain::ErrorCode::BrokerSessionRequired
    );
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn real_sidecar_cli_processes_bridge_cpapi_and_exit_cleanly_on_sigterm() -> TestResult {
    use std::process::{Child, Command, Stdio};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    struct Guard(Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    async fn terminate(child: &mut Guard) -> TestResult {
        assert!(
            Command::new("kill")
                .args(["-TERM", &child.0.id().to_string()])
                .status()?
                .success()
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(status) = child.0.try_wait()? {
                    assert!(status.success(), "daemon exited with {status}");
                    return Ok::<(), std::io::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        Ok(())
    }
    let broker = MockServer::start().await;
    for (verb, endpoint, body) in [
        (
            "POST",
            "/iserver/auth/status",
            json!({"authenticated":true,"connected":true,"competing":false}),
        ),
        (
            "POST",
            "/tickle",
            json!({"iserver":{"authStatus":{"authenticated":true,"connected":true}}}),
        ),
        (
            "GET",
            "/portfolio/accounts",
            json!([{"accountId":"DU1234567","currency":"USD"}]),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&broker)
            .await;
    }
    let root = std::env::temp_dir().join(format!("ibkr-sidecar-process-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let reservation = TcpListener::bind("127.0.0.1:0").await?;
    let address = reservation.local_addr()?;
    drop(reservation);
    let mut settings = relay_settings(&format!(
        "sqlite://{}?mode=rwc",
        root.join("relay.sqlite").display()
    ))?;
    settings.bind_address = address;
    settings.audit_key_env = "PROCESS_AUDIT_KEY".into();
    settings.sidecar_token_env = "PROCESS_SIDECAR_TOKEN".into();
    settings.gateway_token_env = "PROCESS_GATEWAY_TOKEN".into();
    let config = root.join("relay.json");
    std::fs::write(
        &config,
        serde_json::to_string(&settings_as_json(&settings))?,
    )?;
    let mut daemon_config = serde_json::to_value(
        json!({"enabled":true,"sidecar_id":"device-test","remote_instance_id":"instance-test","relay_url":format!("http://{address}/"),"sidecar_token_env":"PROCESS_SIDECAR_TOKEN","local_client_portal_base_url":format!("{}/",broker.uri()),"verify_broker_tls":false,"heartbeat_interval_seconds":1}),
    )?;
    daemon_config["max_concurrent_reads"] = json!(4);
    let daemon_path = root.join("daemon.json");
    std::fs::write(&daemon_path, daemon_config.to_string())?;
    let base = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        cmd.env("PROCESS_SIDECAR_TOKEN", LOCAL)
            .env("PROCESS_GATEWAY_TOKEN", GATEWAY)
            .env("PROCESS_AUDIT_KEY", "synthetic-process-audit-key-32-bytes")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let mut relay = Guard(
        base()
            .args([
                "sidecar",
                "serve",
                "--settings",
                config.to_str().unwrap_or_default(),
            ])
            .spawn()?,
    );
    let mut daemon = Guard(
        base()
            .args([
                "sidecar",
                "run",
                "--settings",
                daemon_path.to_str().unwrap_or_default(),
            ])
            .spawn()?,
    );
    let backend = RelayBackend::new(url::Url::parse(&format!("http://{address}/"))?, GATEWAY)?;
    ready(&backend).await?;
    assert_eq!(
        backend.list_accounts().await?[0].account_id.as_str(),
        "DU1234567"
    );
    terminate(&mut relay).await?;
    relay = Guard(
        base()
            .args([
                "sidecar",
                "serve",
                "--settings",
                config.to_str().unwrap_or_default(),
            ])
            .spawn()?,
    );
    ready(&backend).await?;
    assert_eq!(
        backend.list_accounts().await?[0].account_id.as_str(),
        "DU1234567"
    );
    terminate(&mut daemon).await?;
    assert!(backend.list_accounts().await.is_err());
    terminate(&mut relay).await?;
    let revoke = base()
        .args([
            "sidecar",
            "revoke",
            "--settings",
            config.to_str().unwrap_or_default(),
        ])
        .output()?;
    assert!(revoke.status.success());
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}
#[cfg(unix)]
fn settings_as_json(s: &RelaySettings) -> Value {
    json!({"enabled":s.enabled,"sidecar_id":s.sidecar_id,"remote_instance_id":s.remote_instance_id,"database_url":s.database_url,"audit_key_env":s.audit_key_env,"sidecar_token_env":s.sidecar_token_env,"gateway_token_env":s.gateway_token_env,"bind_address":s.bind_address.to_string(),"heartbeat_timeout_seconds":s.heartbeat_timeout_seconds,"session_ttl_seconds":s.session_ttl_seconds,"max_pending_requests":s.max_pending_requests})
}

#[tokio::test]
async fn relay_client_refuses_redirects_non_success_ok_and_oversized_or_malformed_responses()
-> TestResult {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    for (status, body) in [
        (206, json!({"Ok":{}})),
        (202, json!({"Ok":{}})),
        (302, json!({"Ok":{}})),
        (500, json!({"Ok":{}})),
        (200, json!({"Ok":"x".repeat(1024*1024+1)})),
        (200, json!({"unexpected":true})),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/session"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let wire = WireClient::new(url::Url::parse(&format!("{}/", server.uri()))?, LOCAL)?;
        assert!(
            wire.post::<_, Value>("v1/session", &json!({}))
                .await
                .is_err(),
            "HTTP status {status} accepted a false success"
        );
    }
    let server = MockServer::start().await;
    let error = ibkr_agent_gateway::testing::domain::GatewayError::new(
        ibkr_agent_gateway::testing::domain::ErrorCode::BrokerSessionRequired,
        "Bearer synthetic-credential",
        false,
        Some("/home/synthetic/private".into()),
    );
    Mock::given(method("POST"))
        .and(path("/v1/session"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"Err":error})))
        .mount(&server)
        .await;
    let wire = WireClient::new(url::Url::parse(&format!("{}/", server.uri()))?, LOCAL)?;
    let error = wire
        .post::<_, Value>("v1/session", &json!({}))
        .await
        .err()
        .ok_or("broker error ignored")?;
    assert_eq!(error.message, "[REDACTED]");
    assert_eq!(error.user_action.as_deref(), Some("[REDACTED]"));
    Ok(())
}
