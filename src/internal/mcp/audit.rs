//! MCP audit helpers.

use crate::internal::audit::{AuditDecision, AuditEvent, AuditEventType, AuditResultStatus};
use crate::internal::domain::{AccountIdHash, AuditEventId, LocalUserId, RequestId, SessionId};
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// Correlation and safe fingerprints captured once for a tool call.
#[derive(Clone, Debug)]
pub struct McpAuditContext {
    pub user_id: LocalUserId,
    pub request_id: RequestId,
    pub session_id: SessionId,
    pub account_id_hash: Option<AccountIdHash>,
    pub input_hash: String,
}

/// Applies caller identity and request fingerprints to a tool event.
#[must_use]
pub fn build_contextual_mcp_tool_event(
    tool_name: &str,
    scope: &str,
    status: AuditResultStatus,
    context: &McpAuditContext,
) -> AuditEvent {
    let mut event = build_mcp_tool_event(tool_name, scope, status);
    event.user_id = context.user_id.clone();
    event.request_id = context.request_id.clone();
    event.session_id = context.session_id.clone();
    event.account_id_hash = context.account_id_hash.clone();
    event.input_hash = Some(context.input_hash.clone());
    if scope.is_empty() {
        event.scopes.clear();
    }
    event
}

/// Builds a minimal MCP tool audit event.
#[must_use]
pub fn build_mcp_tool_event(tool_name: &str, scope: &str, status: AuditResultStatus) -> AuditEvent {
    AuditEvent {
        event_id: AuditEventId::new(),
        event_type: match status {
            AuditResultStatus::DeniedScope => AuditEventType::ToolDeniedScope,
            AuditResultStatus::Failed => AuditEventType::ToolFailed,
            AuditResultStatus::Completed => AuditEventType::ToolCompleted,
            AuditResultStatus::Refused => AuditEventType::ToolRefused,
            _ => AuditEventType::ToolCalled,
        },
        timestamp: OffsetDateTime::now_utc(),
        user_id: LocalUserId::from_static("local-user"),
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        account_id_hash: None,
        tool_name: Some(tool_name.to_string()),
        scopes: vec![scope.to_string()],
        decision: match status {
            AuditResultStatus::DeniedScope => AuditDecision::Deny,
            AuditResultStatus::Refused => AuditDecision::Refuse,
            _ => AuditDecision::Allow,
        },
        result_status: status,
        error_code: None,
        input_hash: None,
        output_hash: None,
        redactions: Vec::new(),
        metadata: BTreeMap::new(),
    }
}
