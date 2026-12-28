//! Regression scenarios for broker reads, deployment validation and offline replay.
#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    audit::{
        AuditDecision, AuditEvent, AuditEventType, AuditHmacKey, AuditResultStatus, ReplayCase,
        SecretScanExpectation, replay_case,
    },
    auth::{HEALTH_READ, ScopeSet},
    backend::{
        BackendFactoryConfig, ClientPortalBackend, FakeBackend, FakeFixtureStore, IbkrBackend,
        create_backend,
    },
    config::*,
    cpapi::ClientPortalClient,
    domain::*,
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
use time::OffsetDateTime;
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};
type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn response(server: &MockServer, verb: &str, endpoint: &str, value: serde_json::Value) {
    Mock::given(method(verb))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(200).set_body_json(value))
        .mount(server)
        .await;
}
fn account() -> AccountId {
    AccountId::from_static("DU123")
}
fn contract() -> ContractId {
    ContractId::from_static("265598")
}
fn history() -> OrdersHistoryRequest {
    OrdersHistoryRequest {
        account_id: account(),
        from: None,
        to: None,
        status: None,
        limit: 10,
    }
}
fn unavailable<T>(result: Result<T, GatewayError>) -> TestResult {
    assert_eq!(
        result.err().ok_or("unsupported capability succeeded")?.code,
        ErrorCode::BrokerCapabilityUnavailable
    );
    Ok(())
}

