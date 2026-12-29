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

    fn run(&self, args: &[&str], error: Option<ErrorCode>) -> TestResult<Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .env("IBKR_TEST_KEY", &self.key)
            .args(["--json", "--config"])
            .arg(self.dir.join("config.json"))
            .args(args)
            .output()?;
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
