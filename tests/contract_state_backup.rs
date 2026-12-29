use ibkr_agent_gateway::{
    audit::{AuditHmacKey, SqliteAuditWriter, restore_state},
    orders::IdempotencyKey,
};
use std::{path::PathBuf, sync::Arc};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Temp(PathBuf);
impl Temp {
    fn new() -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!("ibkr-state-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn full_state_restores_receipts_and_uncertainty_without_enabling_writes() -> TestResult {
    let temp = Temp::new()?;
    let key = Arc::new(AuditHmacKey::new(vec![42; 32])?);
    let writer = SqliteAuditWriter::connect(
        &format!("sqlite://{}?mode=rwc", temp.file("source.sqlite").display()),
        key.clone(),
    )
    .await?;
    let complete = IdempotencyKey::new("complete")?;
    writer.insert_order_pending(&complete, "hash").await?;
    writer
        .complete_order_idempotency(
            &complete,
            "hash",
            &serde_json::json!({"broker_order_id":"123"}),
        )
        .await?;
    writer
        .insert_order_pending(&IdempotencyKey::new("uncertain")?, "pending")
        .await?;
    let report = writer.backup_state(&temp.file("backup.ibkr")).await?;
    assert!(report.bytes > 0);
    assert_eq!(report.sha256.len(), 64);
    let restored = restore_state(
        &temp.file("backup.ibkr"),
        &temp.file("restored.sqlite"),
        key.clone(),
    )
    .await?;
    assert!(restored.writes_blocked);
    assert_eq!(restored.backup, report);
    let db = SqliteAuditWriter::connect(
        &format!("sqlite://{}", temp.file("restored.sqlite").display()),
        key,
    )
    .await?;
    assert_eq!(
        db.replay_order_idempotency(&complete, "hash")
            .await?
            .ok_or("receipt")?["broker_order_id"],
        "123"
    );
    assert_eq!(db.pending_order_idempotency_records().await?.len(), 1);
    assert!(db.workflow_writes_blocked().await?);
    assert!(
        db.insert_order_pending(&IdempotencyKey::new("new")?, "new")
            .await
            .is_err()
    );
    assert!(db.verify_chain().await?.chain_valid);
    Ok(())
}

#[tokio::test]
async fn backup_authentication_and_no_overwrite_are_enforced() -> TestResult {
    let temp = Temp::new()?;
    let key = Arc::new(AuditHmacKey::new(vec![1; 32])?);
    let writer = SqliteAuditWriter::connect(
        &format!("sqlite://{}?mode=rwc", temp.file("source.sqlite").display()),
        key.clone(),
    )
    .await?;
    let backup = temp.file("backup.ibkr");
    writer.backup_state(&backup).await?;
    let bytes = std::fs::read(&backup)?;
    assert!(writer.backup_state(&backup).await.is_err());
    assert_eq!(std::fs::read(&backup)?, bytes);
    for suffix in ["-wal", "-shm", "-journal"] {
        let target = temp.file(&format!("orphan{suffix}.sqlite"));
        let orphan = temp.file(&format!("orphan{suffix}.sqlite{suffix}"));
        std::fs::write(&orphan, b"existing")?;
        assert!(restore_state(&backup, &target, key.clone()).await.is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read(orphan)?, b"existing");
    }
    let target = temp.file("state.sqlite");
    assert!(
        restore_state(&backup, &target, Arc::new(AuditHmacKey::new(vec![2; 32])?))
            .await
            .is_err()
    );
    assert!(!target.exists());
    let mut corrupt = bytes.clone();
    let index = corrupt.len() / 2;
    corrupt[index] ^= 1;
    let bad = temp.file("corrupt.ibkr");
    std::fs::write(&bad, corrupt)?;
    assert!(restore_state(&bad, &target, key.clone()).await.is_err());
    assert!(!target.exists());
    std::fs::write(&target, b"existing")?;
    assert!(restore_state(&backup, &target, key).await.is_err());
    assert_eq!(std::fs::read(&target)?, b"existing");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&backup)?.permissions().mode() & 0o777,
            0o600
        );
    }
    Ok(())
}

