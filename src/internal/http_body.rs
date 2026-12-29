//! Bounded responses for clients that never request byte ranges.
//! Protocols decide which statuses and error envelopes they understand.

use reqwest::{Response, StatusCode, header::CONTENT_RANGE};

#[derive(Debug)]
pub(crate) enum BodyError {
    Partial,
    TooLarge,
    Transport(reqwest::Error),
}

pub(crate) async fn read_complete(
    mut response: Response,
    limit: usize,
) -> Result<Vec<u8>, BodyError> {
    // A fragment can be valid JSON and still describe an incomplete snapshot.
    if response.status() == StatusCode::PARTIAL_CONTENT
        || response.headers().contains_key(CONTENT_RANGE)
    {
        return Err(BodyError::Partial);
    }
    let declared = response.content_length();
    if declared.is_some_and(|length| length > limit as u64) {
        return Err(BodyError::TooLarge);
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(BodyError::Transport)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(BodyError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    if declared.is_some_and(|length| length != body.len() as u64) {
        return Err(BodyError::Partial);
    }
    Ok(body)
}
