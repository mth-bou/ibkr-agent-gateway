use super::{
    AuditConfigFile, CliConfigFile, LiveTradingConfigFile, RemoteMcpConfigFile, SidecarConfigFile,
    parse_broker_url,
};
use crate::internal::config::{
    validate_audit_retention_config, validate_client_portal_url, validate_sidecar_config,
};
use crate::internal::domain::{AccountId, ErrorCode};

#[tokio::test]
async fn client_portal_writers_require_real_backend() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = super::CliRuntime::load(None).await?;
    for error in [
        runtime
            .paper_order_writer(crate::cli::PaperBrokerChoice::ClientPortal)
            .err(),
        runtime
            .live_order_writer(crate::cli::LiveBrokerChoice::ClientPortal)
            .err(),
    ] {
        assert_eq!(
            error.ok_or("real writer accepted fake backend")?.code,
            ErrorCode::ConfigInvalid
        );
    }
    Ok(())
}

#[tokio::test]
async fn client_portal_writer_without_a_base_url_refuses_to_guess_an_endpoint()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = super::CliRuntime::load(None).await?;
    runtime.backend_kind = crate::internal::domain::BrokerBackendKind::ClientPortalGateway;
    let error = runtime
        .client_portal_writer_client()
        .err()
        .ok_or("writer without endpoint")?;
    assert_eq!(error.code, ErrorCode::ConfigMissingBrokerBaseUrl);
    Ok(())
}