#[tokio::test]
async fn client_portal_backend_maps_every_supported_read_and_refuses_unimplemented_capabilities()
-> TestResult {
    let server = MockServer::start().await;
    response(
        &server,
        "POST",
        "/iserver/auth/status",
        json!({"authenticated":true,"connected":true,"competing":false}),
    )
    .await;
    response(
        &server,
        "POST",
        "/tickle",
        json!({"iserver":{"authStatus":{"authenticated":true,"connected":true,"competing":false}}}),
    )
    .await;
    response(
        &server,
        "GET",
        "/portfolio/accounts",
        json!([{"accountId":"DU123","currency":"USD","accountAlias":"paper fixture"}]),
    )
    .await;
    response(
        &server,
        "GET",
        "/portfolio/DU123/summary",
        json!({"netliquidation":{"amount":100,"currency":"USD"}}),
    )
    .await;
    response(
        &server,
        "GET",
        "/portfolio/DU123/positions/0",
        json!([{"conid":265598,"position":1}]),
    )
    .await;
    response(&server,"GET","/iserver/secdef/search",json!([{"conid":"265598","symbol":"AAPL","companyName":"APPLE","sections":[{"secType":"STK"}]}])).await;
    response(
        &server,
        "GET",
        "/iserver/contract/265598/info",
        json!({"con_id":265598,"currency":"USD","exchange":"SMART"}),
    )
    .await;
    response(
        &server,
        "GET",
        "/iserver/accounts",
        json!({"selectedAccount":"DU123","accounts":["DU123"]}),
    )
    .await;
    let updated = OffsetDateTime::now_utc().unix_timestamp() * 1000;
    Mock::given(method("GET")).and(path("/iserver/marketdata/snapshot")).and(query_param("fields","31,84,86,6509"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"conid":265598,"31":"100","84":"99","86":"101","6509":"RpB","_updated":updated}]))).mount(&server).await;
    Mock::given(method("GET")).and(path("/iserver/marketdata/snapshot")).and(query_param("fields","7308,7309,7310,7311,7633,6509"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"conid":265598,"7308":"0.5","7309":"0.1","7310":"-0.2","7311":"0.3","7633":"25","6509":"RpB","_updated":updated}]))).mount(&server).await;
    response(
        &server,
        "GET",
        "/iserver/marketdata/history",
        json!({"volumeFactor":1,"data":[{"t":updated,"o":99,"h":101,"l":98,"c":100,"v":200}]}),
    )
    .await;
    response(&server,"GET","/iserver/account/orders",json!({"snapshot":true,"orders":[{"acct":"DU123","orderId":123,"conid":265598,"cashCcy":"USD","status":"Submitted","side":"BUY","order_ref":"client-key"}]})).await;
    response(&server,"GET","/iserver/account/trades",json!([{"account":"DU123","execution_id":"execution1","conid":265598,"size":1,"price":"100","trade_time_r":updated},{"account":"DU123","execution_id":"execution2","conid":265598,"size":2,"price":"100","trade_time_r":updated}])).await;
    response(
        &server,
        "GET",
        "/portfolio/DU123/meta",
        json!({"accountId":"DU123","currency":"USD","tradingType":"CASH","noClientTrading":false}),
    )
    .await;
    response(&server, "GET", "/iserver/exchangerate", json!({"rate":0.9})).await;
    let backend = ClientPortalBackend::new(
        ClientPortalClient::new(Url::parse(&format!("{}/", server.uri()))?, false)?,
        Arc::new(AuditHmacKey::ephemeral()?),
    );
    assert_eq!(
        backend.session_status().await?.status,
        BrokerSessionVisibility::Usable
    );
    assert!(backend.keepalive().await?.last_keepalive_at.is_some());
    let accounts = backend.list_accounts().await?;
    assert_eq!(accounts[0].account_id, account());
    assert_ne!(accounts[0].account_id_hash.as_str(), account().as_str());
    assert_eq!(
        backend.account_summary(&account()).await?["netliquidation"]["amount"],
        100
    );
    assert_eq!(
        backend.portfolio_snapshot(&account()).await?["positions"][0]["position"],
        1
    );
    assert_eq!(backend.positions(&account()).await?.len(), 1);
    assert_eq!(backend.search_contracts("AAPL").await?[0].symbol, "AAPL");
    assert_eq!(
        backend.resolve_contract("AAPL").await?.contract_id,
        contract()
    );
    assert_eq!(
        backend
            .market_snapshot(&contract())
            .await?
            .last
            .ok_or("last")?
            .amount
            .to_string(),
        "100"
    );
    let bars = backend
        .historical_bars(&HistoricalBarsRequest {
            contract_id: contract(),
            duration: "1 D".to_string(),
            bar_size: "5 mins".to_string(),
            outside_regular_trading_hours: false,
        })
        .await?;
    assert_eq!(bars.len(), 1);
    assert_eq!(backend.orders(&account()).await?.len(), 1);
    assert_eq!(
        backend
            .order_status(&account(), "123")
            .await?
            .client_order_id
            .as_deref(),
        Some("client-key")
    );
    assert_eq!(
        backend
            .order_status(&account(), "client-key")
            .await?
            .broker_order_id
            .as_str(),
        "123"
    );
    unavailable(backend.order_status(&account(), "missing").await)?;
    assert_eq!(backend.executions(&account()).await?.len(), 2);
    assert_eq!(
        backend.account_metadata(&account()).await?.margin_profile,
        AccountMarginProfile::Cash
    );
    assert_eq!(
        backend
            .option_greeks(&contract())
            .await?
            .delta
            .ok_or("delta")?
            .to_string(),
        "0.5"
    );
    assert_eq!(
        backend.currency_rate("USD", "EUR").await?.rate.to_string(),
        "0.9"
    );
    unavailable(backend.pnl_daily(&account()).await)?;
    unavailable(backend.pnl_realtime(&account()).await)?;
    unavailable(backend.orders_history(&history()).await)?;
    unavailable(backend.options_chain("AAPL").await)?;
    unavailable(backend.market_depth(&contract()).await)?;
    unavailable(backend.scanner_run("TOP_PERC_GAIN").await)?;
    unavailable(backend.news_list("AAPL").await)?;
    unavailable(backend.news_article("article").await)?;
    unavailable(backend.fundamentals_get("AAPL").await)?;
    unavailable(backend.market_session("NYSE").await)?;
    unavailable(backend.market_holidays("NYSE").await)?;
    unavailable(backend.transfer_history(&account()).await)?;
    Ok(())
}

