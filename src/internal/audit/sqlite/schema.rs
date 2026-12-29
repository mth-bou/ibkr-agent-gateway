//! SQLite connection policy and durable workflow migrations.

use super::{AuditContext, AuditHmacKey, SqliteAuditWriter, load_last_chain_hash};
use crate::internal::domain::GatewayError;
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::sync::Arc;

impl SqliteAuditWriter {
    /// Opens a SQLite audit writer and ensures the schema exists.
    ///
    /// Every pooled connection uses WAL and FULL commit synchronization for
    /// durable approval, idempotency and control state. In-memory databases
    /// remain nonpersistent. Filesystem and hardware durability are external.
    pub async fn connect(
        database_url: &str,
        audit_hmac_key: Arc<AuditHmacKey>,
    ) -> Result<Self, GatewayError> {
        let options = database_url
            .parse::<SqliteConnectOptions>()
            .audit_context("parse audit SQLite options")?
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .audit_context("open audit sqlite pool")?;

        let mut schema = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .audit_context("begin schema upgrade")?;
        query(include_str!("../migrations/0001_audit_events.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply audit schema migration")?;
        query(include_str!("../migrations/0002_paper_orders.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply order workflow schema migration")?;
        query(include_str!(
            "../migrations/0003_live_orders_reconciliation.sql"
        ))
        .execute(&mut *schema)
        .await
        .audit_context("apply live reconciliation schema migration")?;
        query(include_str!("../migrations/0004_order_groups.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply order group schema migration")?;
        query(include_str!("../migrations/0005_approval_reservations.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply approval reservation migration")?;
        query(include_str!("../migrations/0006_gateway_controls.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply runtime control migration")?;
        query(include_str!(
            "../migrations/0007_live_execution_reservations.sql"
        ))
        .execute(&mut *schema)
        .await
        .audit_context("apply live execution reservation migration")?;
        query(include_str!("../migrations/0008_broker_order_tickets.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply broker ticket migration")?;
        query(include_str!("../migrations/0009_ticket_cancellations.sql"))
            .execute(&mut *schema)
            .await
            .audit_context("apply ticket cancellation migration")?;
        ensure_order_idempotency_columns(&mut schema).await?;
        ensure_group_lookup(&mut schema).await?;
        // A wall-clock second is not a unique version for concurrent broker observations.
        if query("SELECT 1 FROM pragma_table_info('live_orders_pending') WHERE name = 'revision'")
            .fetch_optional(&mut *schema)
            .await
            .audit_context("inspect backlog revision")?
            .is_none()
        {
            query("ALTER TABLE live_orders_pending ADD COLUMN revision BLOB NOT NULL DEFAULT X''")
                .execute(&mut *schema)
                .await
                .audit_context("add backlog revision")?;
        }
        // Older projections counted a partial bracket as a single order.
        // Revisit only classified group receipts, once per database.
        if query(
            "INSERT OR IGNORE INTO gateway_controls(control_name,payload_json)
                  VALUES ('bracket_usage_v2','true')",
        )
        .execute(&mut *schema)
        .await
        .audit_context("record bracket projection upgrade")?
        .rows_affected()
            == 1
        {
            query(
                "UPDATE order_idempotency_records SET usage_count=NULL
                   WHERE status='submitted' AND workflow_kind='live' AND usage_count IS NOT NULL
                     AND CASE WHEN json_valid(payload_json)
                       THEN json_type(payload_json, '$.broker_order_ids') IS NOT NULL ELSE 0 END",
            )
            .execute(&mut *schema)
            .await
            .audit_context("invalidate legacy bracket projections")?;
        }
        // Older versions also locked the account for a pending cancellation.
        // Leave the per-request record intact to prevent a duplicate DELETE.
        query(
            "DELETE FROM live_execution_reservations AS r WHERE EXISTS (
            SELECT 1 FROM order_idempotency_records AS i
            WHERE i.idempotency_key = r.idempotency_key
              AND i.workflow_kind = 'live' AND i.operation = 'cancel')",
        )
        .execute(&mut *schema)
        .await
        .audit_context("release legacy account-wide cancel reservations")?;
        schema
            .commit()
            .await
            .audit_context("commit schema upgrade")?;

        load_last_chain_hash(&pool).await?;

        Ok(Self {
            pool,
            audit_hmac_key,
        })
    }
}

async fn ensure_order_idempotency_columns(
    tx: &mut sqlx_sqlite::SqliteConnection,
) -> Result<(), GatewayError> {
    // Column discovery and ALTER TABLE share the schema writer lock.
    let columns = query("PRAGMA table_info(order_idempotency_records)")
        .fetch_all(&mut *tx)
        .await
        .audit_context("inspect receipt columns")?
        .into_iter()
        .map(|row| row.try_get::<String, _>("name"))
        .collect::<Result<std::collections::BTreeSet<_>, _>>()
        .audit_context("decode receipt columns")?;
    for (name, ddl) in [
        (
            "status",
            "ALTER TABLE order_idempotency_records ADD COLUMN status TEXT NOT NULL DEFAULT 'submitted'",
        ),
        (
            "updated_at",
            "ALTER TABLE order_idempotency_records ADD COLUMN updated_at INTEGER",
        ),
        (
            "failure_json",
            "ALTER TABLE order_idempotency_records ADD COLUMN failure_json TEXT",
        ),
        (
            "tracking_indexed",
            "ALTER TABLE order_idempotency_records ADD COLUMN tracking_indexed INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "usage_count",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_count INTEGER",
        ),
        (
            "usage_account",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_account TEXT",
        ),
        (
            "usage_amount",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_amount TEXT",
        ),
        (
            "usage_currency",
            "ALTER TABLE order_idempotency_records ADD COLUMN usage_currency TEXT",
        ),
        (
            "operation",
            "ALTER TABLE order_idempotency_records ADD COLUMN operation TEXT",
        ),
        (
            "workflow_kind",
            "ALTER TABLE order_idempotency_records ADD COLUMN workflow_kind TEXT",
        ),
    ] {
        if !columns.contains(name) {
            query(ddl)
                .execute(&mut *tx)
                .await
                .audit_context("add order idempotency column")?;
        }
    }

    for statement in [
        "CREATE INDEX IF NOT EXISTS unindexed_usage ON order_idempotency_records(usage_count) WHERE status='submitted' AND usage_count IS NULL",
        "CREATE INDEX IF NOT EXISTS incomplete_brackets ON order_idempotency_records(usage_account,created_at) WHERE status='submitted' AND usage_count<0",
        "CREATE INDEX IF NOT EXISTS live_usage ON order_idempotency_records(usage_account,created_at,usage_count,usage_currency,usage_amount) WHERE status='submitted' AND usage_count>0",
        "CREATE INDEX IF NOT EXISTS legacy_tracking ON order_idempotency_records(created_at,updated_at) WHERE status='submitted' AND workflow_kind IS NULL AND tracking_indexed=0",
        "CREATE INDEX IF NOT EXISTS unresolved_receipts ON order_idempotency_records(status,created_at)",
        "CREATE INDEX IF NOT EXISTS missing_receipt_timestamp ON order_idempotency_records(updated_at) WHERE updated_at IS NULL",
    ] {
        query(statement)
            .execute(&mut *tx)
            .await
            .audit_context("index order receipts")?;
    }
    query("UPDATE order_idempotency_records SET updated_at = created_at WHERE updated_at IS NULL")
        .execute(&mut *tx)
        .await
        .audit_context("backfill order idempotency updated_at")?;
    Ok(())
}

async fn ensure_group_lookup(tx: &mut sqlx_sqlite::SqliteConnection) -> Result<(), GatewayError> {
    // Migrate once under the same schema lock as the receipt columns. Keep
    // invalid historical rows for inspection without parsing them on every submit.
    if query("SELECT 1 FROM pragma_table_info('order_groups') WHERE name = 'parent_preview_id'")
        .fetch_optional(&mut *tx)
        .await
        .audit_context("inspect bracket lookup")?
        .is_none()
    {
        query("ALTER TABLE order_groups ADD COLUMN parent_preview_id TEXT")
            .execute(&mut *tx)
            .await
            .audit_context("add bracket lookup")?;
        query("UPDATE order_groups SET parent_preview_id = json_extract(payload_json, '$.preview.parent.preview_id')
               WHERE json_valid(payload_json)")
            .execute(&mut *tx).await.audit_context("index historical brackets")?;
    }
    query("CREATE INDEX IF NOT EXISTS bracket_by_parent ON order_groups(parent_preview_id)")
        .execute(&mut *tx)
        .await
        .audit_context("index bracket parents")?;
    Ok(())
}