#[tokio::test]
async fn incomplete_envelopes_and_ephemeral_databases_are_refused() -> TestResult {
    let temp = Temp::new()?;
    let key = Arc::new(AuditHmacKey::new(vec![42; 32])?);
    let memory = SqliteAuditWriter::connect("sqlite::memory:", key.clone()).await?;
    assert!(
        memory
            .backup_state(&temp.file("memory.ibkr"))
            .await
            .is_err()
    );
    for (index, data) in [
        b"".as_slice(),
        b"unrecognized state backup",
        b"IBKR_STATE_V9\nthis payload is long enough to exercise the envelope version check",
        b"IBKR_STATE_V1\nshort",
    ]
    .iter()
    .enumerate()
    {
        let input = temp.file(&format!("bad-{index}"));
        std::fs::write(&input, data)?;
        let output = temp.file(&format!("out-{index}"));
        assert!(restore_state(&input, &output, key.clone()).await.is_err());
        assert!(!output.exists());
    }
    Ok(())
}

#[tokio::test]
async fn offline_cli_backups_restore_without_broker_configuration() -> TestResult {
    use tokio::{
        process::Command,
        time::{Duration, timeout},
    };
    let temp = Temp::new()?;
    let secret = "synthetic-offline-state-test-key-000001";
    let source = temp.file("source.sqlite");
    let writer = SqliteAuditWriter::connect(
        &format!("sqlite://{}?mode=rwc", source.display()),
        Arc::new(AuditHmacKey::new(secret.as_bytes().to_vec())?),
    )
    .await?;
    writer
        .insert_order_pending(&IdempotencyKey::new("pending")?, "request")
        .await?;
    let backup = temp.file("backup.ibkr");
    let restored = temp.file("restored.sqlite");
    for (action, flag, input, output) in [
        ("backup", "--database", &source, &backup),
        ("restore", "--input", &backup, &restored),
    ] {
        let result = timeout(
            Duration::from_secs(10),
            Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
                .args(["--json", "state", action, flag])
                .arg(input)
                .arg("--output")
                .arg(output)
                .args(["--hmac-secret-env", "IBKR_STATE_TEST_KEY"])
                .env("IBKR_STATE_TEST_KEY", secret)
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        if action == "restore" {
            assert_eq!(report["writes_blocked"], true);
        }
        assert!(!String::from_utf8_lossy(&result.stdout).contains(secret));
        assert!(!String::from_utf8_lossy(&result.stdout).contains("source.sqlite"));
    }
    let missing = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args(["state", "backup", "--database"])
        .arg(&source)
        .arg("--output")
        .arg(temp.file("missing-key.ibkr"))
        .args(["--hmac-secret-env", "IBKR_STATE_TEST_KEY"])
        .env_remove("IBKR_STATE_TEST_KEY")
        .kill_on_drop(true)
        .output()
        .await?;
    assert!(!missing.status.success());
    assert!(!temp.file("missing-key.ibkr").exists());
    let configured = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .arg("--config")
        .arg(temp.file("missing-config.yaml"))
        .args(["state", "backup", "--database"])
        .arg(&source)
        .arg("--output")
        .arg(temp.file("config.ibkr"))
        .args(["--hmac-secret-env", "IBKR_STATE_TEST_KEY"])
        .env("IBKR_STATE_TEST_KEY", secret)
        .kill_on_drop(true)
        .output()
        .await?;
    assert!(!configured.status.success());
    assert!(!temp.file("config.ibkr").exists());
    assert!(String::from_utf8_lossy(&configured.stderr).contains("does not accept --config"));
    Ok(())
}

#[tokio::test]
async fn maintenance_refuses_invalid_key_references_and_authenticated_non_database_payloads()
-> TestResult {
    use hmac::Mac;
    let temp = Temp::new()?;
    for (name, value) in [
        ("BAD=NAME", None),
        ("", None),
        ("IBKR_STATE_TEST_SHORT", Some("short")),
    ] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        command
            .args(["--json", "state", "backup", "--database"])
            .arg(temp.file("absent.sqlite"))
            .arg("--output")
            .arg(temp.file("refused.ibkr"))
            .arg("--hmac-secret-env")
            .arg(name)
            .kill_on_drop(true);
        if let Some(value) = value {
            command.env(name, value);
        }
        let result = command.output().await?;
        assert!(!result.status.success());
        assert!(!temp.file("refused.ibkr").exists());
        assert!(String::from_utf8_lossy(&result.stderr).contains("CONFIG_INVALID"));
    }
    let key = Arc::new(AuditHmacKey::new(vec![42; 32])?);
    let mut payload = b"IBKR_STATE_V1\nnot a SQLite database".to_vec();
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&[42; 32])?;
    mac.update(&payload);
    payload.extend_from_slice(&mac.finalize().into_bytes());
    std::fs::write(temp.file("authenticated-invalid.ibkr"), payload)?;
    assert!(
        restore_state(
            &temp.file("authenticated-invalid.ibkr"),
            &temp.file("invalid.sqlite"),
            key
        )
        .await
        .is_err()
    );
    assert!(!temp.file("invalid.sqlite").exists());
    Ok(())
}

