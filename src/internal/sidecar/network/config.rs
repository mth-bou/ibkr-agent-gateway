//! Fail-closed daemon and relay configuration; secrets are environment-only.
use crate::internal::domain::{ErrorCode, GatewayError};
use serde::Deserialize;
use std::{net::SocketAddr, path::Path};
use url::Url;
use zeroize::Zeroizing;

/// Operator-approved persistent relay binding and bounded resource policy.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelaySettings {
    pub enabled: bool,
    pub sidecar_id: String,
    pub remote_instance_id: String,
    pub database_url: String,
    pub audit_key_env: String,
    pub sidecar_token_env: String,
    pub gateway_token_env: String,
    #[serde(default = "default_bind")]
    pub bind_address: SocketAddr,
    #[serde(default = "default_heartbeat")]
    pub heartbeat_timeout_seconds: u64,
    #[serde(default = "default_session")]
    pub session_ttl_seconds: u64,
    #[serde(default = "default_capacity")]
    pub max_pending_requests: usize,
}
fn default_bind() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8090))
}
fn default_heartbeat() -> u64 {
    45
}
fn default_session() -> u64 {
    300
}
fn default_capacity() -> usize {
    32
}
/// Local outbound daemon configuration. Broker URL cannot be supplied remotely.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonSettings {
    pub enabled: bool,
    pub sidecar_id: String,
    pub remote_instance_id: String,
    pub relay_url: Url,
    pub sidecar_token_env: String,
    pub local_client_portal_base_url: Url,
    #[serde(default = "verify_tls")]
    pub verify_broker_tls: bool,
    #[serde(default = "daemon_heartbeat")]
    pub heartbeat_interval_seconds: u64,
    #[serde(default = "default_capacity")]
    pub max_concurrent_reads: usize,
}
fn verify_tls() -> bool {
    true
}
fn daemon_heartbeat() -> u64 {
    10
}
pub fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, GatewayError> {
    config::Config::builder()
        .add_source(config::File::from(path))
        .build()
        .and_then(config::Config::try_deserialize)
        .map_err(|_| configuration_error())
}
pub fn secret(name: &str) -> Result<Zeroizing<String>, GatewayError> {
    let value = Zeroizing::new(std::env::var(name).map_err(|_| configuration_error())?);
    validate_token(&value)?;
    Ok(value)
}
pub fn validate_token(value: &str) -> Result<(), GatewayError> {
    if !(32..=256).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(configuration_error());
    }
    Ok(())
}
pub fn validate_url(url: &Url) -> Result<(), GatewayError> {
    let local = url
        .host_str()
        .and_then(|h| h.parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || url.path() != "/"
    {
        return Err(configuration_error());
    }
    Ok(())
}
fn binding(enabled: bool, sidecar: &str, remote: &str) -> Result<(), GatewayError> {
    if !enabled
        || ![sidecar, remote].iter().all(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
    {
        return Err(configuration_error());
    }
    Ok(())
}
impl RelaySettings {
    pub fn validate(&self) -> Result<(), GatewayError> {
        binding(self.enabled, &self.sidecar_id, &self.remote_instance_id)?;
        if !self.bind_address.ip().is_loopback()
            || !(2..=300).contains(&self.heartbeat_timeout_seconds)
            || !(self.heartbeat_timeout_seconds + 1..=3600).contains(&self.session_ttl_seconds)
            || !(1..=128).contains(&self.max_pending_requests)
            || self.sidecar_token_env == self.gateway_token_env
        {
            return Err(configuration_error());
        }
        Ok(())
    }
}
impl DaemonSettings {
    pub fn validate(&self) -> Result<(), GatewayError> {
        binding(self.enabled, &self.sidecar_id, &self.remote_instance_id)?;
        validate_url(&self.relay_url)?;
        crate::internal::config::validate_tls_bypass_localhost_only(
            &self.local_client_portal_base_url,
            self.verify_broker_tls,
        )?;
        // A sidecar serves only the local manually authenticated retail gateway.
        let host = self
            .local_client_portal_base_url
            .host_str()
            .unwrap_or_default();
        if !(host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
            || !self.local_client_portal_base_url.username().is_empty()
            || self.local_client_portal_base_url.password().is_some()
            || self.local_client_portal_base_url.query().is_some()
            || self.local_client_portal_base_url.fragment().is_some()
            || !(1..=10).contains(&self.heartbeat_interval_seconds)
            || !(1..=128).contains(&self.max_concurrent_reads)
        {
            return Err(configuration_error());
        }
        Ok(())
    }
}
pub fn configuration_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Invalid sidecar configuration or missing strong environment credential",
        false,
        None,
    )
}
