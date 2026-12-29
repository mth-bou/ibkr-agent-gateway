use ibkr_agent_gateway::testing::observability::{MetricEvent, StructuredLogEvent};
use std::collections::BTreeMap;

#[test]
fn structured_logs_redact_tokens_cookies_and_local_paths() {
    let fields = BTreeMap::from([
        ("authorization".to_string(), "Bearer raw-token".to_string()),
        ("cookie".to_string(), "ibkr=session".to_string()),
        (
            "config_path".to_string(),
            "/home/user/.ibkr/config".to_string(),
        ),
        ("tool_name".to_string(), "ibkr_health".to_string()),
    ]);

    let event = StructuredLogEvent::new("broker_request", fields);

    assert_eq!(event.fields["authorization"], "[REDACTED]");
    assert_eq!(event.fields["cookie"], "[REDACTED]");
    assert_eq!(event.fields["config_path"], "[REDACTED]");
    assert_eq!(event.fields["tool_name"], "ibkr_health");
}

#[test]
fn logs_and_metrics_apply_the_same_secret_value_policy() {
    for value in [
        "Basic fixture-only",
        "ACCESS_TOKEN=fixture",
        "Authorization: fixture",
        "Password: fixture",
        "api_key=fixture",
        "/Users/fixture",
        "client_secret",
        "refresh_token",
    ] {
        let fields = BTreeMap::from([("detail".to_owned(), value.to_owned())]);
        let event = StructuredLogEvent::new("broker_request", fields.clone());
        assert_eq!(event.fields["detail"], "[REDACTED]");
        assert!(MetricEvent::new("ibkr_tool_latency_ms", fields, 42.0).is_err());
    }
}

#[test]
fn metric_labels_reject_account_ids_and_tokens() {
    let labels = BTreeMap::from([
        ("tool".to_string(), "ibkr_orders_list".to_string()),
        ("account".to_string(), "DU1234567".to_string()),
    ]);

    assert!(MetricEvent::new("ibkr_tool_latency_ms", labels, 42.0).is_err());

    let labels = BTreeMap::from([
        ("tool".to_string(), "ibkr_orders_list".to_string()),
        ("result".to_string(), "refused".to_string()),
    ]);
    assert!(MetricEvent::new("ibkr_tool_latency_ms", labels, 42.0).is_ok());
}

struct Diagnostics(std::sync::mpsc::Sender<String>);

impl tracing::Subscriber for Diagnostics {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        matches!(metadata.target(), "audit" | "backend.fake")
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let _ = self.0.send(format!("{event:?}"));
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn storage_diagnostics_never_trace_raw_keys_payloads_or_sqlite_messages()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::{
        audit::{AuditHmacKey, AuditTailRequest, SqliteAuditWriter},
        orders::IdempotencyKey,
    };
    use serde_json::json;
    use sqlx_core::query::query;
    use sqlx_sqlite::SqlitePool;
    use std::sync::{Arc, mpsc};

    let url = "sqlite:file:log_redaction?mode=memory&cache=shared";
    let writer = SqliteAuditWriter::connect(url, Arc::new(AuditHmacKey::ephemeral()?)).await?;
    let pool = SqlitePool::connect(url).await?;
    let key = IdempotencyKey::new("private-key-fixture")?;
    writer
        .insert_order_idempotency(&key, "hash", &json!({}))
        .await?;
    query("UPDATE order_idempotency_records SET payload_json='not-json'")
        .execute(&pool)
        .await?;
    query("INSERT INTO audit_events (event_id, event_type, timestamp, payload_json) VALUES ('event','test',1,?1)")
        .bind(json!({"event_type": "private-value-fixture"}).to_string())
        .execute(&pool).await?;
    query("CREATE TRIGGER reject_update BEFORE UPDATE ON order_idempotency_records BEGIN SELECT RAISE(FAIL, 'private-sqlite-fixture'); END")
        .execute(&pool).await?;

    let (sender, receiver) = mpsc::channel();
    let _guard = tracing::subscriber::set_default(Diagnostics(sender));
    assert!(writer.replay_order_idempotency(&key, "hash").await.is_err());
    assert!(writer.tail(AuditTailRequest::new(1)).await.is_err());
    assert!(
        writer
            .complete_order_idempotency(&key, "hash", &json!({}))
            .await
            .is_err()
    );
    let diagnostics = receiver.try_iter().collect::<Vec<_>>().join("\n");
    assert!(diagnostics.contains("idempotency result"));
    assert!(diagnostics.contains("sequence_id"));
    assert!(diagnostics.contains("complete order idempotency record"));
    assert!(!diagnostics.contains("private-"));
    assert!(diagnostics.contains("sqlite_code"));
    Ok(())
}

#[tokio::test]
async fn fixture_diagnostics_keep_the_expected_filename_without_private_paths_or_values()
-> Result<(), Box<dyn std::error::Error>> {
    use ibkr_agent_gateway::testing::backend::{FakeBackend, FakeFixtureStore, IbkrBackend};
    let root = std::env::temp_dir().join(format!("private-root-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let _guard = tracing::subscriber::set_default(Diagnostics(sender));
    for contents in [None, Some("invalid"), Some(r#""private-value""#)] {
        if let Some(contents) = contents {
            std::fs::write(root.join("accounts_success.json"), contents)?;
        }
        let backend = FakeBackend::new(FakeFixtureStore::new(&root));
        let error = backend
            .list_accounts()
            .await
            .err()
            .ok_or("invalid fixture accepted")?;
        assert!(error.message.contains("accounts_success.json"));
        assert!(!serde_json::to_string(&error)?.contains("private-"));
        assert!(
            error
                .user_action
                .is_some_and(|action| action.contains("broker.fixture_root"))
        );
    }
    let diagnostics = receiver.try_iter().collect::<Vec<_>>().join("\n");
    assert!(diagnostics.contains("error_kind") && diagnostics.contains("column"));
    assert!(!diagnostics.contains("private-"));
    std::fs::remove_dir_all(root)?;
    Ok(())
}
