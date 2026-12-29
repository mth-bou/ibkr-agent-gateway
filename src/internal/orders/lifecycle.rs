//! Order lifecycle models.

use crate::internal::domain::{
    AccountId, BrokerOrderId, Money, PreviewOrderType, ReadOnlyOrderStatus, ValidatedOrder,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Paper order lifecycle states.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperOrderLifecycleStatus {
    /// Submit was accepted locally or by paper broker.
    Submitted,
    /// Paper order is open.
    Open,
    /// Cancellation acknowledged, awaiting broker confirmation.
    PendingCancel,
    /// Paper order filled.
    Filled,
    /// Paper order cancelled.
    Cancelled,
    /// Paper order refused.
    Refused,
}

impl PaperOrderLifecycleStatus {
    /// Returns true when the paper lifecycle no longer needs broker follow-up.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Cancelled | Self::Refused)
    }

    /// Converts a broker submit response into the paper lifecycle model.
    #[must_use]
    pub fn from_submit_receipt_status(broker_status: Option<&str>) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("filled") => Self::Filled,
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some(_) | None => Self::Submitted,
        }
    }

    /// Converts a broker cancel response into the paper lifecycle model.
    #[must_use]
    pub fn from_cancel_receipt_status(broker_status: Option<&str>, accepted: bool) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("filled") => Self::Filled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some("submitted" | "presubmitted" | "open") => Self::Open,
            Some(_) | None if accepted => Self::PendingCancel,
            Some(_) | None => Self::Refused,
        }
    }

    /// Converts a broker modify response into the paper lifecycle model.
    #[must_use]
    pub fn from_modify_receipt_status(broker_status: Option<&str>, accepted: bool) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("filled") => Self::Filled,
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some("submitted" | "presubmitted" | "open" | "modified" | "pendingmodify") => {
                Self::Open
            }
            Some(_) | None if accepted => Self::Open,
            Some(_) | None => Self::Refused,
        }
    }
}

/// Paper order lifecycle record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaperOrderLifecycleRecord {
    /// Account id.
    pub account_id: AccountId,
    /// Broker order id.
    pub broker_order_id: BrokerOrderId,
    /// Current status.
    pub status: PaperOrderLifecycleStatus,
    /// Last update timestamp.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Live order lifecycle states.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveOrderLifecycleStatus {
    /// Live submit was accepted by the local gateway path.
    Submitted,
    /// Live order is open.
    Open,
    /// Live cancel was accepted and is awaiting broker completion.
    PendingCancel,
    /// Live order was fully filled.
    Filled,
    /// Live order was cancelled.
    Cancelled,
    /// Live order was refused.
    Refused,
}

impl LiveOrderLifecycleStatus {
    pub(super) fn notional(self, order: &ValidatedOrder) -> Option<Money> {
        // Old previews can contain an input limit that the broker ignores.
        if matches!(self, Self::Refused | Self::Cancelled)
            || !matches!(
                order.order_type,
                PreviewOrderType::Limit | PreviewOrderType::StopLimit
            )
        {
            return None;
        }
        let price = order.limit_price.as_ref()?;
        Some(Money {
            amount: price.amount.checked_mul(order.quantity.value)?,
            currency: price.currency.clone(),
        })
    }