#[test]
fn private_key_file_is_shared_by_the_runtime_and_offline_maintenance() -> TestResult {
    use std::{fs, process::Command};
    let temp = Temp::new()?;
    let key = temp.file("audit.key");
    let secret = "synthetic-persistent-profile-key-000001";
    let config = temp.file("gateway.json");
    let database = temp.file("state.sqlite");
    let mut profile = serde_json::json!({
        "broker":{"backend":"fake"},
        "audit":{"sqlite_path":database,"hmac_secret_file":key},
        "auth":{"profile":"read-only"}
    });
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
            .arg("--config")
            .arg(&config)
            .args(["health", "--json"])
            .output()
    };
    fs::write(&config, serde_json::to_vec(&profile)?)?;
    assert!(!run()?.status.success());
    fs::write(&key, format!("{secret}\r\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644))?;
        assert!(!run()?.status.success());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    }
    let output = run()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let backup = temp.file("state.ibkr");
    let result = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args(["state", "backup", "--database"])
        .arg(&database)
        .arg("--output")
        .arg(&backup)
        .arg("--hmac-secret-file")
        .arg(&key)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains(secret));
    let restore = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"))
        .args(["state", "restore", "--input"])
        .arg(&backup)
        .arg("--output")
        .arg(temp.file("copy.sqlite"))
        .args(["--hmac-secret-env", "TEST_BACKUP_KEY"])
        .env("TEST_BACKUP_KEY", secret)
        .output()?;
    assert!(restore.status.success());
    for invalid in [
        String::new(),
        "too-short".into(),
        "x".repeat(4097),
        format!("{secret}\nsecond-line"),
    ] {
        fs::write(&key, invalid)?;
        let result = run()?;
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(secret));
    }
    fs::write(&key, secret)?;
    profile["audit"]["hmac_secret_env"] = "HOME".into();
    fs::write(&config, serde_json::to_vec(&profile)?)?;
    assert!(!run()?.status.success());
    Ok(())
}

