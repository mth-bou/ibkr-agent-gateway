//! Durable complete broker tickets. Reservations survive process termination.

use super::SqliteAuditWriter;
use super::sqlite::map_audit_error;
use crate::internal::domain::{AccountId, BrokerOrderId, ErrorCode, GatewayError, ValidatedOrder};
use crate::internal::orders::IdempotencyKey;
use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, row::Row};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct BrokerOrderTicket {
    pub order: ValidatedOrder,
    pub client_order_id: IdempotencyKey,
}

impl SqliteAuditWriter {
    pub(crate) async fn save_broker_ticket(
        &self,
        gateway: &str,
        broker_order_id: &BrokerOrderId,
        ticket: &BrokerOrderTicket,
        ready: bool,
    ) -> Result<(), GatewayError> {
        let hash = self
            .compute_account_id_hash(&format!("{gateway}\0{}", ticket.order.account_id.as_str()))?;
        let payload = serde_json::to_string(ticket).map_err(|_| ticket_unavailable())?;
        query("INSERT INTO broker_order_tickets (account_hash, broker_order_id, payload_json, state) VALUES (?1, ?2, ?3, ?4)")
            .bind(hash.as_str()).bind(broker_order_id.as_str()).bind(payload)
            .bind(if ready { "ready" } else { "blocked" })
            .execute(&self.pool).await.map_err(|e| map_audit_error(e, "save broker ticket"))?;
        Ok(())
    }

    pub(crate) async fn reserve_broker_ticket(
        &self,
        gateway: &str,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
    ) -> Result<BrokerOrderTicket, GatewayError> {
        let hash = self.compute_account_id_hash(&format!("{gateway}\0{}", account_id.as_str()))?;
        let row = query(
            "UPDATE broker_order_tickets SET state = 'modifying'
            WHERE account_hash = ?1 AND broker_order_id = ?2 AND state = 'ready'
              AND NOT EXISTS (SELECT 1 FROM broker_ticket_cancellations
                              WHERE account_hash = ?1 AND broker_order_id = ?2)
            RETURNING payload_json",
        )
        .bind(hash.as_str())
        .bind(broker_order_id.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| map_audit_error(e, "reserve broker ticket"))?
        .ok_or_else(ticket_unavailable)?;
        let payload: String = row
            .try_get("payload_json")
            .map_err(|e| map_audit_error(e, "decode broker ticket"))?;
        let ticket: BrokerOrderTicket =
            serde_json::from_str(&payload).map_err(|_| ticket_unavailable())?;
        if ticket.order.account_id != *account_id {
            return Err(ticket_unavailable());
        }
        Ok(ticket)
    }

    pub(crate) async fn finish_broker_ticket(
        &self,
        gateway: &str,
        broker_order_id: &BrokerOrderId,
        ticket: &BrokerOrderTicket,
    ) -> Result<(), GatewayError> {
        let hash = self
            .compute_account_id_hash(&format!("{gateway}\0{}", ticket.order.account_id.as_str()))?;
        let payload = serde_json::to_string(ticket).map_err(|_| ticket_unavailable())?;
        let result = query("UPDATE broker_order_tickets SET payload_json = ?3, state = 'ready' WHERE account_hash = ?1 AND broker_order_id = ?2 AND state = 'modifying'")
            .bind(hash.as_str()).bind(broker_order_id.as_str()).bind(payload)
            .execute(&self.pool).await.map_err(|e| map_audit_error(e, "complete broker ticket"))?;
        if result.rows_affected() != 1 {
            return Err(ticket_unavailable());
        }
        Ok(())
    }

    pub(crate) async fn reserve_cancellation(
        &self,
        gateway: &str,
        account_id: &AccountId,
        broker_order_id: &BrokerOrderId,
    ) -> Result<Cancellation, GatewayError> {
        let hash = self.compute_account_id_hash(&format!("{gateway}\0{}", account_id.as_str()))?;
        let cancellation = Cancellation {
            account_hash: hash.as_str().to_owned(),
            broker_order_id: broker_order_id.clone(),
            attempt_id: Uuid::new_v4().to_string(),
        };
        query("INSERT INTO broker_ticket_cancellations (account_hash, broker_order_id, attempt_id) VALUES (?1,?2,?3)")
            .bind(&cancellation.account_hash).bind(broker_order_id.as_str()).bind(&cancellation.attempt_id)
            .execute(&self.pool).await.map_err(|e|map_audit_error(e,"reserve cancellation"))?;
        Ok(cancellation)
    }

    pub(crate) async fn release_unsent_cancellation(
        &self,
        cancellation: Cancellation,
    ) -> Result<(), GatewayError> {
        query("DELETE FROM broker_ticket_cancellations WHERE account_hash=?1 AND broker_order_id=?2 AND attempt_id=?3")
            .bind(cancellation.account_hash).bind(cancellation.broker_order_id.as_str()).bind(cancellation.attempt_id)
            .execute(&self.pool).await.map_err(|e|map_audit_error(e,"release unsent cancellation"))?;
        Ok(())
    }
}

pub(crate) struct Cancellation {
    account_hash: String,
    broker_order_id: BrokerOrderId,
    attempt_id: String,
}

pub(crate) fn ticket_unavailable() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        "A complete, confirmed gateway broker ticket is required for modification",
        false,
        Some("Reconcile unknown or uncertain orders directly with the broker".to_string()),
    )
}

#[tokio::test]
async fn unsent_cancel_only_releases_its_own_attempt() -> Result<(), Box<dyn std::error::Error>> {
    let db = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(super::AuditHmacKey::ephemeral()?),
    )
    .await?;
    let account = AccountId::from_static("U1234567");
    let id = BrokerOrderId::from_static("123");
    let first = db.reserve_cancellation("gateway", &account, &id).await?;
    let second = db.reserve_cancellation("gateway", &account, &id).await?;
    db.release_unsent_cancellation(first).await?;
    let row = query("SELECT attempt_id FROM broker_ticket_cancellations")
        .fetch_one(db.test_pool())
        .await?;
    assert_eq!(row.try_get::<String, _>(0)?, second.attempt_id);
    db.release_unsent_cancellation(second).await?;
    assert!(
        query("SELECT 1 FROM broker_ticket_cancellations")
            .fetch_optional(db.test_pool())
            .await?
            .is_none()
    );
    Ok(())
}
