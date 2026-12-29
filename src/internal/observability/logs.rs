//! Secret-safe structured log helpers.

use crate::internal::audit::{is_sensitive_field_name, redaction::contains_secret_material};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Structured log event with redacted fields.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StructuredLogEvent {
    /// Event name.
    pub event_name: String,
    /// Sanitized fields.
    pub fields: BTreeMap<String, String>,
}

impl StructuredLogEvent {
    /// Creates a log event after sanitizing fields.
    #[must_use]
    pub fn new(event_name: impl Into<String>, fields: BTreeMap<String, String>) -> Self {
        Self {
            event_name: event_name.into(),
            fields: sanitize_log_fields(fields),
        }
    }
}

/// Redacts sensitive structured log fields.
#[must_use]
pub fn sanitize_log_fields(fields: BTreeMap<String, String>) -> BTreeMap<String, String> {
    fields
        .into_iter()
        .map(|(key, value)| {
            if is_sensitive_field_name(&key) || contains_secret_material(&value) {
                (key, "[REDACTED]".to_string())
            } else {
                (key, value)
            }
        })
        .collect()
}