#[tokio::test]
async fn client_portal_backend_preserves_safe_failures_for_unavailable_and_malformed_responses()
-> TestResult {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/iserver/auth/status"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    response(
        &server,
        "POST",
        "/tickle",
        json!({"iserver":{"authStatus":{"authenticated":false,"connected":false}}}),
    )
    .await;
    response(
        &server,
        "GET",
        "/portfolio/accounts",
        json!([{"accountId":"","currency":"USD"}]),
    )
    .await;
    let backend = ClientPortalBackend::new(
        ClientPortalClient::new(Url::parse(&format!("{}/", server.uri()))?, false)?,
        Arc::new(AuditHmacKey::ephemeral()?),
    );
    assert_eq!(
        backend
            .session_status()
            .await
            .err()
            .ok_or("401 accepted")?
            .code,
        ErrorCode::BrokerSessionRequired
    );
    assert_eq!(
        backend.keepalive().await?.error_code,
        Some(ErrorCode::BrokerSessionExpired)
    );
    assert_eq!(
        backend
            .list_accounts()
            .await
            .err()
            .ok_or("blank account accepted")?
            .code,
        ErrorCode::BrokerResponseInvalid
    );
    Ok(())
}

fn full_gateway_config() -> Result<GatewayConfiguration, GatewayError> {
    Ok(GatewayConfiguration {
        server_mode: ServerMode::Local,
        bind_address: "127.0.0.1:8080".to_string(),
        broker_backend: BrokerBackendKind::Fake,
        client_portal_base_url: None,
        verify_tls: true,
        keepalive_interval_seconds: 60,
        audit_storage: AuditStorageConfig::Sqlite {
            storage: "sqlite::memory:".to_string(),
        },
        audit_account_id_mode: AccountIdMode::Hmac,
        audit_retention: AuditRetentionConfig::default(),
        enabled_read_scopes: ScopeSet::read_only([HEALTH_READ])?,
        market_data_policy: MarketDataPolicy::default(),
        order_preview: OrderPreviewConfig::default(),
        paper_trading: PaperTradingConfig::default(),
        live_trading: LiveTradingConfig::default(),
        remote_mcp: RemoteMcpConfig::default(),
        sidecar: SidecarConfig::default(),
        safety: SafetyConfig::default(),
    })
}
fn remote_config() -> Result<RemoteMcpConfig, Box<dyn std::error::Error>> {
    Ok(RemoteMcpConfig {
        enabled: true,
        resource: Some(Url::parse("https://gateway.example/mcp")?),
        issuer: Some(Url::parse("https://issuer.example")?),
        jwks_url: Some(Url::parse("https://issuer.example/jwks")?),
        audiences: vec!["resource".to_string()],
        allowed_scopes: vec![HEALTH_READ.to_string()],
        token_id_hmac_secret: Some("fixture-audit-key-synthetic-only-0123456789".to_string()),
        ..Default::default()
    })
}

