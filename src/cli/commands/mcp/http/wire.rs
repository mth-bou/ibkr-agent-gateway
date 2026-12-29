//! Bounded HTTP request parsing and response framing.

use super::{
    BTreeMap, Duration, ErrorCode, GatewayError, HttpResponse, MAX_HTTP_BODY_BYTES,
    MAX_HTTP_HEADER_BYTES, ParsedHttpRequest, TcpStream, io_error,
};
use std::str::FromStr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) async fn read_http_request(
    stream: &mut TcpStream,
) -> Result<ParsedHttpRequest, GatewayError> {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 1024];
        let read = stream.read(&mut chunk).await.map_err(io_error)?;
        if read == 0 {
            return Err(invalid_http_request("HTTP request ended before headers"));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_HTTP_HEADER_BYTES + MAX_HTTP_BODY_BYTES {
            return Err(invalid_http_request("HTTP request is too large"));
        }
        if let Some(index) = find_header_end(&buffer) {
            if index + 4 > MAX_HTTP_HEADER_BYTES {
                return Err(invalid_http_request("HTTP request headers are too large"));
            }
            break index;
        }
        if buffer.len() > MAX_HTTP_HEADER_BYTES {
            return Err(invalid_http_request("HTTP request headers are too large"));
        }
    };
    let header_bytes = &buffer[..header_end];
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| invalid_http_request("HTTP request headers are not UTF-8"))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .filter(|line| !line.trim().is_empty())
        .ok_or_else(|| invalid_http_request("HTTP request line is missing"))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| invalid_http_request("HTTP method is missing"))?
        .to_string();
    let path = request_parts
        .next()
        .ok_or_else(|| invalid_http_request("HTTP path is missing"))?
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();
    if !path.starts_with('/')
        || !matches!(request_parts.next(), Some("HTTP/1.1" | "HTTP/1.0"))
        || request_parts.next().is_some()
    {
        return Err(invalid_http_request("HTTP request line is invalid"));
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(invalid_http_request("HTTP header is malformed"));
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || value
                .bytes()
                .any(|byte| byte.is_ascii_control() && byte != b'\t')
        {
            return Err(invalid_http_request("HTTP header is invalid"));
        }
        if headers
            .insert(name.to_ascii_lowercase(), value.trim().to_string())
            .is_some()
        {
            return Err(invalid_http_request(
                "Duplicate HTTP headers are not supported",
            ));
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(invalid_http_request(
            "HTTP transfer-encoding is not supported",
        ));
    }
    if headers
        .get("content-length")
        .is_some_and(|value| value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(invalid_http_request("HTTP content-length is invalid"));
    }
    let content_length = headers
        .get("content-length")
        .map(|value| usize::from_str(value))
        .transpose()
        .map_err(|_| invalid_http_request("HTTP content-length is invalid"))?
        .unwrap_or(0);
    if content_length > MAX_HTTP_BODY_BYTES {
        return Err(invalid_http_request("HTTP request body is too large"));
    }

    let body_start = header_end + 4;
    let mut body = buffer.get(body_start..).unwrap_or_default().to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let mut chunk = vec![0_u8; remaining.min(8192)];
        let read = stream.read(&mut chunk).await.map_err(io_error)?;
        if read == 0 {
            return Err(invalid_http_request("HTTP request body ended early"));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

pub(super) fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

pub(super) async fn write_http_response_with_timeout(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    response: HttpResponse,
    duration: Duration,
) -> Result<(), GatewayError> {
    tokio::time::timeout(duration, write_http_response(stream, response))
        .await
        .map_err(|_| io_error(std::io::Error::from(std::io::ErrorKind::TimedOut)))?
}

pub(super) async fn write_http_response(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    mut response: HttpResponse,
) -> Result<(), GatewayError> {
    response.headers.insert(
        "content-length".to_string(),
        response.body.len().to_string(),
    );
    response
        .headers
        .insert("connection".to_string(), "close".to_string());
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        http_reason(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.map_err(io_error)?;
    stream.write_all(&response.body).await.map_err(io_error)?;
    stream.flush().await.map_err(io_error)
}

const fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn invalid_http_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid HTTP MCP request".to_string()),
    )
}
