//! Redaction and HMAC-SHA256 helpers.

use super::event::{AuditEvent, RedactionRecord};
use crate::internal::encoding::bytes_to_lower_hex;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;

type HmacSha256 = Hmac<Sha256>;

/// Normalized substrings. For example, `token` covers both `access_token`
/// and `refreshToken`. Normalize each incoming key only once.
pub const SENSITIVE_FIELD_NAMES: &[&str] = &[
    "token",
    "apikey",
    "privatekey",
    "cookie",
    "authorization",
    "password",
    "credential",
    "secret",
    "header",
    "path",
];

/// Computes a lowercase hex SHA-256 hash for canonical payloads.
#[must_use]
pub fn sha256_hex(value: &[u8]) -> String {
    crate::internal::encoding::sha256_hex(value)
}

/// Computes a lowercase hex HMAC-SHA256 identifier.
pub fn hmac_sha256_hex(secret: &[u8], value: &[u8]) -> Result<String, hmac::digest::InvalidLength> {
    let mut mac = HmacSha256::new_from_slice(secret)?;
    mac.update(value);
    let result = mac.finalize().into_bytes();
    Ok(bytes_to_lower_hex(&result))
}

/// Returns true when a field name is sensitive.
#[must_use]
pub fn is_sensitive_field_name(name: &str) -> bool {
    // Header, snake_case and camelCase spellings identify the same credential.
    let normalized: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    SENSITIVE_FIELD_NAMES
        .iter()
        .any(|needle| normalized.contains(needle))
}

/// Scrubs an audit metadata map by name and returns the scrubbed map plus a
/// matching redaction trail. Sensitive keys keep their position in the map but
/// their value is replaced by `"[REDACTED]"` so downstream consumers retain
/// shape stability while never seeing the raw value. Keys that themselves
/// contain credentials or private paths are removed, including from the trail.
#[must_use]
pub fn scrub_audit_metadata(
    mut metadata: BTreeMap<String, Value>,
) -> (BTreeMap<String, Value>, Vec<RedactionRecord>) {
    let mut redactions = Vec::new();
    metadata.retain(|key, value| scrub_field(key, value, "metadata", &mut redactions));
    (metadata, redactions)
}

/// Scrubs nested JSON at an output or persistence boundary while preserving safe identifiers.
#[must_use]
pub fn scrub_json(mut value: Value) -> (Value, Vec<RedactionRecord>) {
    let mut redactions = Vec::new();
    scrub_value(&mut value, "$", false, &mut redactions);
    (value, redactions)
}

/// Replaces text containing credential-like values or private local paths.
#[must_use]
pub fn scrub_text(value: &str) -> String {
    if contains_sensitive_value(value) {
        "[REDACTED]".to_string()
    } else {
        value.to_string()
    }
}

pub(crate) fn contains_sensitive_value(value: &str) -> bool {
    contains_credential_or_path(&value.to_ascii_lowercase())
}

