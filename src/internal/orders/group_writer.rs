//! Group order writer boundaries.

use super::{IdempotencyKey, LiveOrderWriter};
use crate::internal::domain::{
    BrokerOrderId, ErrorCode, GatewayError, OrderGroupLifecycle, OrderGroupStatus,
    ValidatedOrderGroup,
};
use async_trait::async_trait;

/// Receipt returned by a grouped order writer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupSubmitReceipt {
    /// Broker order ids, one per bracket leg.
    pub broker_order_ids: Vec<BrokerOrderId>,
}

impl GroupSubmitReceipt {
    pub(super) fn into_lifecycle(
        self,
        group: ValidatedOrderGroup,
    ) -> Result<OrderGroupLifecycle, GatewayError> {
        let ids = &self.broker_order_ids;
        if ids.len() != 3
            || ids
                .iter()
                .enumerate()
                .any(|(index, id)| id.as_str().trim().is_empty() || ids[..index].contains(id))
        {
            return Err(GatewayError::new(
                ErrorCode::BrokerResponseInvalid,
                "Bracket receipt requires three distinct broker order ids",
                false,
                Some("Reconcile all three legs before retrying".into()),
            ));
        }
        Ok(OrderGroupLifecycle {
            group_id: group.group_id,
            account_id: group.account_id,
            broker_order_ids: self.broker_order_ids,
            status: OrderGroupStatus::Submitted,
        })
    }
}

/// Paper group writer boundary.
#[async_trait]
pub trait PaperOrderGroupWriter: Send + Sync {
    /// Submits a validated paper order group.
    async fn submit_paper_group(
        &self,
        group: &ValidatedOrderGroup,
        idempotency_key: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError>;
}

/// Live group writer boundary.
#[async_trait]
pub trait LiveOrderGroupWriter: Send + Sync {
    /// True for adapters that simulate writes without submitting requests to the broker.
    fn is_simulation(&self) -> bool {
        false
    }

    /// Submits a validated live order group.
    async fn submit_live_group(
        &self,
        group: &ValidatedOrderGroup,
        idempotency_key: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError>;
}

/// Offline paper writer for grouped smoke tests.
#[derive(Clone, Debug, Default)]
pub struct LocalCandidatePaperGroupWriter;

#[async_trait]
impl PaperOrderGroupWriter for LocalCandidatePaperGroupWriter {
    async fn submit_paper_group(
        &self,
        _group: &ValidatedOrderGroup,
        _idempotency_key: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError> {
        Ok(GroupSubmitReceipt {
            broker_order_ids: vec![
                BrokerOrderId::from_static("paper-bracket-parent-local"),
                BrokerOrderId::from_static("paper-bracket-take-profit-local"),
                BrokerOrderId::from_static("paper-bracket-stop-loss-local"),
            ],
        })
    }
}

/// Offline live writer for grouped smoke tests.
#[derive(Clone, Debug, Default)]
pub struct LocalCandidateLiveGroupWriter;

#[async_trait]
impl LiveOrderGroupWriter for LocalCandidateLiveGroupWriter {
    fn is_simulation(&self) -> bool {
        true
    }

    async fn submit_live_group(
        &self,
        _group: &ValidatedOrderGroup,
        idempotency_key: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError> {
        Ok(GroupSubmitReceipt {
            broker_order_ids: vec![
                BrokerOrderId::new(format!("live-bracket-{}-parent", idempotency_key.as_str()))
                    .ok_or_else(local_candidate_error)?,
                BrokerOrderId::new(format!(
                    "live-bracket-{}-take-profit",
                    idempotency_key.as_str()
                ))
                .ok_or_else(local_candidate_error)?,
                BrokerOrderId::new(format!(
                    "live-bracket-{}-stop-loss",
                    idempotency_key.as_str()
                ))
                .ok_or_else(local_candidate_error)?,
            ],
        })
    }
}

/// Compatibility wrapper delegating to the configured writer's explicit group capability.
///
/// The historical type name is retained for callers. This wrapper never submits
/// independent legs: a writer without broker-linked bracket support refuses
/// before the parent is sent. The local candidate writer supports simulation only.
pub struct SequentialLiveOrderGroupWriter<'a> {
    writer: &'a dyn LiveOrderWriter,
}

impl<'a> SequentialLiveOrderGroupWriter<'a> {
    /// Wraps a live writer without inferring group support from single-order support.
    #[must_use]
    pub const fn new(writer: &'a dyn LiveOrderWriter) -> Self {
        Self { writer }
    }
}

#[async_trait]
impl LiveOrderGroupWriter for SequentialLiveOrderGroupWriter<'_> {
    fn is_simulation(&self) -> bool {
        self.writer.is_simulation()
    }

    async fn submit_live_group(
        &self,
        group: &ValidatedOrderGroup,
        idempotency_key: &IdempotencyKey,
    ) -> Result<GroupSubmitReceipt, GatewayError> {
        self.writer.submit_live_group(group, idempotency_key).await
    }
}

fn local_candidate_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::OrderValidationFailed,
        "Local candidate group writer could not synthesize broker ids",
        false,
        Some("Use a non-empty idempotency key".to_string()),
    )
}
