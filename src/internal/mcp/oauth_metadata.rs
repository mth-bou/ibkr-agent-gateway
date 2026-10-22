//! OAuth protected-resource metadata for remote MCP.

use crate::internal::config::RemoteMcpConfig;
use crate::internal::domain::{ErrorCode, GatewayError};
use serde_json::json;
use url::Url;

/// Protected-resource metadata path.
pub const PROTECTED_RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource";

/// Builds OAuth protected-resource metadata.
#[must_use]
pub fn protected_resource_metadata(config: &RemoteMcpConfig) -> serde_json::Value {
    json!({
        "resource": config.resource.as_ref().map(ToString::to_string),
        "authorization_servers": config
            .issuer
            .as_ref()
            .map(|url| vec![url.to_string()])
            .unwrap_or_default(),
        "scopes_supported": config.allowed_scopes,
    })
}

/// Constructs the RFC 9728 metadata URL from the operator-configured resource.
/// Request Host and forwarding headers never participate in discovery.
pub fn protected_resource_metadata_url(config: &RemoteMcpConfig) -> Result<Url, GatewayError> {
    let resource = config.resource.as_ref().filter(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }).ok_or_else(|| GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Remote MCP resource must be an absolute HTTPS URL without credentials, query or fragment",
        false,
        Some("Configure remote_mcp.resource with the public canonical MCP endpoint URL".to_string()),
    ))?;
    let mut metadata = resource.clone();
    let suffix = if resource.path() == "/" {
        ""
    } else {
        resource.path()
    };
    metadata.set_path(&format!("{PROTECTED_RESOURCE_METADATA_PATH}{suffix}"));
    Ok(metadata)
}

/// Recognizes the resource-specific discovery path and the root compatibility alias.
#[must_use]
pub fn is_protected_resource_metadata_path(config: &RemoteMcpConfig, path: &str) -> bool {
    path == PROTECTED_RESOURCE_METADATA_PATH
        || protected_resource_metadata_url(config).is_ok_and(|url| path == url.path())
}
