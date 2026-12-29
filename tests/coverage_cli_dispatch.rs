//! Exercise authorization, dispatch, audit correlation and JSON output through the shipped binary.
#![cfg(feature = "unstable-internal-test-support")]

#[path = "common/live.rs"]
mod live;

use ibkr_agent_gateway::testing::{
    audit::{AuditHmacKey, AuditResultStatus, AuditTail},
    auth::{HEALTH_READ, LOCAL_SCOPES, ORDERS_LIVE_SUBMIT},
    domain::ErrorCode,
};
use serde_json::{Value, json};
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Profile {
    dir: std::path::PathBuf,
    key: String,
}

impl Profile {
    fn new() -> TestResult<Self> {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir)?;
        let profile = Self {
            dir,
            key: uuid::Uuid::new_v4().to_string(),
        };
        profile.scopes(LOCAL_SCOPES)?;
        Ok(profile)
    }

    fn scopes(&self, scopes: &[&str]) -> TestResult {
        std::fs::write(
            self.dir.join("config.json"),
            serde_json::to_vec(&json!({
                "broker":{"backend":"fake"},
                "auth":{"enabled_scopes":scopes},
                "audit":{"sqlite_path":self.dir.join("audit.sqlite3"),"hmac_secret_env":"IBKR_TEST_KEY"},
                "safety":{"live_trading_enabled":true},
                "live_trading":{"enabled":true, "allowed_accounts":["U1234567"],
                    "risk_policy_id":live::POLICY_ID, "limit_policy":live::live_limit_policy()?,
                    "paper_to_live_checklist_acknowledged":true}
            }))?,
        )?;
        Ok(())
    }

    fn human_command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command
            .env("IBKR_TEST_KEY", &self.key)
            .arg("--config")
            .arg(self.dir.join("config.json"));
        command
    }

    fn command(&self) -> Command {
        let mut command = self.human_command();
        command.arg("--json");
        command
    }

    fn run(&self, args: &[&str], error: Option<ErrorCode>) -> TestResult<Value> {
        let output = self.command().args(args).output()?;
        assert_eq!(
            output.status.success(),
            error.is_none(),
            "{args:?} {output:?}"
        );
        if let Some(code) = error {
            assert!(output.stdout.is_empty());
            let response: Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(response["code"], json!(code), "{args:?} {response}");
            assert!(response["audit_event_id"].is_string());
            Ok(response)
        } else {
            Ok(serde_json::from_slice(&output.stdout)?)
        }
    }

    fn tail(&self) -> TestResult<AuditTail> {
        Ok(serde_json::from_value(self.run(&["audit", "tail"], None)?)?)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_output_after_a_durable_command_is_not_a_retry_signal() -> TestResult {
    let profile = Profile::new()?;
    let lost = profile
        .command()
        .args(["kill-switch", "open", "--reason", "output test"])
        .stdout(std::fs::File::options().write(true).open("/dev/full")?)
        .output()?;
    assert_eq!(lost.status.code(), Some(6), "{lost:?}");
    let error: Value = serde_json::from_slice(&lost.stderr)?;
    assert_eq!(error["code"], "OUTPUT_UNSAFE");
    assert_eq!(error["retryable"], false);
    assert_eq!(
        error["audit_event_id"],
        json!(profile.tail()?.events[0].event.event_id)
    );
    assert_eq!(
        profile.run(&["kill-switch", "status"], None)?["state"],
        "open"
    );

    for args in [&["health"][..], &["audit", "export"]] {
        let failed = profile
            .human_command()
            .args(args)
            .stdout(std::fs::File::options().write(true).open("/dev/full")?)
            .output()?;
        assert_eq!(failed.status.code(), Some(6), "{failed:?}");
    }
    let failed = profile
        .command()
        .arg("init")
        .stderr(std::fs::File::options().write(true).open("/dev/full")?)
        .output()?;
    assert_eq!(failed.status.code(), Some(7));
    Ok(())
}

#[test]
fn incomplete_writes_are_refused_with_correlated_audit_events() -> TestResult {
    let profile = Profile::new()?;
    for args in [
        &["orders", "approve"][..],
        &["orders", "modify"],
        &["orders", "cancel", "--account", "DU1234567"],
        &["orders", "submit", "--approval-id", "unused"],
    ] {
        let error = profile.run(args, Some(ErrorCode::ReadonlyWriteForbidden))?;
        let rows = profile.tail()?;
        let event = &rows.events[0].event;
        assert_eq!(event.error_code, Some(ErrorCode::ReadonlyWriteForbidden));
        assert_eq!(error["audit_event_id"], json!(event.event_id));
    }
    Ok(())
}

#[test]
fn live_submit_scope_is_checked_before_broker_selection_and_approval_lookup() -> TestResult {
    let profile = Profile::new()?;
    let request = &[
        "orders",
        "live-submit",
        "--account",
        "U1234567",
        "--approval-id",
        "invalid",
        "--idempotency-key",
        "unknown",
        "--enable-live",
        "--live-scope",
        "--acknowledge-paper-to-live",
    ];
    profile.scopes(&[HEALTH_READ])?;
    profile.run(request, Some(ErrorCode::AuthMissingScope))?;
    profile.scopes(LOCAL_SCOPES)?;
    profile.run(request, Some(ErrorCode::OrderValidationFailed))?;
    let rows = profile.tail()?;
    assert_eq!(rows.events.len(), 2);
    let refused = &rows.events[1].event;
    assert_eq!(refused.result_status, AuditResultStatus::DeniedScope);
    assert_eq!(refused.scopes, [ORDERS_LIVE_SUBMIT]);
    assert_eq!(refused.tool_name.as_deref(), Some("ibkr_live_order_submit"));
    let expected =
        AuditHmacKey::new(profile.key.as_bytes().to_vec())?.compute_account_id_hash("U1234567")?;
    assert_eq!(refused.account_id_hash.as_ref(), Some(&expected));
    assert_eq!(
        rows.events[0].event.error_code,
        Some(ErrorCode::OrderValidationFailed)
    );
    Ok(())
}

#[test]
fn live_approvals_require_a_target_order_and_allowlisted_account() -> TestResult {
    let profile = Profile::new()?;
    let request = |account, flags: &[&str], code| {
        let mut args = vec![
            "approvals",
            "create",
            "--account",
            account,
            "--preview-id",
            "00000000-0000-0000-0000-000000000001",
        ];
        args.extend_from_slice(flags);
        profile.run(&args, Some(code))
    };
    request(
        "U1234567",
        &["--live-modify", " "],
        ErrorCode::OrderValidationFailed,
    )?;
    for flags in [
        &["--live-modify", "123"][..],
        &["--live-bracket"],
        &["--live-submit"],
    ] {
        request("U0000001", flags, ErrorCode::LiveTradingDisabled)?;
        request("U1234567", flags, ErrorCode::PaperApprovalRequired)?;
    }
    Ok(())
}

#[test]
fn status_and_monitoring_use_distinct_scopes_without_changing_the_gate() -> TestResult {
    let profile = Profile::new()?;
    let recent = &["audit", "tail", "--limit", "1", "--recent-only"][..];
    let export = &["audit", "export", "--limit", "1"][..];
    let status = &["kill-switch", "status"];
    assert_eq!(profile.run(status, None)?["state"], "closed");
    let tail = profile.run(recent, None)?;
    assert_eq!(tail["verification"], "recent_only");
    assert_eq!(
        tail["events"][0]["event"]["tool_name"],
        "ibkr_kill_switch_control"
    );
    let report = profile.run(export, None)?;
    assert_eq!(report["range"]["exported_count"], 1);
    assert_eq!(report["format"], "jsonl");
    profile.scopes(&[HEALTH_READ])?;
    for request in [recent, export, &["kill-switch", "open", "--reason", "test"]] {
        profile.run(request, Some(ErrorCode::AuthMissingScope))?;
    }
    assert_eq!(profile.run(status, None)?["state"], "closed");
    profile.scopes(LOCAL_SCOPES)?;
    assert_eq!(
        profile.run(&["audit", "verify"], None)?["chain_valid"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn live_counter_failure_releases_the_key_and_approval_before_dispatch() -> TestResult {
    use ibkr_agent_gateway::{
        cli::commands::orders_live::{LiveCommandGates, LiveOrderCommandRuntime, submit},
        testing::{
            audit::SqliteAuditWriter,
            domain::{AccountMode, AuditEventId, BrokerOrderId, LocalUserId},
            orders::{
                IdempotencyKey, KillSwitch, LiveOrderLifecycleRecord, LiveOrderLifecycleStatus,
                LocalCandidateLiveWriter, create_order_preview,
            },
        },
    };
    let db = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(AuditHmacKey::ephemeral()?),
    )
    .await?;
    let account = live::account_id();
    db.set_live_kill_switch(&KillSwitch::open(
        LocalUserId::from_static("operator"),
        "test rate counter",
    ))
    .await?;
    let legacy = LiveOrderLifecycleRecord {
        account_id: account.clone(),
        broker_order_id: BrokerOrderId::from_static("legacy"),
        status: LiveOrderLifecycleStatus::Filled,
        notional: None,
        execution_correlation: None,
        updated_at: time::OffsetDateTime::now_utc(),
    };
    db.insert_order_idempotency(
        &IdempotencyKey::new("legacy-receipt")?,
        "hash",
        &json!(legacy),
    )
    .await?;
    let order = live::validated_order(account.clone())?;
    let preview = create_order_preview(&order, AuditEventId::new(), None, None)?;
    db.append_order_preview_for_mode(&preview, &order, AccountMode::Live)
        .await?;
    let approval = live::approval_for_order(account.clone(), &order);
    db.append_approval(&approval).await?;
    let key = IdempotencyKey::new("cli-rate-rejected")?;
    let fixtures = live::fresh_live_fixtures()?;
    let failure = submit(
        LiveOrderCommandRuntime {
            audit_writer: &db,
            backend: &fixtures.backend,
            writer: &LocalCandidateLiveWriter,
            live_config: &live::live_config(account.clone()),
            live_policy: Some(&live::live_limit_policy()?),
        },
        account.as_str(),
        &approval.approval_id.as_uuid().to_string(),
        key.as_str(),
        LiveCommandGates {
            enable_live: true,
            live_scope: true,
            open_kill_switch: false,
            acknowledge_migration: true,
        },
        true,
    )
    .await
    .err()
    .ok_or("accepted unknown session notional")?;
    assert_eq!(failure.code, ErrorCode::LiveLimitRefused);
    assert!(failure.message.contains("Historical live exposure"));
    assert!(db.reserved_approvals(&key).await?.is_empty());
    assert!(db.replay_order_idempotency(&key, "unused").await?.is_none());
    assert_eq!(
        db.load_approval(&approval.approval_id).await?,
        Some(approval)
    );
    Ok(())
}

#[test]
fn invalid_safety_settings_stop_before_audit_startup() -> TestResult {
    let profile = Profile::new()?;
    let path = profile.dir.join("config.json");
    let base: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    for (field, invalid, expected) in [
        (
            "/live_trading/risk_policy_id",
            json!("mismatched-policy"),
            ErrorCode::ConfigInvalid,
        ),
        (
            "/live_trading/allowed_accounts",
            json!([" "]),
            ErrorCode::ConfigInvalid,
        ),
        (
            "/live_trading/limit_policy/frequency_limit/window_seconds",
            json!(0),
            ErrorCode::ConfigInvalid,
        ),
        (
            "/live_trading/limit_policy/session_limit/max_orders_per_session",
            json!(0),
            ErrorCode::ConfigInvalid,
        ),
        (
            "/live_trading/limit_policy/max_quote_age_seconds",
            json!(0),
            ErrorCode::ConfigInvalid,
        ),
        ("/audit/sqlite_path", json!(""), ErrorCode::ConfigInvalid),
        (
            "/audit",
            json!({"sqlite_path":"sqlite::memory:","hmac_secret_env":"IBKR_TEST_KEY","live_write_retention_days":1}),
            ErrorCode::AuditWriteFailed,
        ),
        (
            "/safety",
            json!({"live_trading_enabled":true,"sidecar_enabled":true}),
            ErrorCode::ConfigSidecarForbidden,
        ),
        (
            "/broker",
            json!({"backend":"client_portal_gateway"}),
            ErrorCode::ConfigMissingBrokerBaseUrl,
        ),
        (
            "/broker",
            json!({"backend":"client_portal_gateway","base_url":"invalid-url"}),
            ErrorCode::ConfigInvalid,
        ),
    ] {
        let mut settings = base.clone();
        *settings.pointer_mut(field).ok_or("missing test setting")? = invalid;
        std::fs::write(&path, serde_json::to_vec(&settings)?)?;
        let output = profile.command().arg("health").output()?;
        assert!(!output.status.success(), "{field}");
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["code"], json!(expected), "{field}: {error}");
        assert!(error["audit_event_id"].is_null());
        assert!(!profile.dir.join("audit.sqlite3").exists());
    }
    Ok(())
}

#[test]
fn stdio_invalid_requests_and_forbidden_writes_cannot_change_the_next_reply() -> TestResult {
    use std::{io::Write, process::Stdio};
    let profile = Profile::new()?;
    let mut child = profile
        .command()
        .args(["mcp", "serve", "--transport", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    for request in [
        json!([]),
        json!({"jsonrpc":"2.0","id":2}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":[]}),
        json!({"jsonrpc":"2.0","id":4,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ibkr_order_submit"}}),
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}),
        json!({"jsonrpc":"2.0","id":6,"method":"ping"}),
    ] {
        writeln!(input, "{request}")?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let replies = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(replies.len(), 6);
    for (reply, code) in replies.iter().zip([-32600, -32600, -32600, -32602, -32602]) {
        assert_eq!(reply["error"]["code"], code);
    }
    assert_eq!(replies[5]["id"], 6);
    assert_eq!(replies[5]["result"], json!({}));
    let tail = profile.tail()?;
    let refusal = tail
        .events
        .iter()
        .find(|row| row.event.error_code == Some(ErrorCode::ReadonlyWriteForbidden))
        .ok_or("missing refusal")?;
    assert_eq!(
        refusal.event.tool_name.as_deref(),
        Some("ibkr_order_submit")
    );
    Ok(())
}

#[test]
fn invalid_transport_flags_leave_the_durable_live_switch_closed() -> TestResult {
    let profile = Profile::new()?;
    for (args, code) in [
        (
            &["--transport", "stdio", "--open-live-kill-switch"][..],
            ErrorCode::ConfigInvalid,
        ),
        (
            &["--transport", "websocket", "--describe"],
            ErrorCode::ConfigInvalid,
        ),
        (
            &["--transport", "http", "--enable-remote-mcp"],
            ErrorCode::ConfigRemoteMcpForbidden,
        ),
        (
            &["--transport", "stdio", "--live-broker", "client-portal"],
            ErrorCode::ConfigInvalid,
        ),
        (
            &["--transport", "stdio", "--paper-broker", "client-portal"],
            ErrorCode::ConfigInvalid,
        ),
    ] {
        let mut command = vec!["mcp", "serve"];
        command.extend_from_slice(args);
        profile.run(&command, Some(code))?;
    }
    assert_eq!(
        profile.run(&["kill-switch", "status"], None)?["state"],
        "closed"
    );
    Ok(())
}

#[test]
fn oversized_input_closes_stdio_before_following_commands_can_run() -> TestResult {
    use std::{fs::File, io::Write, process::Stdio};
    let profile = Profile::new()?;
    let path = profile.dir.join("frames");
    let mut frames = File::create(&path)?;
    frames.write_all(&vec![b' '; 1024 * 1024 + 1])?;
    writeln!(
        frames,
        "\n{}",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ibkr_health"}})
    )?;
    drop(frames);
    let output = profile
        .command()
        .args(["mcp", "serve", "--transport", "stdio"])
        .stdin(Stdio::from(File::open(path)?))
        .output()?;
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["code"], "CONFIG_INVALID");
    assert!(
        error["message"]
            .as_str()
            .ok_or("message")?
            .contains("maximum size")
    );
    let events = profile.tail()?.events;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.tool_name.as_deref(), Some("ibkr_mcp_serve"));
    Ok(())
}