fn contains_credential_or_path(lower: &str) -> bool {
    [
        "bearer ",
        "basic ",
        "password=",
        "password:",
        "access_token=",
        "api_key=",
        "api-key=",
        "apikey=",
        "refresh_token=",
        "client_secret=",
        "cookie=",
        "authorization:",
        "/home/",
        "/users/",
        "\\users\\",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Keep the conservative marker-only checks used for exported text and diagnostics.
pub(crate) fn contains_secret_material(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("client_secret")
        || lower.contains("refresh_token")
        || contains_credential_or_path(&lower)
}

/// Inspect untrusted relay input without copying it or building a redaction trail.
pub(crate) fn contains_sensitive_json(value: &Value) -> bool {
    sensitive_json(value, false)
}

/// Inspect untrusted event data separately from its redaction trail. A label
/// like `metadata.client_secret` is expected in the trail even after scrubbing.
pub(super) fn contains_unsafe_event(event: &AuditEvent) -> bool {
    let attributes = [
        Some(event.user_id.as_str()),
        event.account_id_hash.as_ref().map(|hash| hash.as_str()),
        event.tool_name.as_deref(),
        event.input_hash.as_deref(),
        event.output_hash.as_deref(),
    ];
    attributes
        .into_iter()
        .flatten()
        .any(contains_secret_material)
        || event
            .scopes
            .iter()
            .any(|scope| contains_secret_material(scope))
        || event.redactions.iter().any(|entry| {
            contains_sensitive_value(&entry.field_path) || contains_secret_material(&entry.reason)
        })
        || event
            .metadata
            .iter()
            .any(|(key, value)| sensitive_entry(key, value, true))
}

fn sensitive_entry(key: &str, value: &Value, allow_redacted: bool) -> bool {
    if contains_sensitive_value(key) {
        return true;
    }
    if is_sensitive_field_name(key) {
        return !allow_redacted || value != "[REDACTED]";
    }
    sensitive_json(value, allow_redacted)
}

fn sensitive_json(value: &Value, allow_redacted: bool) -> bool {
    match value {
        Value::Object(entries) => entries
            .iter()
            .any(|(key, value)| sensitive_entry(key, value, allow_redacted)),
        Value::Array(values) => values
            .iter()
            .any(|value| sensitive_json(value, allow_redacted)),
        Value::String(text) => contains_secret_material(text),
        _ => false,
    }
}

fn scrub_field(
    key: &str,
    value: &mut Value,
    path: &str,
    redactions: &mut Vec<RedactionRecord>,
) -> bool {
    if contains_sensitive_value(key) {
        redactions.push(RedactionRecord {
            field_path: format!("{path}.[REDACTED]"),
            reason: "sensitive key".to_string(),
        });
        return false;
    }
    scrub_value(
        value,
        &format!("{path}.{key}"),
        is_sensitive_field_name(key),
        redactions,
    );
    true
}

fn scrub_value(
    value: &mut Value,
    path: &str,
    sensitive_name: bool,
    redactions: &mut Vec<RedactionRecord>,
) {
    if sensitive_name || value.as_str().is_some_and(contains_sensitive_value) {
        *value = Value::String("[REDACTED]".to_string());
        redactions.push(RedactionRecord {
            field_path: path.to_string(),
            reason: if sensitive_name {
                "sensitive field name"
            } else {
                "sensitive value"
            }
            .to_string(),
        });
        return;
    }
    match value {
        Value::Object(fields) => {
            fields.retain(|key, nested| scrub_field(key, nested, path, redactions));
        }
        Value::Array(values) => {
            for (index, nested) in values.iter_mut().enumerate() {
                scrub_value(nested, &format!("{path}[{index}]"), false, redactions);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod scrub_tests {
    use super::{is_sensitive_field_name, scrub_audit_metadata};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    #[test]
    fn redacts_sensitive_metadata_keys() {
        let mut metadata = BTreeMap::new();
        metadata.insert("authorization".to_string(), json!("Bearer abc.def"));
        metadata.insert("symbol".to_string(), json!("AAPL"));

        let (scrubbed, redactions) = scrub_audit_metadata(metadata);

        assert_eq!(
            scrubbed.get("authorization"),
            Some(&Value::String("[REDACTED]".to_string()))
        );
        assert_eq!(scrubbed.get("symbol"), Some(&json!("AAPL")));
        assert_eq!(redactions.len(), 1);
        assert_eq!(redactions[0].field_path, "metadata.authorization");
    }

    #[test]
    fn leaves_non_sensitive_metadata_unchanged() {
        let mut metadata = BTreeMap::new();
        metadata.insert("symbol".to_string(), json!("AAPL"));
        metadata.insert("quantity".to_string(), json!(100));

        let (scrubbed, redactions) = scrub_audit_metadata(metadata.clone());

        assert_eq!(scrubbed, metadata);
        assert!(redactions.is_empty());
    }

    #[test]
    fn redacts_value_regardless_of_payload_shape() {
        let mut metadata = BTreeMap::new();
        metadata.insert(
            "session_cookie".to_string(),
            json!({"nested": {"deep": "secret"}}),
        );

        let (scrubbed, redactions) = scrub_audit_metadata(metadata);

        assert_eq!(
            scrubbed.get("session_cookie"),
            Some(&Value::String("[REDACTED]".to_string()))
        );
        assert_eq!(redactions.len(), 1);
    }

    #[test]
    fn detects_sensitive_names_case_insensitively_without_exact_case() {
        assert!(is_sensitive_field_name("X-AuthORIZATION-Header"));
        assert!(is_sensitive_field_name("session_cookie"));
        assert!(!is_sensitive_field_name("symbol"));
    }

    #[test]
    fn redacts_header_and_camel_case_credential_names() {
        let (value, redactions) = super::scrub_json(json!({
            "nested": {
                "X-Api-Key": "synthetic-key",
                "privateKey": "synthetic-private",
                "clientSecret": "synthetic-client",
                "symbol": "AAPL"
            }
        }));
        for key in ["X-Api-Key", "privateKey", "clientSecret"] {
            assert_eq!(value["nested"][key], "[REDACTED]", "key {key}");
        }
        assert_eq!(value["nested"]["symbol"], "AAPL");
        assert_eq!(redactions.len(), 3);
    }
}

#[cfg(test)]
mod nested_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_redacts_nested_fields_values_and_records_precise_paths() {
        let metadata = BTreeMap::from([(
            "broker".to_string(),
            json!({
                "account_id":"DU123", "items":[{"refresh_token":"synthetic-refresh"}, {"note":"Bearer synthetic-value"}]
            }),
        )]);
        let (safe, redactions) = scrub_audit_metadata(metadata);
        assert_eq!(safe["broker"]["account_id"], "DU123");
        assert_eq!(safe["broker"]["items"][0]["refresh_token"], "[REDACTED]");
        assert_eq!(safe["broker"]["items"][1]["note"], "[REDACTED]");
        assert_eq!(
            redactions[0].field_path,
            "metadata.broker.items[0].refresh_token"
        );
        assert_eq!(redactions[1].field_path, "metadata.broker.items[1].note");
    }
}

#[test]
fn literal_credentials_in_dynamic_keys_are_removed_from_values_and_trails() -> serde_json::Result<()>
{
    use serde_json::json;
    let payload = json!({
        "Bearer private-key":"hidden",
        "rows":[{"api_key=private-key":"hidden","/home/private-key":"hidden","symbol":"AAPL"}],
        "authorization":"private-key"
    });
    assert!(contains_sensitive_json(&payload));
    let expected = json!({"rows":[{"symbol":"AAPL"}],"authorization":"[REDACTED]"});
    let (metadata, trail) = scrub_audit_metadata(serde_json::from_value(payload.clone())?);
    assert_eq!(serde_json::to_value(metadata)?, expected);
    let (clean, json_trail) = scrub_json(payload);
    assert_eq!(clean, expected);
    for records in [trail, json_trail] {
        assert_eq!(records.len(), 4);
        assert!(!serde_json::to_string(&records)?.contains("private-key"));
    }
    Ok(())
}