#[test]
fn malformed_explicit_endpoints_cannot_fall_back_to_defaults()
-> Result<(), Box<dyn std::error::Error>> {
    let missing = parse_broker_url(None)
        .err()
        .ok_or("missing endpoint accepted")?;
    assert_eq!(missing.code, ErrorCode::ConfigMissingBrokerBaseUrl);
    let invalid = "malformed private value";
    for (error, field) in [
        (parse_broker_url(Some(invalid)).err(), "broker.base_url"),
        (
            RemoteMcpConfigFile {
                issuer: Some(invalid.into()),
                ..Default::default()
            }
            .into_remote_mcp_config()
            .err(),
            "remote_mcp.issuer",
        ),
        (
            SidecarConfigFile {
                remote_relay_url: Some(invalid.into()),
                ..Default::default()
            }
            .into_sidecar_config()
            .err(),
            "sidecar.remote_relay_url",
        ),
        (
            SidecarConfigFile {
                local_client_portal_base_url: Some(invalid.into()),
                ..Default::default()
            }
            .into_sidecar_config()
            .err(),
            "sidecar.local_client_portal_base_url",
        ),
    ] {
        let error = error.ok_or("invalid endpoint accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains(field));
        assert!(!error.message.contains(invalid));
    }
    Ok(())
}

#[test]
fn blank_account_invalidates_the_entire_live_allowlist() -> Result<(), Box<dyn std::error::Error>> {
    let config = LiveTradingConfigFile {
        enabled: true,
        allowed_accounts: vec!["U1234567".into(), " ".into()],
        ..Default::default()
    };
    let error = config
        .into_live_config()
        .err()
        .ok_or("blank account accepted")?;
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    Ok(())
}

#[test]
fn one_invalid_account_rejects_the_entire_paper_allowlist() -> Result<(), Box<dyn std::error::Error>>
{
    for bad_account in [" ", "U1234567"] {
        let config = super::PaperTradingConfigFile {
            enabled: true,
            allowed_accounts: vec!["DU1234567".into(), bad_account.into()],
        };
        let error = config
            .into_paper_config()
            .err()
            .ok_or("invalid account accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(!error.message.contains("1234567"));
    }
    Ok(())
}

#[test]
fn missing_remote_token_sources_fail_without_disclosing_their_location()
-> Result<(), Box<dyn std::error::Error>> {
    let source = uuid::Uuid::new_v4().to_string();
    for config in [
        RemoteMcpConfigFile {
            token_id_hmac_secret_file: Some(std::env::temp_dir().join(&source)),
            ..Default::default()
        },
        RemoteMcpConfigFile {
            token_id_hmac_secret_env: Some(source.clone()),
            ..Default::default()
        },
    ] {
        let error = config
            .into_remote_mcp_config()
            .err()
            .ok_or("missing key accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(!error.message.contains(&source));
    }
    Ok(())
}

#[test]
fn remote_token_conflicts_do_not_read_or_expose_other_key_sources()
-> Result<(), Box<dyn std::error::Error>> {
    for (file, env, direct) in [
        (Some("private-token-file"), Some("PRIVATE_TOKEN_ENV"), None),
        (
            Some("private-token-file"),
            None,
            Some("private token value"),
        ),
        (None, Some("PRIVATE_TOKEN_ENV"), Some("private token value")),
        (None, Some(" "), Some("private token value")),
    ] {
        let config = RemoteMcpConfigFile {
            token_id_hmac_secret_file: file.map(Into::into),
            token_id_hmac_secret_env: env.map(str::to_owned),
            token_id_hmac_secret: direct.map(str::to_owned),
            ..Default::default()
        };
        let debug = format!("{config:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.to_lowercase().contains("private"));
        let error = config
            .into_remote_mcp_config()
            .err()
            .ok_or("ambiguous token accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains("cannot be combined"));
    }
    Ok(())
}

#[test]
fn market_data_yaml_preserves_configured_policy_and_missing_section_defaults()
-> Result<(), Box<dyn std::error::Error>> {
    let base = "broker:\n  backend: fake\nauth:\n  enabled_scopes: [ibkr:health:read]\naudit:\n  sqlite_path: ./audit.sqlite3\n  hmac_secret_env: FIXTURE_UNUSED_ENV\n";
    let parse = |yaml: &str| {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .and_then(config::Config::try_deserialize::<CliConfigFile>)
    };
    assert_eq!(
        parse(base)?.market_data,
        crate::internal::domain::MarketDataPolicy::default()
    );
    let yaml = format!(
        "{base}market_data:\n  max_snapshot_age_seconds: 15\n  allow_delayed: false\n  stale_policy: refuse\n  missing_timestamp_policy: refuse\n"
    );
    let policy = parse(&yaml)?.market_data;
    assert_eq!(policy.max_snapshot_age_seconds, 15);
    assert!(!policy.allow_delayed);
    assert_eq!(
        policy.stale_policy,
        crate::internal::domain::StalePolicy::Refuse
    );
    Ok(())
}

#[test]
fn paper_config_requires_explicit_du_allowlist_and_preserves_disabled_default()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(
        !super::PaperTradingConfigFile::default()
            .into_paper_config()?
            .enabled
    );
    for accounts in [
        Vec::new(),
        vec!["U1234567".to_string()],
        vec!["DU".to_string()],
        vec!["DU12abc".to_string()],
    ] {
        assert!(
            super::PaperTradingConfigFile {
                enabled: true,
                allowed_accounts: accounts
            }
            .into_paper_config()
            .is_err()
        );
    }
    let config = super::PaperTradingConfigFile {
        enabled: true,
        allowed_accounts: vec!["DU1234567".to_string()],
    }
    .into_paper_config()?;
    assert_eq!(
        config.allowed_accounts,
        vec![AccountId::from_static("DU1234567")]
    );
    Ok(())
}

#[test]
fn live_config_file_preserves_operator_allowlist() -> Result<(), Box<dyn std::error::Error>> {
    let config = LiveTradingConfigFile {
        limit_policy: None,
        enabled: true,
        allowed_accounts: vec!["U1111111".to_string()],
        risk_policy_id: Some("configured-policy".to_string()),
        paper_to_live_checklist_acknowledged: true,
        reconciler_interval_seconds: Some(7),
    }
    .into_live_config()?;

    assert_eq!(
        config.allowed_accounts,
        vec![AccountId::from_static("U1111111")]
    );
    assert_eq!(config.risk_policy_id.as_deref(), Some("configured-policy"));
    assert_eq!(config.reconciler_interval_seconds, 7);
    Ok(())
}

#[test]
fn remote_mcp_config_file_accepts_complete_direct_secret_config()
-> Result<(), Box<dyn std::error::Error>> {
    let config = RemoteMcpConfigFile {
        enabled: true,
        bind_address: Some("0.0.0.0:8080".to_string()),
        resource: Some("https://gateway.example.com/mcp".to_string()),
        issuer: Some("https://auth.example.com/".to_string()),
        jwks_url: Some("https://auth.example.com/.well-known/jwks.json".to_string()),
        metadata_url: Some("https://auth.example.com/.well-known/openid-configuration".to_string()),
        audiences: vec!["https://gateway.example.com/mcp".to_string()],
        allowed_scopes: vec!["ibkr:health:read".to_string()],
        clock_skew_seconds: Some(60),
        rate_limit_max_requests: Some(10),
        rate_limit_window_seconds: Some(30),
        max_connections: Some(8),
        token_id_hmac_secret_env: None,
        token_id_hmac_secret_file: None,
        token_id_hmac_secret: Some(
            "remote-token-hmac-secret-synthetic-only-0123456789".to_string(),
        ),
    }
    .into_remote_mcp_config()?;

    assert!(config.enabled);
    assert_eq!(config.bind_address, "0.0.0.0:8080");
    assert_eq!(
        config.token_id_hmac_secret.as_deref(),
        Some("remote-token-hmac-secret-synthetic-only-0123456789")
    );
    assert_eq!(config.rate_limit_max_requests, 10);
    assert_eq!(config.rate_limit_window_seconds, 30);
    assert_eq!(config.max_connections, 8);
    Ok(())
}

#[test]
fn cli_audit_retention_config_rejects_short_live_retention()
-> Result<(), Box<dyn std::error::Error>> {
    let config = AuditConfigFile {
        sqlite_path: "./data/audit.sqlite3".to_string(),
        hmac_secret_env: Some("IBKR_AUDIT_HMAC_SECRET".to_string()),
        hmac_secret_file: None,
        live_write_retention_days: Some(30),
        export_required_before_purge: Some(true),
        immutable_live_events: Some(true),
    }
    .audit_retention_config();

    let error = validate_audit_retention_config(&config, true)
        .err()
        .ok_or("short live retention should be rejected")?;

    assert_eq!(error.code, ErrorCode::AuditWriteFailed);
    Ok(())
}

#[test]
fn profiles_cannot_be_combined_with_scope_overrides() {
    for input in [
        serde_json::json!({"profile":"paper", "enabled_scopes":[]}),
        serde_json::json!({"profile":"unrestricted"}),
        serde_json::json!({}),
    ] {
        assert!(serde_json::from_value::<super::AuthConfigFile>(input).is_err());
    }
}

#[test]
fn configuration_errors_do_not_echo_paths_or_untrusted_values()
-> Result<(), Box<dyn std::error::Error>> {
    let marker = format!("private-{}", uuid::Uuid::new_v4());
    let path = std::env::temp_dir().join(format!("{marker}.yaml"));
    let check = |error: crate::internal::domain::GatewayError| {
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(!format!("{error:?}").contains(&marker));
        assert!(error.user_action.is_some());
    };
    let load = || {
        super::CliRuntimeConfig::from_file(&path)
            .err()
            .ok_or("accepted invalid config")
    };
    check(load()?);
    for broker in [
        format!("backend: fake\n  allow_insecure_tls_for_localhost: {marker}"),
        format!("backend: {marker}"),
        "backend: fake".into(),
    ] {
        std::fs::write(
            &path,
            format!(
                "broker:\n  {broker}\nauth:\n  enabled_scopes: []\naudit:\n  sqlite_path: 'sqlite::memory:'\n  hmac_secret_env: {marker}\n"
            ),
        )?;
        let error = load()?;
        std::fs::remove_file(&path)?;
        check(error);
    }
    std::fs::write(&path, "not a directory")?;
    let error = super::sqlite_url_from_path(&path.join("audit.db"))
        .err()
        .ok_or("accepted invalid parent")?;
    std::fs::remove_file(&path)?;
    check(error);
    for result in [
        super::ScopeSet::read_only([&marker]),
        super::ScopeSet::local_with_live([&marker]),
    ] {
        let error = result.err().ok_or("accepted unknown scope")?;
        assert_eq!(error.code, ErrorCode::AuthScopeNotAllowedInMvp);
        assert!(!format!("{error:?}").contains(&marker));
    }
    Ok(())
}

#[test]
fn cli_config_rejects_unknown_safety_fields() {
    let yaml = r#"
broker:
  backend: fake
auth:
  enabled_scopes:
    - ibkr:health:read
audit:
  sqlite_path: ./data/audit.sqlite3
  hmac_secret_env: IBKR_AUDIT_HMAC_SECRET
safety:
  read_only: true
"#;

    let parsed = config::Config::builder()
        .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
        .build()
        .and_then(config::Config::try_deserialize::<CliConfigFile>);

    assert!(parsed.is_err());
}

#[test]
fn cli_sidecar_config_file_rejects_safety_flag_without_enabled_sidecar()
-> Result<(), Box<dyn std::error::Error>> {
    let config = SidecarConfigFile::default().into_sidecar_config()?;
    let error = validate_sidecar_config(&config, true, true)
        .err()
        .ok_or("safety.sidecar_enabled without sidecar.enabled must be rejected")?;
    assert_eq!(error.code, ErrorCode::ConfigSidecarForbidden);
    Ok(())
}

#[test]
fn cli_sidecar_config_file_accepts_complete_enabled_sidecar()
-> Result<(), Box<dyn std::error::Error>> {
    let config = SidecarConfigFile {
        enabled: true,
        remote_relay_url: Some("https://relay.example.com".to_string()),
        local_client_portal_base_url: Some("https://localhost:5000".to_string()),
        heartbeat_interval_seconds: Some(10),
        heartbeat_timeout_seconds: Some(30),
    }
    .into_sidecar_config()?;

    validate_sidecar_config(&config, true, true)?;
    Ok(())
}

#[test]
fn cli_runtime_rejects_remote_tls_bypass() -> Result<(), Box<dyn std::error::Error>> {
    let remote_url = parse_broker_url(Some("https://broker.example.com"))?;
    let error = validate_client_portal_url(&remote_url, false);
    let error = error.err().ok_or("remote TLS bypass must be rejected")?;

    assert_eq!(error.code, ErrorCode::ConfigTlsBypassNonLocalhost);
    Ok(())
}

#[test]
fn audit_paths_cannot_silently_switch_to_a_different_or_temporary_database()
-> Result<(), Box<dyn std::error::Error>> {
    for value in [
        "",
        " ",
        "sqlite:",
        "sqlite://",
        "state%61.db",
        "state?mode=ro",
    ] {
        let error = super::sqlite_url_from_config_path(value)
            .err()
            .ok_or("ambiguous path accepted")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains("audit.sqlite_path"));
    }
    for value in [
        "sqlite::memory:",
        "sqlite://?mode=memory",
        "sqlite://state.db?mode=rw",
    ] {
        assert_eq!(super::sqlite_url_from_config_path(value)?, value);
    }
    Ok(())
}

#[test]
fn explicit_sqlite_url_creates_the_decoded_parent_only() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let url = format!("sqlite://{}/audit%20logs/state.db?mode=rwc", dir.display());
    let result = super::sqlite_url_from_config_path(&url)?;
    let decoded = dir.join("audit logs").is_dir();
    let encoded = dir.join("audit%20logs").exists();
    std::fs::remove_dir_all(dir)?;
    assert_eq!(result, url);
    assert!(decoded && !encoded);
    Ok(())
}
