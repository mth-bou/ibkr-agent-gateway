//! Incremental projection of completed receipts. Amounts remain exact decimals.
use super::{LiveRateCounts, SqliteAuditWriter, sqlite::AuditContext};
use crate::internal::{
    domain::{AccountId, CurrencyCode, ErrorCode, GatewayError, Money, OrderGroupLifecycle},
    orders::{
        LiveOrderLifecycleRecord, LiveOrderLifecycleStatus, receipt::simulation_outside_demo,
    },
};
use rust_decimal::Decimal;
use sqlx_core::{query::query, row::Row};

#[derive(Default)]
struct Usage {
    account: Option<AccountId>,
    count: i64,
    notional: Option<Money>,
}

fn invalid_usage() -> GatewayError {
    GatewayError::new(
        ErrorCode::LiveLimitRefused,
        "Historical live exposure cannot be established in the session limit currency",
        false,
        Some("Reconcile historical live receipts".to_string()),
    )
}

fn usage_error<E>(_: E) -> GatewayError {
    invalid_usage()
}

fn project(
    kind: Option<&str>,
    operation: Option<&str>,
    payload: &str,
) -> Result<Usage, GatewayError> {
    if kind == Some("paper") || operation == Some("cancel") {
        return Ok(Usage::default());
    }
    let value: serde_json::Value = serde_json::from_str(payload).map_err(usage_error)?;
    if simulation_outside_demo(&value)
        || (kind.is_none() && value.get("execution_correlation").is_none())
    {
        return Ok(Usage::default());
    }
    if value.get("broker_order_ids").is_some() {
        let group: OrderGroupLifecycle = serde_json::from_value(value).map_err(usage_error)?;
        // A partial legacy receipt cannot establish how many legs were sent.
        // Mark only its own account and window as unknown, never charge one leg.
        let count = if OrderGroupLifecycle::valid_leg_ids(&group.broker_order_ids) {
            3
        } else {
            -1
        };
        return Ok(Usage {
            account: Some(group.account_id),
            count,
            notional: None,
        });
    }
    let order: LiveOrderLifecycleRecord = serde_json::from_value(value).map_err(usage_error)?;
    if !counts_as_live_submit(order.status)
        || (operation.is_none() && order.status == LiveOrderLifecycleStatus::PendingCancel)
    {
        return Ok(Usage::default());
    }
    Ok(Usage {
        account: Some(order.account_id),
        count: 1,
        notional: order.notional,
    })
}

impl SqliteAuditWriter {
    pub(crate) async fn session_counts(
        &self,
        account: &AccountId,
        window_seconds: Option<u64>,
        currency: Option<&CurrencyCode>,
        daily: bool,
    ) -> Result<LiveRateCounts, GatewayError> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let start = if daily {
            now - now.rem_euclid(86400)
        } else {
            i64::MIN
        };
        let window = window_seconds.map_or(start, |seconds| {
            now.saturating_sub(i64::try_from(seconds).unwrap_or(i64::MAX))
        });
        // Finish the incremental backfill and read its counters in one snapshot.
        let mut tx = loop {
            let mut snapshot = self
                .pool
                .begin()
                .await
                .audit_context("begin usage snapshot")?;
            if query("SELECT 1 FROM order_idempotency_records WHERE status='submitted' AND usage_count IS NULL LIMIT 1").fetch_optional(&mut *snapshot).await.audit_context("check usage projection")?.is_none(){break snapshot;}
            drop(snapshot);
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .audit_context("begin usage projection")?;
            let rows = query(
                "SELECT rowid,workflow_kind,operation,payload_json FROM order_idempotency_records
                WHERE status='submitted' AND usage_count IS NULL LIMIT 256",
            )
            .fetch_all(&mut *tx)
            .await
            .audit_context("read unindexed usage")?;

            for row in rows {
                let usage = project(
                    row.try_get("workflow_kind").map_err(usage_error)?,
                    row.try_get("operation").map_err(usage_error)?,
                    row.try_get("payload_json").map_err(usage_error)?,
                )?;
                let rowid: i64 = row.try_get("rowid").map_err(usage_error)?;
                query("UPDATE order_idempotency_records SET usage_count=?1,usage_account=?2,usage_currency=?3,usage_amount=?4 WHERE rowid=?5")
                    .bind(usage.count).bind(usage.account.as_ref().map(AccountId::as_str))
                    .bind(usage.notional.as_ref().map(|m|m.currency.as_str()))
                    .bind(usage.notional.map(|m|m.amount.to_string())).bind(rowid)
                    .execute(&mut *tx).await.audit_context("project live usage")?;
            }
            tx.commit().await.audit_context("commit usage projection")?;
        };
        if query(
            "SELECT 1 FROM order_idempotency_records WHERE status='submitted'
                    AND usage_count < 0 AND usage_account = ?1 AND created_at >= ?2 LIMIT 1",
        )
        .bind(account.as_str())
        .bind(start.min(window))
        .fetch_optional(&mut *tx)
        .await
        .audit_context("check incomplete bracket receipts")?
        .is_some()
        {
            return Err(invalid_usage());
        }
        let row=query("SELECT COALESCE(SUM(usage_count) FILTER(WHERE created_at>=?2),0), COALESCE(SUM(usage_count) FILTER(WHERE created_at>=?3),0)
                    FROM order_idempotency_records WHERE status='submitted' AND usage_count>0 AND usage_account=?1 AND created_at>=min(?2,?3)")
            .bind(account.as_str()).bind(window).bind(start).fetch_one(&mut *tx).await.audit_context("read live usage")?;
        let mut counts = LiveRateCounts {
            submitted_in_window: row.try_get(0).map_err(usage_error)?,
            submitted_in_session: row.try_get(1).map_err(usage_error)?,
            session_notional: None,
        };
        if let Some(currency) = currency {
            use futures_util::TryStreamExt;
            let mut rows = query(
                "SELECT usage_currency,usage_amount FROM order_idempotency_records
                WHERE status='submitted' AND usage_count>0 AND usage_account=?1 AND created_at>=?2",
            )
            .bind(account.as_str())
            .bind(start)
            .fetch(&mut *tx);
            while let Some(row) = rows.try_next().await.audit_context("read live amounts")? {
                let stored: &str = row.try_get(0).map_err(usage_error)?;
                let amount = Decimal::from_str_exact(row.try_get(1).map_err(usage_error)?)
                    .map_err(usage_error)?;
                if stored != currency.as_str() || amount < Decimal::ZERO {
                    return Err(invalid_usage());
                }
                add_session_notional(
                    &mut counts,
                    Money {
                        amount,
                        currency: currency.clone(),
                    },
                )?;
            }
        }
        Ok(counts)
    }
}