    /// Returns true when the broker lifecycle can be removed from polling.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Cancelled | Self::Refused)
    }

    /// Preserves terminal broker submit outcomes; unknown responses await reconciliation.
    #[must_use]
    pub fn from_submit_receipt_status(broker_status: Option<&str>) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("filled") => Self::Filled,
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some(_) | None => Self::Submitted,
        }
    }

    /// Converts a read-only broker status into the live lifecycle model.
    #[must_use]
    pub const fn from_read_only_order_status(status: ReadOnlyOrderStatus) -> Self {
        match status {
            ReadOnlyOrderStatus::Open => Self::Open,
            ReadOnlyOrderStatus::Filled => Self::Filled,
            ReadOnlyOrderStatus::Cancelled => Self::Cancelled,
            ReadOnlyOrderStatus::Unknown => Self::Submitted,
        }
    }

    /// Converts a broker cancel response into the live lifecycle model.
    #[must_use]
    pub fn from_cancel_receipt_status(broker_status: Option<&str>, accepted: bool) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("pendingcancel") => Self::PendingCancel,
            Some("filled") => Self::Filled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some("submitted" | "presubmitted" | "open") => Self::Open,
            Some(_) | None if accepted => Self::PendingCancel,
            Some(_) | None => Self::Refused,
        }
    }

    /// Converts a broker modify response into the live lifecycle model.
    #[must_use]
    pub fn from_modify_receipt_status(broker_status: Option<&str>, accepted: bool) -> Self {
        match broker_status.map(normalize_broker_status).as_deref() {
            Some("filled") => Self::Filled,
            Some("cancelled" | "canceled") => Self::Cancelled,
            Some("rejected" | "refused" | "inactive") => Self::Refused,
            Some("submitted" | "presubmitted" | "open" | "modified" | "pendingmodify") => {
                Self::Open
            }
            Some(_) | None if accepted => Self::Open,
            Some(_) | None => Self::Refused,
        }
    }
}

fn normalize_broker_status(status: &str) -> String {
    let normalized: String = status
        .chars()
        .filter(|character| !matches!(character, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    match normalized.as_str() {
        "apicancelled" => "cancelled".into(),
        _ => normalized,
    }
}

/// Live execution correlation without raw broker payloads.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LiveExecutionCorrelation {
    /// Safe execution correlation id.
    pub correlation_id: String,
    /// Broker order id.
    pub broker_order_id: BrokerOrderId,
    /// Last correlation timestamp.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Live order lifecycle record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LiveOrderLifecycleRecord {
    /// Account id.
    pub account_id: AccountId,
    /// Broker order id.
    pub broker_order_id: BrokerOrderId,
    /// Current status.
    pub status: LiveOrderLifecycleStatus,
    /// Estimated submitted notional for live session-limit accounting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notional: Option<Money>,
    /// Optional execution correlation.
    pub execution_correlation: Option<LiveExecutionCorrelation>,
    /// Last update timestamp.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::{LiveOrderLifecycleStatus as Live, PaperOrderLifecycleStatus as Paper};

    #[test]
    fn unrecognized_receipts_depend_on_writer_acceptance() {
        for status in [None, Some("unrecognized")] {
            assert_eq!(Paper::from_submit_receipt_status(status), Paper::Submitted);
            assert_eq!(Live::from_submit_receipt_status(status), Live::Submitted);
            assert_eq!(Paper::from_modify_receipt_status(status, true), Paper::Open);
            assert_eq!(Live::from_modify_receipt_status(status, true), Live::Open);
            assert_eq!(
                Paper::from_modify_receipt_status(status, false),
                Paper::Refused
            );
            assert_eq!(
                Live::from_modify_receipt_status(status, false),
                Live::Refused
            );
            assert_eq!(
                Paper::from_cancel_receipt_status(status, true),
                Paper::PendingCancel
            );
            assert_eq!(
                Live::from_cancel_receipt_status(status, true),
                Live::PendingCancel
            );
            assert_eq!(
                Paper::from_cancel_receipt_status(status, false),
                Paper::Refused
            );
            assert_eq!(
                Live::from_cancel_receipt_status(status, false),
                Live::Refused
            );
        }
    }

    #[test]
    fn api_cancelled_is_terminal_for_every_writer_operation() {
        for status in [Some("ApiCancelled"), Some("API_Cancelled")] {
            assert_eq!(Paper::from_submit_receipt_status(status), Paper::Cancelled);
            assert_eq!(Live::from_submit_receipt_status(status), Live::Cancelled);
            for accepted in [false, true] {
                assert_eq!(
                    Paper::from_cancel_receipt_status(status, accepted),
                    Paper::Cancelled
                );
                assert_eq!(
                    Paper::from_modify_receipt_status(status, accepted),
                    Paper::Cancelled
                );
                assert_eq!(
                    Live::from_cancel_receipt_status(status, accepted),
                    Live::Cancelled
                );
                assert_eq!(
                    Live::from_modify_receipt_status(status, accepted),
                    Live::Cancelled
                );
            }
        }
    }
}