#[test]
fn gateway_configuration_requires_every_independent_safety_gate() -> TestResult {
    let base = full_gateway_config()?;
    base.validate()?;
    for (variant, expected) in [
        (
            {
                let mut c = base.clone();
                c.broker_backend = BrokerBackendKind::ClientPortalGateway;
                c
            },
            ErrorCode::ConfigMissingBrokerBaseUrl,
        ),
        (
            {
                let mut c = base.clone();
                c.safety.remote_public_mcp_enabled = true;
                c
            },
            ErrorCode::ConfigRemoteMcpForbidden,
        ),
        (
            {
                let mut c = base.clone();
                c.safety.sidecar_enabled = true;
                c
            },
            ErrorCode::ConfigSidecarForbidden,
        ),
        (
            {
                let mut c = base.clone();
                c.safety.direct_broker_oauth_enabled = true;
                c
            },
            ErrorCode::ConfigRemoteMcpForbidden,
        ),
        (
            {
                let mut c = base.clone();
                c.market_data_policy.max_snapshot_age_seconds = 0;
                c
            },
            ErrorCode::ConfigInvalid,
        ),
        (
            {
                let mut c = base.clone();
                c.order_preview.preview_expiration_seconds = 0;
                c
            },
            ErrorCode::ConfigInvalid,
        ),
    ] {
        assert_eq!(
            variant
                .validate()
                .err()
                .ok_or("invalid gateway config accepted")?
                .code,
            expected
        );
    }
    let mut remote = base.clone();
    remote.remote_mcp = remote_config()?;
    remote.safety.remote_public_mcp_enabled = true;
    remote.validate()?;
    remote.remote_mcp.allowed_scopes = vec!["unknown:scope".to_string()];
    assert_eq!(
        remote
            .validate()
            .err()
            .ok_or("unknown scope accepted")?
            .code,
        ErrorCode::AuthScopeNotAllowedInMvp
    );
    let mut local_tls = base;
    local_tls.client_portal_base_url = Some(Url::parse("https://localhost:5000/")?);
    local_tls.verify_tls = false;
    assert_eq!(
        local_tls
            .validate()
            .err()
            .ok_or("unverified local TLS")?
            .code,
        ErrorCode::ConfigInvalid
    );
    local_tls.verify_tls = true;
    local_tls.validate()?;
    Ok(())
}