#[cfg(feature = "unstable-internal-test-support")]
#[tokio::test]
async fn offline_resolution_requires_confirmation_and_retires_only_the_verified_key() -> TestResult
{
    use ibkr_agent_gateway::testing::{
        audit::{
            AuditTailRequest, OrderIdempotencyOperation, OrderIdempotencyRecoveryContext,
            OrderIdempotencyWorkflow,
        },
        domain::{AccountId, ErrorCode, GatewayError, LocalUserId},
        orders::KillSwitch,
    };
    use tokio::process::Command;

    let temp = Temp::new()?;
    let database = temp.file("runtime.sqlite");
    let secret = "synthetic-resolution-test-hmac-key-001";
    let db = SqliteAuditWriter::connect(
        &format!("sqlite://{}?mode=rwc", database.display()),
        Arc::new(AuditHmacKey::new(secret.as_bytes().to_vec())?),
    )
    .await?;
    let account = AccountId::from_static("U1234567");
    let context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Live,
        operation: OrderIdempotencyOperation::Submit,
        account_id: account.clone(),
        broker_order_id: None,
    };
    let id = IdempotencyKey::new("unresolved-private-order")?;
    let hash = "request";
    db.insert_order_pending_with_context(&id, hash, Some(&context))
        .await?;
    let run = |account: &str, key: &str, confirm: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ibkr-agent"));
        cmd.args(["--json", "state", "resolve-live", "--database"])
            .arg(&database)
            .args([
                "--account",
                account,
                "--idempotency-key",
                id.as_str(),
                "--hmac-secret-env",
                "IBKR_STATE_TEST_KEY",
                "--evidence-reference",
                "private-incident-reference",
            ])
            .env("IBKR_STATE_TEST_KEY", key)
            .kill_on_drop(true);
        if confirm {
            cmd.arg("--confirm-not-applied");
        }
        async move { cmd.output().await }
    };
    let operator = LocalUserId::from_static("operator");
    db.set_live_kill_switch(&KillSwitch::closed(operator.clone(), "incident"))
        .await?;
    // A freshly pending writer may still be in flight.
    assert!(!run(account.as_str(), secret, true).await?.status.success());
    db.mark_order_failed_after_writer(
        &id,
        hash,
        &GatewayError::new(ErrorCode::BrokerResponseInvalid, "warning", false, None),
    )
    .await?;
    db.set_live_kill_switch(&KillSwitch::open(operator.clone(), "test"))
        .await?;
    assert!(!run(account.as_str(), secret, true).await?.status.success());
    db.set_live_kill_switch(&KillSwitch::closed(operator, "incident"))
        .await?;
    assert!(!run(account.as_str(), secret, false).await?.status.success());
    assert!(
        !run(
            account.as_str(),
            "different-resolution-test-hmac-key-001",
            true
        )
        .await?
        .status
        .success()
    );
    assert!(!run("U7654321", secret, true).await?.status.success());
    assert_eq!(db.pending_order_idempotency_records().await?.len(), 1);
    let next = IdempotencyKey::new("fresh")?;
    assert!(
        db.insert_order_pending_with_context(&next, "next", Some(&context))
            .await
            .is_err()
    );
    // Even a confirmed operator action must not discard a reservation if
    // the local chain is broken or the database is a quarantined restore.
    let pool =
        sqlx_sqlite::SqlitePool::connect(&format!("sqlite://{}", database.display())).await?;
    for (setup, cleanup, expected) in [
        (
            "INSERT INTO gateway_controls VALUES ('restoration_quarantine','true')",
            "DELETE FROM gateway_controls WHERE control_name='restoration_quarantine'",
            ErrorCode::ReadonlyWriteForbidden,
        ),
        (
            "INSERT INTO audit_events(event_id,event_type,timestamp,payload_json) VALUES('broken','test',0,'{}')",
            "DELETE FROM audit_events WHERE event_id='broken'",
            ErrorCode::AuditChainInvalid,
        ),
    ] {
        sqlx_core::query::query(setup).execute(&pool).await?;
        let refused = run(account.as_str(), secret, true).await?;
        assert!(!refused.status.success());
        let error: serde_json::Value = serde_json::from_slice(&refused.stderr)?;
        assert_eq!(error["code"], serde_json::to_value(expected)?);
        assert_eq!(db.pending_order_idempotency_records().await?.len(), 1);
        sqlx_core::query::query(cleanup).execute(&pool).await?;
    }
    pool.close().await;
    let result = run(account.as_str(), secret, true).await?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(report["status"], "resolved_not_applied");
    assert!(!db.live_kill_switch().await?.is_open());
    assert!(!run(account.as_str(), secret, true).await?.status.success());
    assert!(db.pending_order_idempotency_records().await?.is_empty());
    assert_eq!(
        db.replay_order_idempotency(&id, hash)
            .await
            .err()
            .map(|e| e.code),
        Some(ErrorCode::PaperIdempotencyConflict)
    );
    assert!(
        db.complete_order_idempotency(&id, hash, &serde_json::json!({}))
            .await
            .is_err()
    );
    let tail = db.tail_verified(AuditTailRequest::new(10)).await?;
    assert_eq!(tail.events.len(), 1);
    let event = serde_json::to_value(&tail.events[0].event)?;
    assert_eq!(event["event_id"], report["audit_event_id"]);
    assert_eq!(event["metadata"]["resolution"], "not_applied");
    for private in [
        id.as_str(),
        account.as_str(),
        secret,
        "private-incident-reference",
    ] {
        assert!(!event.to_string().contains(private));
        assert!(!report.to_string().contains(private));
    }
    db.insert_order_pending_with_context(&next, "next", Some(&context))
        .await?;
    Ok(())
}

