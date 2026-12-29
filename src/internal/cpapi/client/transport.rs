//! Shared HTTP transport and response bounds for broker reads and writes.
use super::{ClientPortalClient, ErrorCode, GatewayError, Url, invalid_broker_response};

impl ClientPortalClient {
    /// Posts a JSON body to a path and decodes the JSON response.
    pub async fn post_json<T, B>(&self, path_segments: &[&str], body: &B) -> Result<T, GatewayError>
    where
        T: serde::de::DeserializeOwned,
        B: serde::Serialize + ?Sized,
    {
        let request = self.json_post(path_segments, body)?;
        self.send_json(request, map_transport_error).await
    }

    pub(in crate::internal::cpapi) async fn post_order(
        &self,
        path_segments: &[&str],
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, GatewayError> {
        let request = self.json_post(path_segments, body)?;
        self.send_json(request, map_order_send_error).await
    }

    fn json_post<B: serde::Serialize + ?Sized>(
        &self,
        path_segments: &[&str],
        body: &B,
    ) -> Result<reqwest::RequestBuilder, GatewayError> {
        let url = self.endpoint(path_segments, &[])?;
        Ok(self
            .http
            .post(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(body))
    }

    /// Deletes a path and decodes the JSON response.
    pub async fn delete_json<T>(&self, path_segments: &[&str]) -> Result<T, GatewayError>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = self.endpoint(path_segments, &[])?;
        let request = self
            .http
            .delete(url)
            .header(reqwest::header::ACCEPT, "application/json");
        self.send_json(request, map_order_send_error).await
    }

    pub(super) async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path_segments: &[&str],
        query_pairs: &[(&str, &str)],
    ) -> Result<T, GatewayError> {
        let url = self.endpoint(path_segments, query_pairs)?;

        self.get_json_url(url).await
    }

    async fn get_json_url<T: serde::de::DeserializeOwned>(
        &self,
        url: Url,
    ) -> Result<T, GatewayError> {
        let request = self.http.get(url);
        self.send_json(request, map_transport_error).await
    }

    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        on_send_error: fn(reqwest::Error) -> GatewayError,
    ) -> Result<T, GatewayError> {
        let mut response = request.send().await.map_err(on_send_error)?;
        if !response.status().is_success() {
            return Err(map_status_error(response.status()));
        }

        // This client never requests byte ranges. A fragment may parse as a
        // standalone JSON value but cannot establish a full snapshot or receipt.
        if response.status() == reqwest::StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE)
        {
            return Err(invalid_broker_response());
        }

        if response
            .content_length()
            .is_some_and(|length| length > self.max_body_bytes as u64)
        {
            return Err(map_body_too_large());
        }

        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_transport_error)? {
            if body.len().saturating_add(chunk.len()) > self.max_body_bytes {
                return Err(map_body_too_large());
            }
            body.extend_from_slice(&chunk);
        }

        serde_json::from_slice(&body).map_err(map_json_error)
    }

    pub(super) fn endpoint(
        &self,
        path_segments: &[&str],
        query_pairs: &[(&str, &str)],
    ) -> Result<Url, GatewayError> {
        let mut url = self.base_url.clone();
        url.set_query(None);
        url.set_fragment(None);
        {
            let mut segments = url.path_segments_mut().map_err(|_| invalid_endpoint())?;
            segments.pop_if_empty();
            for segment in path_segments {
                segments.push(validate_path_segment(segment)?);
            }
        }
        if !query_pairs.is_empty() {
            let mut query = url.query_pairs_mut();
            for (key, value) in query_pairs {
                query.append_pair(validate_query_key(key)?, validate_query_value(value)?);
            }
        }
        Ok(url)
    }
}

fn validate_path_segment(value: &str) -> Result<&str, GatewayError> {
    // URL path construction silently drops dot segments, changing the target.
    if matches!(value, "" | "." | "..")
        || value.trim() != value
        || value
            .chars()
            .any(|ch| ch.is_ascii_control() || matches!(ch, '/' | '\\' | '?' | '#'))
    {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

fn validate_query_key(value: &str) -> Result<&str, GatewayError> {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_ascii_control() || matches!(ch, '&' | '=' | '?' | '#'))
    {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

fn validate_query_value(value: &str) -> Result<&str, GatewayError> {
    if value.is_empty() || value.chars().any(|ch| ch.is_ascii_control()) {
        return Err(invalid_endpoint());
    }
    Ok(value)
}

pub(super) fn invalid_endpoint() -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        "Invalid Client Portal Gateway endpoint URL",
        false,
        Some("Use valid broker identifiers and base URL".to_string()),
    )
}

fn map_order_send_error(error: reqwest::Error) -> GatewayError {
    if error.is_connect() && !error.is_timeout() {
        return GatewayError::new(
            ErrorCode::BrokerRequestNotSent,
            "Client Portal connection failed before sending the order request",
            true,
            Some("Check Client Portal connectivity before retrying".into()),
        );
    }
    map_transport_error(error)
}

fn map_transport_error(_error: reqwest::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "Client Portal Gateway is unavailable",
        true,
        Some("Start or check Client Portal Gateway".to_string()),
    )
}

fn map_status_error(status: reqwest::StatusCode) -> GatewayError {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        GatewayError::new(
            ErrorCode::BrokerSessionRequired,
            "Broker session requires manual authentication",
            true,
            Some("Complete broker login manually".to_string()),
        )
    } else {
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "Client Portal Gateway returned an unavailable status",
            true,
            Some("Check Client Portal Gateway status".to_string()),
        )
    }
}

pub(super) fn map_json_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response could not be mapped safely",
        true,
        Some("Retry or inspect broker response safely".to_string()),
    )
}

fn map_body_too_large() -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerResponseInvalid,
        "Client Portal Gateway response exceeded the configured size limit",
        true,
        Some("Retry or inspect broker response size safely".to_string()),
    )
}