#[test]
fn remote_config_rejects_each_missing_deployment_prerequisite() -> TestResult {
    let valid = remote_config()?;
    validate_remote_mcp_config(&valid, true)?;
    assert_eq!(
        validate_remote_mcp_config(&valid, false)
            .err()
            .ok_or("safety flag bypassed")?
            .code,
        ErrorCode::ConfigRemoteMcpForbidden
    );
    assert_eq!(
        validate_remote_mcp_config(&RemoteMcpConfig::default(), true)
            .err()
            .ok_or("disabled remote accepted")?
            .code,
        ErrorCode::ConfigRemoteMcpForbidden
    );
    for field in [
        "resource",
        "issuer",
        "jwks",
        "audiences",
        "scopes",
        "secret",
    ] {
        let mut c = valid.clone();
        match field {
            "resource" => c.resource = None,
            "issuer" => c.issuer = None,
            "jwks" => c.jwks_url = None,
            "audiences" => c.audiences.clear(),
            "scopes" => c.allowed_scopes.clear(),
            _ => c.token_id_hmac_secret = Some(" ".to_string()),
        };
        let error = validate_remote_mcp_config(&c, true)
            .err()
            .ok_or("missing prerequisite accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(!error.retryable);
    }
    Ok(())
}

#[test]
fn sidecar_live_and_retention_configuration_validate_all_independent_boundaries() -> TestResult {
    let mut sidecar = SidecarConfig {
        enabled: true,
        remote_relay_url: Some(Url::parse("https://relay.example")?),
        local_client_portal_base_url: Some(Url::parse("https://localhost:5000")?),
        ..Default::default()
    };
    validate_sidecar_config(&sidecar, true, true)?;
    assert_eq!(
        validate_sidecar_config(&sidecar, false, true)
            .err()
            .ok_or("missing sidecar safety accepted")?
            .code,
        ErrorCode::ConfigSidecarForbidden
    );
    assert_eq!(
        validate_sidecar_config(&sidecar, true, false)
            .err()
            .ok_or("missing remote accepted")?
            .code,
        ErrorCode::ConfigSidecarForbidden
    );
    let mut missing = sidecar.clone();
    missing.remote_relay_url = None;
    assert_eq!(
        validate_sidecar_config(&missing, true, true)
            .err()
            .ok_or("missing relay accepted")?
            .code,
        ErrorCode::ConfigInvalid
    );
    missing = sidecar.clone();
    missing.local_client_portal_base_url = None;
    assert_eq!(
        validate_sidecar_config(&missing, true, true)
            .err()
            .ok_or("missing gateway accepted")?
            .code,
        ErrorCode::ConfigInvalid
    );
    sidecar.heartbeat_interval_seconds = 0;
    assert_eq!(
        validate_sidecar_config(&sidecar, true, true)
            .err()
            .ok_or("zero heartbeat accepted")?
            .code,
        ErrorCode::ConfigInvalid
    );
    sidecar.heartbeat_interval_seconds = 10;
    sidecar.heartbeat_timeout_seconds = 10;
    assert!(validate_sidecar_config(&sidecar, true, true).is_err());
    let mut live = LiveTradingConfig {
        enabled: true,
        allowed_accounts: vec![account()],
        risk_policy_id: Some("policy".to_string()),
        paper_to_live_checklist_acknowledged: true,
        ..Default::default()
    };
    validate_live_trading_config(&live, true)?;
    live.allowed_accounts.clear();
    assert!(validate_live_trading_config(&live, true).is_err());
    live.allowed_accounts.push(account());
    live.risk_policy_id = None;
    assert!(validate_live_trading_config(&live, true).is_err());
    live.risk_policy_id = Some("policy".to_string());
    live.paper_to_live_checklist_acknowledged = false;
    assert!(validate_live_trading_config(&live, true).is_err());
    for retention in [
        AuditRetentionConfig {
            export_required_before_purge: false,
            ..Default::default()
        },
        AuditRetentionConfig {
            immutable_live_events: false,
            ..Default::default()
        },
    ] {
        assert_eq!(
            validate_audit_retention_config(&retention, true)
                .err()
                .ok_or("unsafe retention accepted")?
                .code,
            ErrorCode::AuditWriteFailed
        );
        validate_audit_retention_config(&retention, false)?;
    }
    Ok(())
}

fn event() -> AuditEvent {
    AuditEvent {
        event_id: AuditEventId::new(),
        event_type: AuditEventType::ToolCompleted,
        timestamp: OffsetDateTime::now_utc(),
        user_id: LocalUserId::from_static("fixture-user"),
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        account_id_hash: None,
        tool_name: Some("ibkr_health".to_string()),
        scopes: vec![HEALTH_READ.to_string()],
        decision: AuditDecision::Allow,
        result_status: AuditResultStatus::Completed,
        error_code: None,
        input_hash: None,
        output_hash: None,
        redactions: Vec::new(),
        metadata: BTreeMap::new(),
    }
}
#[test]
fn audit_replay_verifies_decision_shape_and_rejects_nested_credentials() -> TestResult {
    let mut case = ReplayCase {
        case_id: "allowed".to_string(),
        input_event: event(),
        expected_decision: AuditDecision::Allow,
        expected_output_shape: "decision::allow".to_string(),
        secret_scan_expectation: SecretScanExpectation::Pass,
    };
    let result = replay_case(&case)?;
    assert!(result.matched);
    assert_eq!(result.case_id, "allowed");
    case.expected_decision = AuditDecision::Deny;
    assert!(!replay_case(&case)?.matched);
    case.input_event.error_code = Some(ErrorCode::AuthMissingScope);
    case.expected_output_shape = "refusal::AuthMissingScope".to_string();
    case.expected_decision = AuditDecision::Allow;
    assert!(replay_case(&case)?.matched);
    for marker in [
        "Bearer fixture",
        "client_secret",
        "cookie=fixture",
        "refresh_token",
        "password=fixture",
        "/home/fixture",
        "\\Users\\fixture",
    ] {
        case.input_event
            .metadata
            .insert("nested".to_string(), json!({"values":[marker]}));
        assert_eq!(
            replay_case(&case)
                .err()
                .ok_or("credential fixture accepted")?
                .code,
            ErrorCode::OutputUnsafe
        );
    }
    Ok(())
}

#[tokio::test]
async fn fake_fixture_errors_are_diagnostic_without_accepting_invalid_shapes() -> TestResult {
    let root = std::env::temp_dir().join(format!("ibkr-fixture-errors-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let store = FakeFixtureStore::new(&root);
    assert_eq!(store.root(), root.as_path());
    assert_eq!(store, store.clone());
    std::fs::write(root.join("invalid.json"), "{bad")?;
    std::fs::write(root.join("shape.json"), "{\"account_id\":1}")?;
    assert_eq!(
        store
            .load_json::<serde_json::Value>("invalid.json")
            .await
            .err()
            .ok_or("malformed fixture accepted")?
            .code,
        ErrorCode::BrokerResponseInvalid
    );
    assert_eq!(
        store
            .load_json::<Vec<String>>("shape.json")
            .await
            .err()
            .ok_or("wrong fixture shape accepted")?
            .code,
        ErrorCode::BrokerResponseInvalid
    );
    assert!(
        store
            .load_json::<serde_json::Value>("missing.json")
            .await
            .is_err()
    );
    std::fs::write(root.join("safe.json"), "[]")?;
    let _: Vec<serde_json::Value> = store.load_json("./safe.json").await?;
    let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
    assert_eq!(
        backend
            .account_summary(&AccountId::from_static(""))
            .await
            .err()
            .ok_or("empty account accepted")?
            .code,
        ErrorCode::InputMissingAccount
    );
    assert_eq!(
        backend
            .options_chain("")
            .await
            .err()
            .ok_or("blank symbol accepted")?
            .code,
        ErrorCode::ConfigInvalid
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn policy_wrapped_fake_backend_preserves_all_non_quote_capabilities() -> TestResult {
    let backend = create_backend(BackendFactoryConfig {
        backend: BrokerBackendKind::Fake,
        fixture_root: "tests/fixtures/cpapi".into(),
        client_portal_base_url: None,
        verify_tls: true,
        audit_hmac_key: Arc::new(AuditHmacKey::ephemeral()?),
    })?;
    let account = AccountId::from_static("DU1234567");
    let contract = contract();
    backend.keepalive().await?;
    backend.account_summary(&account).await?;
    backend.portfolio_snapshot(&account).await?;
    backend.positions(&account).await?;
    backend.resolve_contract("AAPL").await?;
    backend
        .historical_bars(&HistoricalBarsRequest {
            contract_id: contract.clone(),
            duration: "1 D".to_string(),
            bar_size: "5 mins".to_string(),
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
            ..history()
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
    Ok(())
}

#[test]
fn bounded_history_and_sidecar_identity_preserve_public_value_contracts() -> TestResult {
    use ibkr_agent_gateway::testing::sidecar::{
        PairingId, RelaySessionId, SidecarId, SidecarIdentity,
    };
    let mut request = history();
    for (limit, expected) in [(0, 1), (1, 1), (42, 42), (501, 500), (u32::MAX, 500)] {
        request.limit = limit;
        assert_eq!(request.bounded_limit(), expected);
    }
    let identity = SidecarIdentity::new("public-fingerprint", Some("workstation".to_string()))?;
    assert!(identity.sidecar_id.as_str().starts_with("sidecar-"));
    assert_eq!(identity.public_key, "public-fingerprint");
    assert!(SidecarId::from_string(" ").is_none());
    assert!(SidecarId::default().as_str().starts_with("sidecar-"));
    assert!(PairingId::default().as_str().starts_with("pairing-"));
    assert!(RelaySessionId::default().as_str().starts_with("relay-"));
    Ok(())
}

// A third-party adapter can implement the core read boundary without opting in
// to optional research capabilities. Defaults must remain explicit refusals.
struct CoreOnlyBackend(FakeBackend);
#[async_trait::async_trait]
impl IbkrBackend for CoreOnlyBackend {
    async fn session_status(&self) -> Result<BrokerSessionStatus, GatewayError> {
        self.0.session_status().await
    }
    async fn keepalive(&self) -> Result<BrokerSessionStatus, GatewayError> {
        self.0.keepalive().await
    }
    async fn list_accounts(&self) -> Result<Vec<BrokerAccount>, GatewayError> {
        self.0.list_accounts().await
    }
    async fn account_summary(
        &self,
        account: &AccountId,
    ) -> Result<serde_json::Value, GatewayError> {
        self.0.account_summary(account).await
    }
    async fn portfolio_snapshot(
        &self,
        account: &AccountId,
    ) -> Result<serde_json::Value, GatewayError> {
        self.0.portfolio_snapshot(account).await
    }
    async fn positions(&self, account: &AccountId) -> Result<Vec<serde_json::Value>, GatewayError> {
        self.0.positions(account).await
    }
    async fn search_contracts(&self, query: &str) -> Result<Vec<ContractCandidate>, GatewayError> {
        self.0.search_contracts(query).await
    }
    async fn resolve_contract(&self, query: &str) -> Result<ContractCandidate, GatewayError> {
        self.0.resolve_contract(query).await
    }
    async fn market_snapshot(&self, contract: &ContractId) -> Result<MarketSnapshot, GatewayError> {
        self.0.market_snapshot(contract).await
    }
    async fn historical_bars(
        &self,
        request: &HistoricalBarsRequest,
    ) -> Result<Vec<HistoricalBar>, GatewayError> {
        self.0.historical_bars(request).await
    }
    async fn orders(&self, account: &AccountId) -> Result<Vec<ReadOnlyOrderRecord>, GatewayError> {
        self.0.orders(account).await
    }
    async fn order_status(
        &self,
        account: &AccountId,
        lookup: &str,
    ) -> Result<ReadOnlyOrderRecord, GatewayError> {
        self.0.order_status(account, lookup).await
    }
    async fn executions(
        &self,
        account: &AccountId,
    ) -> Result<Vec<serde_json::Value>, GatewayError> {
        self.0.executions(account).await
    }
    async fn pnl_daily(&self, account: &AccountId) -> Result<PnlSnapshot, GatewayError> {
        self.0.pnl_daily(account).await
    }
    async fn pnl_realtime(&self, account: &AccountId) -> Result<PnlRealtime, GatewayError> {
        self.0.pnl_realtime(account).await
    }
    async fn orders_history(
        &self,
        request: &OrdersHistoryRequest,
    ) -> Result<OrdersHistory, GatewayError> {
        self.0.orders_history(request).await
    }
    async fn account_metadata(
        &self,
        account: &AccountId,
    ) -> Result<AccountCapabilityProfile, GatewayError> {
        self.0.account_metadata(account).await
    }
}
#[tokio::test]
async fn adapters_without_optional_capabilities_refuse_every_research_extension() -> TestResult {
    let backend = CoreOnlyBackend(FakeBackend::new(FakeFixtureStore::new(
        "tests/fixtures/cpapi",
    )));
    unavailable(backend.options_chain("AAPL").await)?;
    unavailable(backend.option_greeks(&contract()).await)?;
    unavailable(backend.market_depth(&contract()).await)?;
    unavailable(backend.scanner_run("TOP_PERC_GAIN").await)?;
    unavailable(backend.news_list("AAPL").await)?;
    unavailable(backend.news_article("fixture").await)?;
    unavailable(backend.fundamentals_get("AAPL").await)?;
    unavailable(backend.market_session("NASDAQ").await)?;
    unavailable(backend.market_holidays("NASDAQ").await)?;
    unavailable(backend.currency_rate("USD", "EUR").await)?;
    unavailable(backend.transfer_history(&account()).await)?;
    Ok(())
}