fn add_session_notional(counts: &mut LiveRateCounts, notional: Money) -> Result<(), GatewayError> {
    match &mut counts.session_notional {
        Some(total) => {
            total.amount = total.amount.checked_add(notional.amount).ok_or_else(|| {
                GatewayError::new(
                    ErrorCode::LiveLimitRefused,
                    "Historical live notional exceeds decimal range",
                    false,
                    None,
                )
            })?
        }
        None => counts.session_notional = Some(notional),
    }
    Ok(())
}

const fn counts_as_live_submit(status: LiveOrderLifecycleStatus) -> bool {
    matches!(
        status,
        LiveOrderLifecycleStatus::Submitted
            | LiveOrderLifecycleStatus::Open
            | LiveOrderLifecycleStatus::PendingCancel
            | LiveOrderLifecycleStatus::Filled
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::audit::AuditHmacKey;

    #[test]
    fn simulated_receipts_on_a_broker_backend_do_not_spend_the_live_budget()
    -> Result<(), GatewayError> {
        use crate::internal::domain::BrokerBackendKind;
        use crate::internal::orders::receipt::receipt_payload;
        let order = serde_json::json!({
            "account_id":"U1234567","broker_order_id":"123","status":"submitted",
            "notional":{"amount":"100","currency":"USD"},"updated_at":"2026-01-01T00:00:00Z"
        });
        for (simulation, count) in [(true, 0), (false, 1)] {
            let payload = receipt_payload(
                &order,
                simulation,
                Some(BrokerBackendKind::ClientPortalGateway),
            )?;
            let usage = project(Some("live"), Some("submit"), &payload.to_string())?;
            assert_eq!(usage.count, count);
        }
        Ok(())
    }

    #[tokio::test]
    async fn usage_is_indexed_once_across_pages_and_scoped_by_account()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = SqliteAuditWriter::connect(
            "sqlite::memory:",
            std::sync::Arc::new(AuditHmacKey::ephemeral()?),
        )
        .await?;
        query(r#"WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<300)
            INSERT INTO order_idempotency_records(idempotency_key,request_hash,created_at,status,workflow_kind,payload_json)
            SELECT i,'h',0,'submitted','live','{"account_id":"U1234567","broker_order_id":"123","status":"submitted","notional":{"amount":"0.01","currency":"USD"},"updated_at":"2026-01-01T00:00:00Z"}' FROM seq"#).execute(&db.pool).await?;
        let account = AccountId::from_static("U1234567");
        let usd = CurrencyCode::new("USD").ok_or("USD")?;
        let counts = db
            .live_rate_counts_with_session_currency(&account, Some(300), Some(&usd))
            .await?;
        assert_eq!(counts.submitted_in_session, 300);
        let daily = db
            .session_counts(&account, Some(u64::MAX), Some(&usd), true)
            .await?;
        assert_eq!(daily.submitted_in_session, 0);
        assert!(daily.session_notional.is_none());
        assert_eq!(daily.submitted_in_window, 300);
        assert_eq!(counts.submitted_in_window, 0);
        assert_eq!(
            counts.session_notional.ok_or("total")?.amount,
            Decimal::new(3, 0)
        );
        query("CREATE TRIGGER forbid_projection BEFORE UPDATE ON order_idempotency_records BEGIN SELECT RAISE(FAIL,'duplicate'); END").execute(&db.pool).await?;
        assert_eq!(
            db.live_rate_counts(&account, None)
                .await?
                .submitted_in_session,
            300
        );
        assert_eq!(
            db.live_rate_counts(&AccountId::from_static("U1234568"), None)
                .await?
                .submitted_in_session,
            0
        );
        Ok(())
    }
}

#[tokio::test]
async fn malformed_history_rolls_back_the_whole_counter_page()
-> Result<(), Box<dyn std::error::Error>> {
    let writer = SqliteAuditWriter::connect(
        "sqlite::memory:",
        std::sync::Arc::new(super::AuditHmacKey::ephemeral()?),
    )
    .await?;
    query("INSERT INTO order_idempotency_records(idempotency_key,request_hash,created_at,status,workflow_kind,payload_json)
        VALUES ('paper','p',0,'submitted','paper','{}'), ('live','l',1,'submitted','live','not-json')")
        .execute(&writer.pool).await?;
    let account = AccountId::from_static("U1234567");
    assert!(
        matches!(writer.live_rate_counts(&account,None).await,Err(e) if e.code==ErrorCode::LiveLimitRefused)
    );
    let touched: i64 = sqlx_core::query_scalar::query_scalar(
        "SELECT COUNT(*) FROM order_idempotency_records WHERE usage_count IS NOT NULL",
    )
    .fetch_one(&writer.pool)
    .await?;
    assert_eq!(touched, 0);
    Ok(())
}
