//! MCP audit helpers.

use crate::internal::audit::{AuditEvent, AuditResultStatus};
use crate::internal::domain::{AccountIdHash, LocalUserId, RequestId, SessionId};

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
    let mut event = AuditEvent::tool(
        tool_name,
        scope,
        status,
        context.user_id.clone(),
        context.session_id.clone(),
        context.request_id.clone(),
    );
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
    AuditEvent::local_tool(tool_name, scope, status)
}
