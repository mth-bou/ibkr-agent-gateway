//! Exercise the real CLI parser, scope checks, dispatch and audit correlation together.

use super::*;
use crate::internal::{
    audit::{AuditResultStatus, AuditTailRequest},
    auth::{HEALTH_READ, ORDERS_LIVE_SUBMIT, ScopeSet},
    domain::AccountId,
};
use std::collections::BTreeMap;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parse(args: &[&str]) -> Cli {
    Cli::parse_from(
        ["ibkr-agent", "--json"]
            .into_iter()
            .chain(args.iter().copied()),
    )
}

#[tokio::test]
async fn incomplete_writes_are_refused_with_correlated_audit_events() -> TestResult {
    let runtime = CliRuntime::load(None).await?;
    for args in [
        &["orders", "approve"][..],
        &["orders", "modify"],
        &["orders", "cancel", "--account", "DU1234567"],
        &["orders", "submit", "--approval-id", "unused"],
    ] {
        let error = audit::run_guarded(&parse(args), &runtime)
            .await
            .err()
            .ok_or("command unexpectedly succeeded")?;
        assert_eq!(error.code, ErrorCode::ReadonlyWriteForbidden);
        let rows = runtime
            .audit_writer
            .tail_verified(AuditTailRequest::new(1))
            .await?;
        let event = &rows.events[0].event;
        assert_eq!(event.error_code, Some(error.code));
        assert_eq!(error.audit_event_id.as_ref(), Some(&event.event_id));
    }
    Ok(())
}

#[tokio::test]
async fn live_submit_scope_is_checked_before_broker_selection_and_approval_lookup() -> TestResult {
    let mut runtime = CliRuntime::load(None).await?;
    let request = parse(&[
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
    ]);
    runtime.scopes = ScopeSet::read_only([HEALTH_READ])?;
    let denied = audit::run_guarded(&request, &runtime)
        .await
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(denied.code, ErrorCode::AuthMissingScope);
    runtime.scopes = ScopeSet::local_with_live([ORDERS_LIVE_SUBMIT])?;
    let invalid = audit::run_guarded(&request, &runtime)
        .await
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(invalid.code, ErrorCode::OrderValidationFailed);

    let rows = runtime
        .audit_writer
        .tail_verified(AuditTailRequest::new(2))
        .await?;
    assert_eq!(rows.events.len(), 2);
    let refused = &rows.events[1].event;
    assert_eq!(refused.result_status, AuditResultStatus::DeniedScope);
    assert_eq!(refused.scopes, [ORDERS_LIVE_SUBMIT]);
    assert_eq!(refused.tool_name.as_deref(), Some("ibkr_live_order_submit"));
    let expected = runtime.audit_hmac_key.compute_account_id_hash("U1234567")?;
    assert_eq!(refused.account_id_hash.as_ref(), Some(&expected));
    assert_eq!(rows.events[0].event.error_code, Some(invalid.code));
    Ok(())
}

#[tokio::test]
async fn live_approvals_require_a_target_order_and_allowlisted_account() -> TestResult {
    let mut runtime = CliRuntime::load(None).await?;
    runtime.live_trading_config.enabled = true;
    runtime.live_trading_config.allowed_accounts = vec![AccountId::from_static("U1234567")];
    let request = |account, flags: &[&str]| {
        let mut args = vec![
            "approvals",
            "create",
            "--account",
            account,
            "--preview-id",
            "00000000-0000-0000-0000-000000000001",
        ];
        args.extend_from_slice(flags);
        parse(&args)
    };
    let invalid = request("U1234567", &["--live-modify", " "]);
    assert_eq!(
        audit::run_guarded(&invalid, &runtime)
            .await
            .err()
            .ok_or("command unexpectedly succeeded")?
            .code,
        ErrorCode::OrderValidationFailed
    );
    for flags in [
        &["--live-modify", "123"][..],
        &["--live-bracket"],
        &["--live-submit"],
    ] {
        let denied = request("U0000001", flags);
        assert_eq!(
            audit::run_guarded(&denied, &runtime)
                .await
                .err()
                .ok_or("command unexpectedly succeeded")?
                .code,
            ErrorCode::LiveTradingDisabled
        );
        let allowed = request("U1234567", flags);
        assert_eq!(
            audit::run_guarded(&allowed, &runtime)
                .await
                .err()
                .ok_or("command unexpectedly succeeded")?
                .code,
            ErrorCode::PaperApprovalRequired
        );
    }
    Ok(())
}

#[tokio::test]
async fn status_and_monitoring_use_distinct_scopes_without_changing_the_gate() -> TestResult {
    let mut runtime = CliRuntime::load(None).await?;
    let gate = runtime.audit_writer.live_kill_switch().await?;
    let recent = parse(&["audit", "tail", "--limit", "1", "--recent-only"]);
    let export = parse(&["audit", "export", "--limit", "1"]);
    audit::run_guarded(&parse(&["kill-switch", "status"]), &runtime).await?;
    audit::run_guarded(&recent, &runtime).await?;
    audit::run_guarded(&export, &runtime).await?;
    runtime.scopes = ScopeSet::read_only([HEALTH_READ])?;
    for request in [recent, export] {
        assert_eq!(
            audit::run_guarded(&request, &runtime)
                .await
                .err()
                .ok_or("command unexpectedly succeeded")?
                .code,
            ErrorCode::AuthMissingScope
        );
    }
    assert_eq!(
        runtime.audit_writer.live_kill_switch().await?.is_open(),
        gate.is_open()
    );
    assert!(runtime.audit_writer.verify_chain().await?.chain_valid);
    Ok(())
}

#[tokio::test]
async fn standalone_commands_cannot_be_routed_through_the_local_simulator() -> TestResult {
    let runtime = CliRuntime::load(None).await?;
    for args in [
        &["init"][..],
        &["sidecar", "revoke", "--settings", "unused"],
    ] {
        let error = audit::run_guarded(&parse(args), &runtime)
            .await
            .err()
            .ok_or("command unexpectedly succeeded")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }
    let error = run(parse(&["--config", "unused", "init"]))
        .await
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(error.message.contains("--directory"));
    Ok(())
}

#[test]
fn unserializable_json_has_a_dedicated_exit_code_and_safe_error() -> TestResult {
    let data = BTreeMap::from([(("not", "a key"), "sensitive")]);
    let error = output::print_output(true, "summary", &data)
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(error.code, ErrorCode::OutputUnsafe);
    assert_eq!(exit_code(&error), 6);
    assert!(!error.message.contains("sensitive"));
    Ok(())
}
