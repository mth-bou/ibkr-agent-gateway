//! Configuration validation helpers.

use crate::internal::domain::{ErrorCode, GatewayError};
use url::Url;

/// HTTPS endpoint suitable for public OAuth discovery and generated settings.
pub(crate) fn is_https_endpoint(url: &Url) -> bool {
    url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(crate) fn is_loopback(base_url: &Url) -> bool {
    match base_url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    }
}

/// Validates the broker URL and forbids unverified HTTPS, including on loopback.
pub fn validate_client_portal_url(base_url: &Url, verify_tls: bool) -> Result<(), GatewayError> {
    let local = is_loopback(base_url);
    if !base_url.has_host()
        || !(base_url.scheme() == "https" || (local && base_url.scheme() == "http"))
        || !base_url.username().is_empty()
        || base_url.password().is_some()
        || base_url.query().is_some()
        || base_url.fragment().is_some()
    {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Client Portal requires HTTPS outside loopback and a base URL without credentials, query or fragment",
            false,
            None,
        ));
    }
    if !verify_tls && base_url.scheme() == "https" {
        return Err(GatewayError::new(
            if local {
                ErrorCode::ConfigInvalid
            } else {
                ErrorCode::ConfigTlsBypassNonLocalhost
            },
            "Client Portal HTTPS requires certificate verification",
            false,
            Some(
                "Enable TLS verification. For a private loopback CA, set IBKR_CPAPI_LOCAL_CA_FILE"
                    .to_string(),
            ),
        ));
    }
    Ok(())
}