#[cfg(feature = "unstable-internal-test-support")]
#[tokio::test]
async fn upgrade_keeps_cancel_idempotency_but_only_reserves_exposure_for_writes() -> TestResult {
    use ibkr_agent_gateway::testing::{
        audit::{
            OrderIdempotencyOperation, OrderIdempotencyRecoveryContext, OrderIdempotencyWorkflow,
        },
        domain::{AccountId, BrokerOrderId, ErrorCode},
    };
    let temp = Temp::new()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        temp.file("upgrade.sqlite").display()
    );
    let key = Arc::new(AuditHmacKey::ephemeral()?);
    let account = AccountId::from_static("U1234567");
    let writer = SqliteAuditWriter::connect(&url, key.clone()).await?;
    let cancel = IdempotencyKey::new("legacy-cancel")?;
    let context = OrderIdempotencyRecoveryContext {
        workflow: OrderIdempotencyWorkflow::Live,
        operation: OrderIdempotencyOperation::Cancel,
        account_id: account.clone(),
        broker_order_id: Some(BrokerOrderId::from_static("777")),
    };
    writer
        .insert_order_pending_with_context(&cancel, "cancel", Some(&context))
        .await?;
    let pool = sqlx_sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    sqlx_core::query::query(
        "INSERT INTO live_execution_reservations(account_id_hash,idempotency_key) VALUES (?1,?2)",
    )
    .bind(writer.compute_account_id_hash(account.as_str())?.as_str())
    .bind(cancel.as_str())
    .execute(&pool)
    .await?;
    pool.close().await;
    drop(writer);
    let writer = SqliteAuditWriter::connect(&url, key.clone()).await?;
    assert!(
        writer
            .replay_order_idempotency(&cancel, "cancel")
            .await
            .is_err()
    );
    let submit = OrderIdempotencyRecoveryContext {
        operation: OrderIdempotencyOperation::Submit,
        broker_order_id: None,
        ..context
    };
    writer
        .insert_order_pending_with_context(&IdempotencyKey::new("first")?, "submit", Some(&submit))
        .await?;
    let reopened = SqliteAuditWriter::connect(&url, key).await?;
    let next = reopened
        .insert_order_pending_with_context(&IdempotencyKey::new("second")?, "submit", Some(&submit))
        .await;
    assert_eq!(
        next.err().map(|error| error.code),
        Some(ErrorCode::LiveLimitRefused)
    );
    Ok(())
}

#[tokio::test]
async fn non_file_sources_leave_no_restore_artifacts() -> TestResult {
    let dir = Temp::new()?;
    let destination = dir.file("unsafe.sqlite");
    let result = restore_state(&dir.0, &destination, Arc::new(AuditHmacKey::ephemeral()?)).await;
    assert!(result.is_err());
    assert!(!destination.exists());
    assert_eq!(std::fs::read_dir(&dir.0)?.count(), 0);
    Ok(())
}
