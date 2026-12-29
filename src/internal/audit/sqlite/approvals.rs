//! Validated previews, group candidates and one-use approvals.

use super::{
    AuditContext, OrderGroupRecord, OrderPreviewRecord, SqliteAuditWriter, approval_status_name,
    deserialize_audit_payload, serialize_audit_payload,
};
use crate::internal::approval::ApprovalRecord;
use crate::internal::domain::{
    AccountMode, BracketOrderPreview, CurrencyCode, ErrorCode, GatewayError, Money, OrderPreview,
    OrderPreviewId, ValidatedOrder, ValidatedOrderGroup,
};
use serde::Serialize;
use sqlx_core::{query::query, row::Row};

impl SqliteAuditWriter {
    /// Persists one approval record for later paper/live submit validation.
    pub async fn append_approval(&self, approval: &ApprovalRecord) -> Result<(), GatewayError> {
        let payload = serialize_audit_payload(approval, "serialize approval record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(approval.account_id.as_str())?;
        query(
            "INSERT INTO approval_records (approval_id, preview_id, account_id_hash, status, approved_by, approved_at, expires_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(approval.approval_id.as_uuid().to_string())
        .bind(approval.preview_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(approval_status_name(approval.status))
        .bind(approval.approved_by.as_str())
        .bind(approval.approved_at.map(|timestamp| timestamp.unix_timestamp()))
        .bind(approval.expires_at.unix_timestamp())
        .bind(payload)
        .execute(&self.pool)
        .await
        .audit_context("insert approval record")?;
        Ok(())
    }

    /// Persists a paper preview. Use an explicit mode for live candidates.
    pub async fn append_order_preview<T: Clone + Serialize + Into<Option<Money>>>(
        &self,
        preview: &OrderPreview<T>,
        validated_order: &ValidatedOrder,
    ) -> Result<(), GatewayError> {
        self.append_order_preview_for_mode(preview, validated_order, AccountMode::Paper)
            .await
    }

    /// Binds the preview to the account mode used during risk evaluation.
    pub async fn append_order_preview_for_mode<T: Clone + Serialize + Into<Option<Money>>>(
        &self,
        preview: &OrderPreview<T>,
        validated_order: &ValidatedOrder,
        account_mode: AccountMode,
    ) -> Result<(), GatewayError> {
        self.append_resolved_order_preview(preview, validated_order, account_mode, None)
            .await
    }

    pub(crate) async fn append_resolved_order_preview<T: Clone + Serialize>(
        &self,
        preview: &OrderPreview<T>,
        validated_order: &ValidatedOrder,
        account_mode: AccountMode,
        contract_currency: Option<CurrencyCode>,
    ) -> Result<(), GatewayError> {
        if account_mode == AccountMode::Unknown {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "An explicit account mode is required to persist a preview",
                false,
                None,
            ));
        }
        if preview.preview_id != validated_order.preview_id
            || preview.validated_order_id != validated_order.validated_order_id
        {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Order preview and validated order identifiers do not match",
                false,
                Some("Create a fresh preview before approval".to_string()),
            ));
        }

