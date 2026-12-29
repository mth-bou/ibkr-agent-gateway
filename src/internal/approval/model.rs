//! Approval record models.

use crate::internal::domain::{AccountId, AccountMode, LocalUserId, OrderPreviewId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// Approval identifier.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalId(Uuid);

impl ApprovalId {
    /// Creates a fresh approval id.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }

    /// Creates an approval id from an existing UUID.
    #[must_use]
    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    /// Parses an approval id from a UUID string.
    pub fn parse(value: &str) -> Result<Self, crate::internal::domain::GatewayError> {
        let uuid = Uuid::parse_str(value).map_err(|_| {
            crate::internal::domain::GatewayError::new(
                crate::internal::domain::ErrorCode::OrderValidationFailed,
                "Approval id must be a valid UUID",
                false,
                Some("Use an approval_id returned by approvals create".to_string()),
            )
        })?;
        Ok(Self(uuid))
    }

    /// Returns the inner UUID.
    #[must_use]
    pub const fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for ApprovalId {
    fn default() -> Self {
        Self::new()
    }
}

/// Approval lifecycle status.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// Approval exists but is not usable yet.
    Pending,
    /// Approval can authorize one matching operation.
    Approved,
    /// Approval was consumed by a submit.
    Consumed,
    /// Approval expired.
    Expired,
    /// Approval was revoked.
    Revoked,
}

/// Operation authorized for exactly one preview.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPurpose {
    /// Paper only, including legacy approvals without an explicit purpose.
    #[default]
    Paper,
    /// New single live order.
    LiveSubmit,
    /// Replacement of this specific live order.
    LiveModify(crate::internal::domain::BrokerOrderId),
    /// Leg of the persisted live bracket.
    LiveBracket,
}

impl ApprovalPurpose {
    /// Account environment required by this approval, independently of write permissions.
    #[must_use]
    pub const fn account_mode(&self) -> AccountMode {
        match self {
            Self::Paper => AccountMode::Paper,
            Self::LiveSubmit | Self::LiveModify(_) | Self::LiveBracket => AccountMode::Live,
        }
    }
}

/// Explicit approval record for a preview.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRecord {
    /// Approval id.
    pub approval_id: ApprovalId,
    /// Approved preview id.
    pub preview_id: OrderPreviewId,
    /// Authorized operation and target.
    #[serde(default)]
    pub purpose: ApprovalPurpose,
    /// Approved account.
    pub account_id: AccountId,
    /// User who approved.
    pub approved_by: LocalUserId,
    /// Approval status.
    pub status: ApprovalStatus,
    /// Approval timestamp.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub approved_at: Option<OffsetDateTime>,
    /// Expiration timestamp.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: OffsetDateTime,
}
