//! Pooled, redirect-free authenticated transport with bounded streaming bodies.
use crate::internal::domain::{ErrorCode, GatewayError};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;
use url::Url;
pub const MAX_BODY: usize = 1024 * 1024;
#[derive(Clone)]
pub struct WireClient {
    client: reqwest::Client,
    base: Url,
}
impl WireClient {
    pub fn new(base: Url, token: &str) -> Result<Self, GatewayError> {
        super::config::validate_url(&base)?;
        super::config::validate_token(token)?;
        let mut headers = HeaderMap::new();
        let mut value =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| super::invalid())?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(8)
            .tcp_nodelay(true)
            .no_proxy()
            .build()
            .map_err(|_| super::invalid())?;
        Ok(Self { client, base })
    }
    pub async fn post<T: Serialize + Sync, R: DeserializeOwned>(
        &self,
        path: &str,
        payload: &T,
    ) -> Result<R, GatewayError> {
        if !matches!(
            path,
            "v1/session" | "v1/renew" | "v1/poll" | "v1/result" | "v1/disconnect" | "v1/broker"
        ) {
            return Err(super::invalid());
        }
        let bytes = serde_json::to_vec(payload).map_err(|_| super::invalid())?;
        if bytes.len() > MAX_BODY {
            return Err(super::invalid());
        }
        let url = self.base.join(path).map_err(|_| super::invalid())?;
        let mut response = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|_| super::unavailable())?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(GatewayError::new(
                ErrorCode::AuthTokenInvalid,
                "Sidecar authentication denied",
                false,
                None,
            ));
        }
        let status = response.status();
        // Admission limits and transient upstream failures have no protocol envelope.
        if status.is_server_error()
            || matches!(
                status,
                reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::REQUEST_TIMEOUT
            )
        {
            return Err(super::unavailable());
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BODY as u64)
        {
            return Err(super::invalid());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| super::unavailable())? {
            if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
                return Err(super::invalid());
            }
            bytes.extend_from_slice(&chunk);
        }
        let result: Result<R, GatewayError> =
            serde_json::from_slice(&bytes).map_err(|_| super::invalid())?;
        if !status.is_success() && result.is_ok() {
            return Err(super::unavailable());
        }
        result.map_err(super::redact_error)
    }
}
