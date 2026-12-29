//! Local Client Portal Gateway forwarding boundary.

use super::ForwardedBrokerRequest;
use crate::internal::audit::redaction::contains_sensitive_json;
use crate::internal::domain::{ErrorCode, GatewayError, RequestId};
use crate::internal::encoding::sha256_hex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Safe response returned to the remote gateway after local forwarding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ForwardedBrokerResponse {
    /// Request id.
    pub request_id: RequestId,
    /// Whether the local CP Gateway session was usable.
    pub local_session_usable: bool,
    /// Safe user action when manual IBKR login is required.
    pub manual_action: Option<String>,
}

/// Builds a sanitized forwarded broker request.
pub fn build_forwarded_broker_request(
    tool_name: impl Into<String>,
    scope: impl Into<String>,
    payload: &serde_json::Value,
) -> Result<ForwardedBrokerRequest, GatewayError> {
    if contains_sensitive_json(payload) {
        return Err(GatewayError::new(
            ErrorCode::OutputUnsafe,
            "Forwarded broker request contains sensitive material",
            false,
            Some("Remove cookies, credentials, tokens, headers, and local paths".to_string()),
        ));
    }
    Ok(ForwardedBrokerRequest {
        request_id: RequestId::new(),
        tool_name: tool_name.into(),
        scope: scope.into(),
        payload_hash: sha256_hex(payload.to_string().as_bytes()),
        created_at: OffsetDateTime::now_utc(),
    })
}
