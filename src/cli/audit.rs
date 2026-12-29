//! CLI audit event helpers.

use crate::internal::audit::{AuditEvent, AuditEventType, AuditResultStatus};

/// Uses the command-specific event type only for completed CLI operations.
#[must_use]
pub fn build_cli_audit_event(
    tool_name: impl Into<String>,
    scope: impl Into<String>,
    completed_type: AuditEventType,
    result_status: AuditResultStatus,
) -> AuditEvent {
    let mut event = AuditEvent::local_tool(tool_name, scope, result_status);
    if result_status == AuditResultStatus::Completed {
        event.event_type = completed_type;
    }
    event
}