        let record = OrderPreviewRecord {
            account_mode: Some(account_mode),
            contract_currency,
            preview: preview.clone(),
            validated_order: validated_order.clone(),
        };
        let payload = serialize_audit_payload(&record, "serialize order preview record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(validated_order.account_id.as_str())?;
        query(
            "INSERT INTO order_preview_records (preview_id, validated_order_id, account_id_hash, expires_at, payload_json) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(preview.preview_id.as_uuid().to_string())
        .bind(preview.validated_order_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(preview.expires_at.unix_timestamp())
        .bind(payload)
        .execute(&self.pool)
        .await
        .audit_context("insert order preview record")?;
        Ok(())
    }

    /// Persists a created bracket preview for later approval binding.
    pub async fn append_order_group(
        &self,
        preview: &BracketOrderPreview,
        validated_group: &ValidatedOrderGroup,
    ) -> Result<(), GatewayError> {
        if !group_matches(preview, validated_group) {
            return Err(GatewayError::new(
                ErrorCode::OrderValidationFailed,
                "Bracket preview and validated group identifiers do not match",
                false,
                Some("Create a fresh bracket preview before approval".to_string()),
            ));
        }

        let record = OrderGroupRecord {
            preview: preview.clone(),
            validated_group: validated_group.clone(),
        };
        let payload = serialize_audit_payload(&record, "serialize order group record")?;
        let account_id_hash = self
            .audit_hmac_key
            .compute_account_id_hash(validated_group.account_id.as_str())?;
        query(
            "INSERT INTO order_groups (group_id, account_id, payload_json, created_at, parent_preview_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(preview.group_id.as_uuid().to_string())
        .bind(account_id_hash.as_str())
        .bind(payload)
        .bind(time::OffsetDateTime::now_utc().unix_timestamp())
        .bind(preview.parent.preview_id.as_uuid().to_string())
        .execute(&self.pool)
        .await
        .audit_context("insert order group record")?;
        Ok(())
    }

    /// Loads a bracket group by the exact set of leg preview ids.
    pub async fn load_order_group_for_previews(
        &self,
        parent_preview_id: &OrderPreviewId,
        take_profit_preview_id: &OrderPreviewId,
        stop_loss_preview_id: &OrderPreviewId,
    ) -> Result<Option<OrderGroupRecord>, GatewayError> {
        // A parent preview belongs to a single group. Bound even corrupt
        // or duplicate data before decoding any of the three legs.
        let rows = query(
            "SELECT group_id, payload_json FROM order_groups WHERE parent_preview_id = ?1 LIMIT 2",
        )
        .bind(parent_preview_id.as_uuid().to_string())
        .fetch_all(&self.pool)
        .await
        .audit_context("load order group records")?;
        if rows.len() > 1 {
            return Err(GatewayError::new(
                ErrorCode::ApprovalPreviewMismatch,
                "Parent preview belongs to multiple order groups",
                false,
                None,
            ));
        }
        if let Some(row) = rows.first() {
            let payload_json: &str = row
                .try_get("payload_json")
                .audit_context("decode order group payload_json")?;
            let record: OrderGroupRecord =
                deserialize_audit_payload(payload_json, "order group record", "bracket preview")?;
            let stored_id: &str = row.try_get("group_id").audit_context("decode bracket id")?;
            if record.preview.group_id.as_uuid().to_string() != stored_id
                || !group_matches(&record.preview, &record.validated_group)
            {
                return Err(inconsistent_record());
            }
            if &record.preview.parent.preview_id == parent_preview_id
                && &record.preview.take_profit.preview_id == take_profit_preview_id
                && &record.preview.stop_loss.preview_id == stop_loss_preview_id
            {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    /// Loads a persisted order preview by id.
    pub async fn load_order_preview(
        &self,
        preview_id: &OrderPreviewId,
    ) -> Result<Option<OrderPreviewRecord>, GatewayError> {
        let row = query("SELECT payload_json, validated_order_id, expires_at FROM order_preview_records WHERE preview_id = ?1")
            .bind(preview_id.as_uuid().to_string())
            .fetch_optional(&self.pool)
            .await
            .audit_context("load order preview record")?;

        let Some(row) = row else {
            return Ok(None);
        };
        let payload_json = row
            .try_get::<String, _>("payload_json")
            .audit_context("decode order preview payload_json")?;
        let record: OrderPreviewRecord =
            deserialize_audit_payload(&payload_json, "order preview record", "preview")?;
        let validated: &str = row
            .try_get("validated_order_id")
            .audit_context("decode validated order id")?;
        let expires_at: i64 = row
            .try_get("expires_at")
            .audit_context("decode preview expiry")?;
        if &record.preview.preview_id != preview_id
            || &record.validated_order.preview_id != preview_id
            || record.preview.validated_order_id != record.validated_order.validated_order_id
            || record.preview.validated_order_id.as_uuid().to_string() != validated
            || record.preview.expires_at.unix_timestamp() != expires_at
        {
            return Err(inconsistent_record());
        }
        Ok(Some(record))
    }

    /// Loads an approval record by id.
    pub async fn load_approval(
        &self,
        approval_id: &crate::internal::approval::ApprovalId,
    ) -> Result<Option<ApprovalRecord>, GatewayError> {
        let row = query("SELECT payload_json, preview_id, status, expires_at FROM approval_records WHERE approval_id = ?1")
            .bind(approval_id.as_uuid().to_string())
            .fetch_optional(&self.pool)
            .await
            .audit_context("load approval record")?;

        let Some(row) = row else {
            return Ok(None);
        };
        let payload_json = row
            .try_get::<String, _>("payload_json")
            .audit_context("decode approval payload_json")?;
        let approval: ApprovalRecord =
            deserialize_audit_payload(&payload_json, "approval record", "approval")?;
        let preview: &str = row
            .try_get("preview_id")
            .audit_context("decode approved preview")?;
        let status: &str = row
            .try_get("status")
            .audit_context("decode approval status")?;
        let expires_at: i64 = row
            .try_get("expires_at")
            .audit_context("decode approval expiry")?;
        if &approval.approval_id != approval_id
            || approval.preview_id.as_uuid().to_string() != preview
            || approval_status_name(approval.status) != status
            || approval.expires_at.unix_timestamp() != expires_at
        {
            return Err(inconsistent_record());
        }
        Ok(Some(approval))
    }

    /// Marks a standalone approval as consumed after a successful submit.
    ///
    /// Repeating the same acknowledgement is safe. Reserved approvals must be
    /// consumed in the workflow transaction that stores the broker receipt.
    pub async fn mark_approval_consumed(
        &self,
        approval: &ApprovalRecord,
    ) -> Result<(), GatewayError> {
        let account_hash = self
            .audit_hmac_key
            .compute_account_id_hash(approval.account_id.as_str())?;
        let updated = query(
            "UPDATE approval_records
             SET status = 'consumed', payload_json = json_set(payload_json, '$.status', 'consumed')
             WHERE approval_id = ?1 AND preview_id = ?2 AND account_id_hash = ?3
               AND (status = 'consumed' OR
                    (status = 'approved' AND NOT EXISTS
                       (SELECT 1 FROM approval_reservations WHERE approval_id = ?1)))",
        )
        .bind(approval.approval_id.as_uuid().to_string())
        .bind(approval.preview_id.as_uuid().to_string())
        .bind(account_hash.as_str())
        .execute(&self.pool)
        .await
        .audit_context("mark approval consumed")?;
        if updated.rows_affected() != 1 {
            return Err(super::workflows::approval_reservation_error());
        }
        Ok(())
    }
}

fn inconsistent_record() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Stored order data does not match its index",
        false,
        Some("Inspect local approval and preview storage".into()),
    )
}

fn group_matches(preview: &BracketOrderPreview, group: &ValidatedOrderGroup) -> bool {
    preview.group_id == group.group_id
        && [
            (&preview.parent, &group.parent),
            (&preview.take_profit, &group.take_profit),
            (&preview.stop_loss, &group.stop_loss),
        ]
        .into_iter()
        .all(|(leg, order)| {
            leg.preview_id == order.preview_id
                && leg.validated_order_id == order.validated_order_id
                && group.account_id == order.account_id
        })
}
