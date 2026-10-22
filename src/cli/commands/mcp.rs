//! MCP serve command.

use crate::cli::{commands::account::parse_account_id, output::print_output};
use crate::internal::audit::{AuditResultStatus, AuditTailRequest, SqliteAuditWriter};
use crate::internal::auth::ScopeSet;
use crate::internal::backend::IbkrBackend;
use crate::internal::config::{LiveTradingConfig, RemoteMcpConfig};
use crate::internal::domain::{
    ContractId, ErrorCode, GatewayError, HistoricalBarsRequest, LocalUserId, OrdersHistoryRequest,
    ReadOnlyOrderStatus, RequestId, SessionId,
};
use crate::internal::orders::LiveOrderWriter;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::task::Poll;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, MissedTickBehavior};

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
const MAX_STDIO_FRAME_BYTES: usize = 1024 * 1024;
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
/// Both transports refresh the existing broker session every minute; authentication remains manual.
const BROKER_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct HttpConnectionTimeouts {
    read: Duration,
    write: Duration,
}

impl Default for HttpConnectionTimeouts {
    fn default() -> Self {
        Self {
            read: Duration::from_secs(10),
            write: Duration::from_secs(10),
        }
    }
}
type HttpConnectionFuture<'a> = Pin<Box<dyn Future<Output = Result<(), GatewayError>> + 'a>>;

/// MCP serve output.
#[derive(Debug, Serialize)]
pub struct McpServeOutput {
    /// Transport name.
    pub transport: String,
    /// Status message.
    pub status: String,
}

/// MCP serve command options.
pub struct McpServeOptions<'a> {
    /// Transport.
    pub transport: &'a str,
    /// Print a transport description and exit.
    pub describe: bool,
    /// Whether remote HTTP MCP is explicitly enabled for this invocation.
    pub enable_remote_mcp: bool,
    /// HTTP bind address.
    pub bind: &'a str,
    /// Remote MCP config loaded from the runtime config file.
    pub remote_mcp_config: &'a RemoteMcpConfig,
    /// Emit JSON output.
    pub json: bool,
    /// Live lifecycle reconciliation interval in seconds.
    pub live_reconciler_interval_seconds: u64,
    /// Whether the server-owned live kill switch starts open.
    pub open_live_kill_switch: bool,
    /// Explicit live policy loaded from operator configuration.
    pub live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    /// Explicitly selected paper broker writer.
    pub paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    /// Validated operator-owned paper account allowlist.
    pub paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    /// Whether grouped paper calls are explicitly offline simulations.
    pub simulate_paper_groups: bool,
}

/// Runs `ibkr-agent mcp serve`.
pub async fn serve(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    scopes: &ScopeSet,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: McpServeOptions<'_>,
) -> Result<(), GatewayError> {
    if options.open_live_kill_switch && !options.describe {
        if !live_config.enabled {
            return Err(GatewayError::new(
                ErrorCode::LiveTradingDisabled,
                "Cannot open live gate while live trading is disabled",
                false,
                None,
            ));
        }
        audit_writer
            .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(true))
            .await?;
    }
    let status = match options.transport {
        "stdio" => {
            if options.describe {
                crate::internal::mcp::serve_stdio_description()
            } else {
                return serve_stdio(
                    backend,
                    audit_writer,
                    scopes,
                    live_config,
                    live_writer,
                    &options,
                )
                .await;
            }
        }
        "http" => {
            if !options.enable_remote_mcp {
                return Err(GatewayError::new(
                    ErrorCode::ConfigRemoteMcpForbidden,
                    "HTTP MCP requires explicit remote enablement",
                    false,
                    Some("Pass --enable-remote-mcp with complete OAuth configuration".to_string()),
                ));
            }
            if !options.remote_mcp_config.enabled {
                return Err(GatewayError::new(
                    ErrorCode::ConfigRemoteMcpForbidden,
                    "HTTP MCP requires remote_mcp.enabled in the runtime config",
                    false,
                    Some("Configure remote_mcp before passing --enable-remote-mcp".to_string()),
                ));
            }
            let mut config = options.remote_mcp_config.clone();
            config.bind_address = options.bind.to_string();
            if options.describe {
                crate::internal::mcp::serve_http_description(&config)?
            } else {
                return serve_http(
                    backend,
                    audit_writer,
                    live_config,
                    live_writer,
                    &options,
                    &config,
                )
                .await;
            }
        }
        _ => {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Unsupported MCP transport",
                false,
                Some("Use --transport stdio or --transport http".to_string()),
            ));
        }
    };
    let output = McpServeOutput {
        transport: options.transport.to_string(),
        status,
    };
    print_output(options.json, &output.status, &output)
}

async fn serve_http(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: &McpServeOptions<'_>,
    config: &RemoteMcpConfig,
) -> Result<(), GatewayError> {
    crate::internal::config::validate_remote_mcp_config(config, config.enabled)?;
    let Some(jwks_url) = config.jwks_url.clone() else {
        return Err(GatewayError::new(
            ErrorCode::ConfigInvalid,
            "Remote MCP JWKS URL is not configured",
            false,
            Some("Configure remote_mcp.jwks_url".to_string()),
        ));
    };
    let listener = TcpListener::bind(&config.bind_address).await.map_err(|_| {
        GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            format!(
                "Unable to bind remote MCP HTTP listener on {}",
                config.bind_address
            ),
            true,
            Some("Choose an available remote_mcp bind address".to_string()),
        )
    })?;
    let jwks_client = crate::internal::oauth::JwksHttpClient::default();
    let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
    let rate_limiter = crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(config);
    let runtime = HttpServeRuntime {
        backend,
        audit_writer,
        live_config,
        live_writer,
        live_limit_policy: options.live_limit_policy,
        paper_writer: options.paper_writer,
        paper_trading_config: options.paper_trading_config,
        simulate_paper_groups: options.simulate_paper_groups,
        config,
        jwks_url,
        jwks_client,
        rate_limiter,
    };
    serve_http_listener(
        &runtime,
        &jwks_cache,
        listener,
        HttpConnectionTimeouts::default(),
    )
    .await
}

async fn serve_http_listener(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    listener: TcpListener,
    timeouts: HttpConnectionTimeouts,
) -> Result<(), GatewayError> {
    let mut connections: Vec<HttpConnectionFuture<'_>> = Vec::new();
    let maintenance = run_periodic_maintenance(
        runtime.backend,
        runtime.audit_writer,
        Duration::from_secs(runtime.live_config.reconciler_interval_seconds.max(1)),
    );
    tokio::pin!(maintenance);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (mut stream, _) = accepted.map_err(io_error)?;
                if http_connection_limit_reached(runtime.config, connections.len()) {
                    // A saturated or disconnected client cannot block admission indefinitely.
                    let _ = tokio::time::timeout(Duration::from_millis(100),
                        write_http_response(&mut stream, http_connection_limit_response(runtime.config))).await;
                } else {
                    connections.push(Box::pin(handle_http_connection(runtime, jwks_cache, stream, timeouts)));
                }
            }
            result = poll_one_http_connection(&mut connections), if !connections.is_empty() => {
                if let Err(error) = result {
                    tracing::warn!(error_code = ?error.code, "MCP HTTP connection ended with an error");
                }
            }
            _ = &mut maintenance => {}
        }
    }
}

struct HttpServeRuntime<'a> {
    backend: &'a dyn IbkrBackend,
    audit_writer: &'a SqliteAuditWriter,
    live_config: &'a LiveTradingConfig,
    live_writer: &'a dyn LiveOrderWriter,
    live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    simulate_paper_groups: bool,
    config: &'a RemoteMcpConfig,
    jwks_url: url::Url,
    jwks_client: crate::internal::oauth::JwksHttpClient,
    rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter,
}

async fn handle_http_request(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    request: ParsedHttpRequest,
) -> HttpResponse {
    if !http_origin_allowed(runtime.config, &request.headers) {
        return http_json_response(
            403,
            json!({"error":"origin_forbidden", "message":"Origin is not allowed"}),
        );
    }
    if request.method == "GET"
        && request.path == crate::internal::mcp::oauth_metadata::PROTECTED_RESOURCE_METADATA_PATH
    {
        return http_transport_response(
            crate::internal::mcp::http_server::protected_resource_metadata_response(runtime.config),
        );
    }
    if request.path == crate::internal::mcp::http_server::MCP_HTTP_PATH && request.method != "POST"
    {
        let mut response = http_json_response(
            405,
            json!({"error":"method_not_allowed", "message":"This endpoint supports JSON POST requests; an SSE event stream is not provided"}),
        );
        response
            .headers
            .insert("allow".to_string(), "POST".to_string());
        return response;
    }
    if request.method != "POST" || request.path != crate::internal::mcp::http_server::MCP_HTTP_PATH
    {
        return http_json_response(
            404,
            json!({
                "error": "not_found",
                "message": "Use POST /mcp or GET /.well-known/oauth-protected-resource"
            }),
        );
    }
    if request
        .headers
        .get("mcp-protocol-version")
        .is_some_and(|version| !SUPPORTED_PROTOCOL_VERSIONS.contains(&version.as_str()))
    {
        return http_json_response(
            400,
            json!({"error":"unsupported_protocol_version", "supported":SUPPORTED_PROTOCOL_VERSIONS}),
        );
    }
    if !runtime.rate_limiter.allows(&request.headers) {
        return http_json_response(
            429,
            json!({
                "error": "rate_limited",
                "message": "Too many remote MCP authorization attempts"
            }),
        );
    }

    let body = match serde_json::from_slice::<Value>(&request.body) {
        Ok(body) => body,
        Err(_) => {
            return http_json_response(400, jsonrpc_error(Value::Null, -32700, "Parse error"));
        }
    };
    if !valid_jsonrpc_request(&body) {
        return http_json_response(400, jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let jwks = match jwks_cache
        .lock()
        .await
        .get_or_fetch(
            &runtime.jwks_client,
            &runtime.jwks_url,
            time::OffsetDateTime::now_utc(),
        )
        .await
    {
        Ok(jwks) => jwks,
        Err(error) => {
            return http_json_response(
                503,
                json!({
                    "error": error.code,
                    "message": "Remote MCP cannot fetch JWKS"
                }),
            );
        }
    };
    let auth_verifier =
        match crate::internal::mcp::http_auth::RemoteMcpAuthVerifier::new(runtime.config, &jwks) {
            Ok(auth_verifier) => auth_verifier,
            Err(error) => {
                return http_json_response(
                    503,
                    json!({
                        "error": error.code,
                        "message": "Remote MCP cannot prepare token validation"
                    }),
                );
            }
        };
    let auth_context = match authorize_http_jsonrpc(
        runtime.config,
        &auth_verifier,
        &request.headers,
        &body,
        runtime.audit_writer,
    )
    .await
    {
        Ok(context) => context,
        Err(response) => return response,
    };
    let tool_runtime = StdioToolRuntime {
        backend: runtime.backend,
        audit_writer: runtime.audit_writer,
        scopes: &auth_context.scopes,
        user_id: auth_context.user_id.clone(),
        request_id: Some(auth_context.request_id.clone()),
        session_id: auth_context.session_id.clone(),
        live_config: runtime.live_config,
        live_writer: runtime.live_writer,
        live_limit_policy: runtime.live_limit_policy,
        paper_writer: runtime.paper_writer,
        paper_trading_config: runtime.paper_trading_config,
        simulate_paper_groups: runtime.simulate_paper_groups,
    };
    match handle_stdio_request(&tool_runtime, &body).await {
        Some(response) => http_json_response(200, response),
        None => HttpResponse {
            status: 202,
            headers: BTreeMap::new(),
            body: Vec::new(),
        },
    }
}

async fn handle_http_connection(
    runtime: &HttpServeRuntime<'_>,
    jwks_cache: &tokio::sync::Mutex<crate::internal::oauth::JwksCache>,
    mut stream: TcpStream,
    timeouts: HttpConnectionTimeouts,
) -> Result<(), GatewayError> {
    let response = match tokio::time::timeout(timeouts.read, read_http_request(&mut stream)).await {
        Ok(Ok(request)) => handle_http_request(runtime, jwks_cache, request).await,
        Err(_) => http_json_response(
            408,
            json!({"error":"request_timeout", "message":"HTTP request deadline expired"}),
        ),
        Ok(Err(error)) => http_json_response(
            400,
            json!({
                "error": error.code,
                "message": error.message
            }),
        ),
    };
    write_http_response_with_timeout(&mut stream, response, timeouts.write).await
}

fn http_connection_limit_reached(config: &RemoteMcpConfig, active_connections: usize) -> bool {
    active_connections >= config.max_connections
}

fn http_connection_limit_response(config: &RemoteMcpConfig) -> HttpResponse {
    http_json_response(
        503,
        json!({
            "error": "connection_limit_reached",
            "message": "Too many concurrent remote MCP HTTP connections",
            "max_connections": config.max_connections
        }),
    )
}

async fn poll_one_http_connection(
    connections: &mut Vec<HttpConnectionFuture<'_>>,
) -> Result<(), GatewayError> {
    std::future::poll_fn(|cx| {
        let mut index = 0;
        while index < connections.len() {
            match connections[index].as_mut().poll(cx) {
                Poll::Ready(result) => {
                    drop(connections.swap_remove(index));
                    return Poll::Ready(result);
                }
                Poll::Pending => index += 1,
            }
        }
        Poll::Pending
    })
    .await
}

async fn authorize_http_jsonrpc(
    config: &RemoteMcpConfig,
    auth_verifier: &crate::internal::mcp::http_auth::RemoteMcpAuthVerifier,
    headers: &BTreeMap<String, String>,
    body: &Value,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::auth::RemoteAuthContext, HttpResponse> {
    let auth = crate::internal::mcp::http_auth::authorize_remote_request_without_required_scope(
        config,
        auth_verifier,
        headers,
    );
    let status = if auth.is_ok() {
        AuditResultStatus::Authenticated
    } else {
        AuditResultStatus::DeniedAuth
    };
    let ids = crate::internal::mcp::session::HttpMcpSessionIds::from_headers(headers);
    let mut event = crate::internal::oauth::audit::build_remote_auth_audit_event(
        auth.as_ref()
            .map_or("unauthenticated", |context| context.subject.as_str()),
        auth.as_ref().map_or("", |context| context.issuer.as_str()),
        Vec::new(),
        status,
        None,
        None,
    );
    event.request_id = ids.request_id;
    event.session_id = ids.session_id;
    let safe_body = crate::internal::audit::redaction::scrub_json(body.clone()).0;
    event.input_hash = Some(crate::internal::audit::sha256_hex(
        &serde_json::to_vec(&safe_body)
            .map_err(output_error)
            .map_err(audit_unavailable_http_response)?,
    ));
    if let Ok(context) = &auth {
        event.user_id = context.user_id.clone();
        event.request_id = context.request_id.clone();
        event.session_id = context.session_id.clone();
        event.scopes = context.scopes.as_set().iter().cloned().collect();
    } else if let Err(response) = &auth {
        event.error_code = serde_json::from_value(response.body["error"].clone()).ok();
    }
    event.output_hash = Some(crate::internal::audit::sha256_hex(
        &serde_json::to_vec(
            &json!({"status":status, "user_id":event.user_id, "error_code":event.error_code}),
        )
        .map_err(output_error)
        .map_err(audit_unavailable_http_response)?,
    ));
    audit_writer
        .append(&event)
        .await
        .map_err(audit_unavailable_http_response)?;
    let context = auth.map_err(http_transport_response)?;
    if body.get("method").and_then(Value::as_str) == Some("tools/call") {
        let tool_name = body["params"]["name"]
            .as_str()
            .unwrap_or("<missing-tool-name>");
        if let Some(tool) = crate::internal::mcp::registry::find_local_tool_schema(tool_name)
            && !context.scopes.contains(&tool.scope)
        {
            let args = body["params"].get("arguments").unwrap_or(&Value::Null);
            let audit_context = crate::internal::mcp::audit::McpAuditContext {
                user_id: context.user_id.clone(),
                request_id: context.request_id.clone(),
                session_id: context.session_id.clone(),
                account_id_hash: args
                    .get("account_id")
                    .and_then(Value::as_str)
                    .map(|account| audit_writer.compute_account_id_hash(account))
                    .transpose()
                    .map_err(audit_unavailable_http_response)?,
                input_hash: crate::internal::audit::sha256_hex(
                    &serde_json::to_vec(
                        &crate::internal::audit::redaction::scrub_json(args.clone()).0,
                    )
                    .map_err(output_error)
                    .map_err(audit_unavailable_http_response)?,
                ),
            };
            record_mcp_tool_audit(audit_writer, &audit_context, tool_name, &tool.scope, None)
                .await
                .map_err(audit_unavailable_http_response)?;
            let error = GatewayError::new(
                ErrorCode::AuthMissingScope,
                "Missing required tool scope",
                false,
                None,
            );
            record_mcp_tool_audit(
                audit_writer,
                &audit_context,
                tool_name,
                &tool.scope,
                Some(&Err(error)),
            )
            .await
            .map_err(audit_unavailable_http_response)?;
            return Err(http_json_response(
                403,
                json!({"error":ErrorCode::AuthMissingScope, "message":"Authorization failed",
                    "oauth_protected_resource":crate::internal::mcp::oauth_metadata::protected_resource_metadata(config)}),
            ));
        }
    }
    Ok(context)
}

fn audit_unavailable_http_response(_error: GatewayError) -> HttpResponse {
    http_json_response(
        503,
        json!({"error":ErrorCode::AuditWriteFailed, "message":"MCP audit is unavailable"}),
    )
}

fn valid_jsonrpc_request(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    let Some(method) = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
    else {
        return false;
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object
            .get("params")
            .is_some_and(|params| !params.is_object())
        || object.contains_key("result")
        || object.contains_key("error")
    {
        return false;
    }
    match object.get("id") {
        Some(id) => {
            !method.starts_with("notifications/") && (id.is_string() || id.is_i64() || id.is_u64())
        }
        None => method.starts_with("notifications/"),
    }
}

fn http_origin_allowed(config: &RemoteMcpConfig, headers: &BTreeMap<String, String>) -> bool {
    let Some(origin) = headers.get("origin") else {
        return true;
    };
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return false;
    }
    if config
        .resource
        .as_ref()
        .is_some_and(|resource| origin.origin() == resource.origin())
    {
        return true;
    }
    let Ok(bind) = config.bind_address.parse::<std::net::SocketAddr>() else {
        return false;
    };
    let local_host = origin.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    local_host && origin.port_or_known_default() == Some(bind.port())
}

#[derive(Debug)]
struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, GatewayError> {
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

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn http_transport_response(
    response: crate::internal::mcp::http_server::HttpMcpResponse,
) -> HttpResponse {
    let body = serde_json::to_vec(&response.body).unwrap_or_else(|_| b"{}".to_vec());
    HttpResponse {
        status: response.status,
        headers: response.headers,
        body,
    }
}

fn http_json_response(status: u16, body: Value) -> HttpResponse {
    let body = crate::internal::audit::redaction::scrub_json(body).0;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    HttpResponse {
        status,
        headers,
        body: serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

async fn write_http_response_with_timeout(
    stream: &mut TcpStream,
    response: HttpResponse,
    duration: Duration,
) -> Result<(), GatewayError> {
    tokio::time::timeout(duration, write_http_response(stream, response))
        .await
        .map_err(|_| io_error(std::io::Error::from(std::io::ErrorKind::TimedOut)))?
}

async fn write_http_response(
    stream: &mut TcpStream,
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

fn maintenance_interval(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval.reset();
    interval
}

async fn run_periodic_maintenance(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    reconciliation_period: Duration,
) {
    let reconcile = async {
        let mut interval = maintenance_interval(reconciliation_period);
        loop {
            interval.tick().await;
            if let Err(error) = run_reconciliation_tick(backend, audit_writer).await {
                tracing::warn!(error_code = ?error.code, "MCP live reconciliation tick failed");
            }
        }
    };
    let keepalive = async {
        let mut interval = maintenance_interval(BROKER_KEEPALIVE_INTERVAL);
        loop {
            interval.tick().await;
            if let Err(error) = run_keepalive_tick(backend, audit_writer).await {
                tracing::warn!(error_code = ?error.code, "MCP broker keepalive tick failed");
            }
        }
    };
    tokio::join!(reconcile, keepalive);
}

async fn run_reconciliation_tick(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::orders::LiveOrderReconciliationReport, GatewayError> {
    crate::internal::orders::reconcile_live_orders_once(audit_writer, backend).await
}

async fn run_keepalive_tick(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
) -> Result<crate::internal::domain::BrokerSessionStatus, GatewayError> {
    let mut event = crate::internal::mcp::build_mcp_tool_event(
        "ibkr_session_keepalive",
        crate::internal::auth::HEALTH_READ,
        AuditResultStatus::Called,
    );
    event.user_id = LocalUserId::from_static("mcp-maintenance");
    audit_writer.append(&event).await?;
    let result = crate::internal::mcp::keepalive_once(backend).await;
    event.event_id = crate::internal::domain::AuditEventId::new();
    event.timestamp = OffsetDateTime::now_utc();
    event.event_type = crate::internal::audit::AuditEventType::BackendSessionChecked;
    event.result_status = if result.is_ok() {
        AuditResultStatus::Completed
    } else {
        AuditResultStatus::Failed
    };
    if let Err(error) = &result {
        event.error_code = Some(error.code);
    }
    audit_writer.append(&event).await?;
    result
}

async fn read_bounded_stdio_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, GatewayError> {
    // read_until retains bytes already appended to buffer when select cancels this future.
    // Limit each continuation using the retained length so missing newlines cannot grow memory.
    let remaining = MAX_STDIO_FRAME_BYTES
        .saturating_add(1)
        .saturating_sub(buffer.len());
    let read = (&mut *reader)
        .take(remaining as u64)
        .read_until(b'\n', buffer)
        .await
        .map_err(io_error)?;
    if buffer.len() > MAX_STDIO_FRAME_BYTES {
        return Err(invalid_mcp_request(
            "MCP stdio frame exceeds the maximum size",
        ));
    }
    if read == 0 && buffer.is_empty() {
        return Ok(None);
    }
    Ok(Some(std::mem::take(buffer)))
}

async fn serve_stdio(
    backend: &dyn IbkrBackend,
    audit_writer: &SqliteAuditWriter,
    scopes: &ScopeSet,
    live_config: &LiveTradingConfig,
    live_writer: &dyn LiveOrderWriter,
    options: &McpServeOptions<'_>,
) -> Result<(), GatewayError> {
    let stdin = tokio::io::stdin();
    let mut reader = tokio::io::BufReader::new(stdin);
    let mut frame_buffer = Vec::new();
    let mut stdout = tokio::io::stdout();
    let runtime = StdioToolRuntime {
        backend,
        audit_writer,
        scopes,
        user_id: LocalUserId::from_static("local-user"),
        request_id: None,
        session_id: SessionId::new(),
        live_config,
        live_writer,
        live_limit_policy: options.live_limit_policy,
        paper_writer: options.paper_writer,
        paper_trading_config: options.paper_trading_config,
        simulate_paper_groups: options.simulate_paper_groups,
    };
    let maintenance = run_periodic_maintenance(
        backend,
        audit_writer,
        Duration::from_secs(options.live_reconciler_interval_seconds.max(1)),
    );
    tokio::pin!(maintenance);

    loop {
        tokio::select! {
            frame = read_bounded_stdio_frame(&mut reader, &mut frame_buffer) => {
                let Some(frame) = frame? else { return Ok(()); };
                if frame.iter().all(u8::is_ascii_whitespace) { continue; }
                let response = match serde_json::from_slice::<Value>(&frame) {
                    Ok(request) => handle_stdio_request(&runtime, &request).await,
                    Err(_) => Some(jsonrpc_error(Value::Null, -32700, "Parse error")),
                };
                let Some(response) = response else {
                    continue;
                };
                let rendered = serde_json::to_string(&response).map_err(|_| {
                    GatewayError::new(
                        ErrorCode::OutputUnsafe,
                        "Failed to serialize MCP response",
                        false,
                        Some("Retry the MCP request".to_string()),
                    )
                })?;
                stdout
                    .write_all(rendered.as_bytes())
                    .await
                    .map_err(io_error)?;
                stdout.write_all(b"\n").await.map_err(io_error)?;
                stdout.flush().await.map_err(io_error)?;
            }
            _ = &mut maintenance => {}
        }
    }
}

#[derive(Clone)]
struct StdioToolRuntime<'a> {
    backend: &'a dyn IbkrBackend,
    audit_writer: &'a SqliteAuditWriter,
    scopes: &'a ScopeSet,
    user_id: LocalUserId,
    request_id: Option<RequestId>,
    session_id: SessionId,
    live_config: &'a LiveTradingConfig,
    live_writer: &'a dyn LiveOrderWriter,
    live_limit_policy: Option<&'a crate::internal::risk::LiveLimitPolicy>,
    paper_writer: &'a dyn crate::internal::orders::PaperOrderWriter,
    paper_trading_config: &'a crate::internal::config::PaperTradingConfig,
    simulate_paper_groups: bool,
}

async fn handle_stdio_request(runtime: &StdioToolRuntime<'_>, request: &Value) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if !valid_jsonrpc_request(request) {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(id, -32600, "Invalid Request"));
    };

    match method {
        "initialize" => {
            let Some(requested) = request["params"]["protocolVersion"].as_str() else {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "initialize requires params.protocolVersion",
                ));
            };
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "serverInfo":{"name":"ibkr-agent-gateway", "version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"tools":{}}
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "notifications/initialized" => None,
        "tools/list" => Some(jsonrpc_result(
            id,
            json!({
                "tools": crate::internal::mcp::registry::local_tool_schemas_for_scopes(runtime.scopes)
                    .into_iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "inputSchema": tool.input_schema,
                            "outputSchema": tool.output_schema,
                            "annotations": { "scope": tool.scope }
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )),
        "tools/call" => Some(match call_tool(runtime, request).await {
            Ok(value) => {
                let safe_value = crate::internal::audit::redaction::scrub_json(value).0;
                jsonrpc_result(
                    id,
                    json!({
                        "content":[{"type":"text", "text":safe_value.to_string()}],
                        "structuredContent":{"data":safe_value},
                        "isError":false
                    }),
                )
            }
            Err(error) => {
                let message = crate::internal::audit::redaction::scrub_text(&format!(
                    "{:?}: {}",
                    error.code, error.message
                ));
                let name = request["params"]["name"]
                    .as_str()
                    .unwrap_or("<missing-tool-name>");
                let empty_arguments = json!({});
                let arguments = request["params"]
                    .get("arguments")
                    .unwrap_or(&empty_arguments);
                if matches!(
                    error.code,
                    ErrorCode::AuditWriteFailed
                        | ErrorCode::AuditChainInvalid
                        | ErrorCode::OutputUnsafe
                ) {
                    jsonrpc_error(id, -32603, &message)
                } else if matches!(
                    error.code,
                    ErrorCode::AuthMissingScope | ErrorCode::AuditReadForbidden
                ) {
                    jsonrpc_error(id, -32000, &message)
                } else if crate::internal::mcp::registry::find_local_tool_schema(name).is_none()
                    || crate::internal::mcp::registry::validate_tool_arguments(name, arguments)
                        .is_err()
                {
                    jsonrpc_error(id, -32602, &message)
                } else {
                    // Valid tool invocations report execution failures as MCP results.
                    jsonrpc_result(
                        id,
                        json!({"isError":true, "content":[{"type":"text", "text":message}]}),
                    )
                }
            }
        }),
        _ => Some(jsonrpc_error(id, -32601, "Method not found")),
    }
}

async fn call_tool(runtime: &StdioToolRuntime<'_>, request: &Value) -> Result<Value, GatewayError> {
    let params = request.get("params").unwrap_or(&Value::Null);
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("<missing-tool-name>");
    let empty_arguments = json!({});
    let args = params.get("arguments").unwrap_or(&empty_arguments);
    let tool = crate::internal::mcp::registry::find_local_tool_schema(name);
    let scope = tool.as_ref().map_or("", |tool| tool.scope.as_str());
    let context = mcp_audit_context(runtime, args)?;
    // Fail closed before reads, workflow persistence, or broker writes.
    record_mcp_tool_audit(runtime.audit_writer, &context, name, scope, None).await?;
    let result = match tool {
        Some(_) => match crate::internal::mcp::enforce_scope(runtime.scopes, scope) {
            Ok(()) => match crate::internal::mcp::registry::validate_tool_arguments(name, args) {
                Ok(()) => execute_tool(runtime, name, args).await,
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        None => Err(unavailable_mcp_tool(name)),
    };
    record_mcp_tool_audit(runtime.audit_writer, &context, name, scope, Some(&result)).await?;
    result
}

fn mcp_audit_context(
    runtime: &StdioToolRuntime<'_>,
    args: &Value,
) -> Result<crate::internal::mcp::audit::McpAuditContext, GatewayError> {
    let safe_input = crate::internal::audit::redaction::scrub_json(args.clone()).0;
    Ok(crate::internal::mcp::audit::McpAuditContext {
        user_id: runtime.user_id.clone(),
        request_id: runtime.request_id.clone().unwrap_or_default(),
        session_id: runtime.session_id.clone(),
        account_id_hash: args
            .get("account_id")
            .and_then(Value::as_str)
            .map(|account| runtime.audit_writer.compute_account_id_hash(account))
            .transpose()?,
        input_hash: crate::internal::audit::sha256_hex(
            &serde_json::to_vec(&safe_input).map_err(output_error)?,
        ),
    })
}

async fn execute_tool(
    runtime: &StdioToolRuntime<'_>,
    name: &str,
    args: &Value,
) -> Result<Value, GatewayError> {
    match name {
        "ibkr_health" => Ok(json!({ "gateway": "ok", "read_only": true })),
        "ibkr_backend_status" | "ibkr_session_requirements" => Ok(serde_json::to_value(
            runtime.backend.session_status().await?,
        )
        .map_err(output_error)?),
        "ibkr_session_renew" => {
            Ok(serde_json::to_value(runtime.backend.keepalive().await?).map_err(output_error)?)
        }
        "ibkr_kill_switch_status" => Ok(serde_json::to_value(
            runtime.audit_writer.live_kill_switch().await?,
        )
        .map_err(output_error)?),
        "ibkr_accounts_list" => {
            Ok(serde_json::to_value(runtime.backend.list_accounts().await?)
                .map_err(output_error)?)
        }
        "ibkr_account_metadata" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.account_metadata(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_account_summary" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(runtime.backend.account_summary(&account).await?)
        }
        "ibkr_pnl_daily" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_daily(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_pnl_realtime" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.pnl_realtime(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_positions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.positions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_portfolio_snapshot" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(runtime.backend.portfolio_snapshot(&account).await?)
        }
        "ibkr_contracts_search" => Ok(serde_json::to_value(
            runtime
                .backend
                .search_contracts(arg_string(args, "query")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_contract_resolve" => Ok(serde_json::to_value(
            runtime
                .backend
                .resolve_contract(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_snapshot" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_snapshot(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_historical_bars" => {
            let request = HistoricalBarsRequest {
                contract_id: parse_contract_id(arg_string(args, "contract_id")?)?,
                duration: arg_string(args, "duration")?.to_string(),
                bar_size: arg_string(args, "bar_size")?.to_string(),
                outside_regular_trading_hours: false,
            };
            Ok(
                serde_json::to_value(runtime.backend.historical_bars(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_options_chain" => Ok(serde_json::to_value(
            runtime
                .backend
                .options_chain(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_option_greeks" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.option_greeks(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_market_depth" => {
            let contract_id = parse_contract_id(arg_string(args, "contract_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.market_depth(&contract_id).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_scanner_run" => Ok(serde_json::to_value(
            runtime
                .backend
                .scanner_run(arg_string(args, "scanner_code")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_list" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_list(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_news_article" => Ok(serde_json::to_value(
            runtime
                .backend
                .news_article(arg_string(args, "article_id")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_fundamentals_get" => Ok(serde_json::to_value(
            runtime
                .backend
                .fundamentals_get(arg_string(args, "symbol")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_session" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_session(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_market_holidays" => Ok(serde_json::to_value(
            runtime
                .backend
                .market_holidays(arg_string(args, "exchange")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_currency_rate" => Ok(serde_json::to_value(
            runtime
                .backend
                .currency_rate(arg_string(args, "base")?, arg_string(args, "quote")?)
                .await?,
        )
        .map_err(output_error)?),
        "ibkr_transfer_history" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.transfer_history(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.orders(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_orders_history" => {
            let request = parse_orders_history_request(args)?;
            Ok(
                serde_json::to_value(runtime.backend.orders_history(&request).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_order_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(serde_json::to_value(
                runtime
                    .backend
                    .order_status(&account, arg_string(args, "broker_order_id")?)
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_executions_list" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            Ok(
                serde_json::to_value(runtime.backend.executions(&account).await?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_limits_status" => {
            let account = parse_account_id(arg_string(args, "account_id")?)?;
            let policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let counts = runtime
                .audit_writer
                .live_rate_counts_with_session_currency(
                    &account,
                    policy
                        .frequency_limit
                        .map(|frequency| frequency.window_seconds),
                    policy
                        .session_limit
                        .as_ref()
                        .and_then(|limit| limit.max_session_notional.as_ref())
                        .map(|notional| &notional.currency),
                )
                .await?;
            Ok(
                serde_json::to_value(build_limits_status(account, &policy, counts)?)
                    .map_err(output_error)?,
            )
        }
        "ibkr_audit_tail" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .tail_verified(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_audit_export" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(100);
            Ok(serde_json::to_value(
                runtime
                    .audit_writer
                    .export_jsonl(AuditTailRequest::new(limit))
                    .await?,
            )
            .map_err(output_error)?)
        }
        "ibkr_approvals_create" => {
            crate::internal::mcp::enforce_scope(
                runtime.scopes,
                crate::internal::auth::APPROVALS_CREATE,
            )?;
            let account_id = parse_account_id(arg_string(args, "account_id")?)?;
            let preview_id =
                crate::internal::domain::OrderPreviewId::parse(arg_string(args, "preview_id")?)?;
            let ttl_seconds = args
                .get("ttl_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(300);
            let preview_record = runtime
                .audit_writer
                .load_order_preview(&preview_id)
                .await?
                .ok_or_else(missing_mcp_approval_preview)?;
            if preview_record.validated_order.account_id != account_id {
                return Err(GatewayError::new(
                    ErrorCode::ApprovalPreviewMismatch,
                    "Approval account does not match the preview account",
                    false,
                    Some("Create the approval for the account used by the preview".to_string()),
                ));
            }
            if preview_record.preview.expires_at <= OffsetDateTime::now_utc() {
                return Err(GatewayError::new(
                    ErrorCode::PaperApprovalRequired,
                    "Cannot approve an expired order preview",
                    false,
                    Some("Create a fresh preview before approval".to_string()),
                ));
            }
            let mut service = crate::internal::approval::ApprovalService::default();
            let approval = service.create_approval(
                preview_id,
                account_id,
                runtime.user_id.clone(),
                ttl_seconds,
            );
            runtime.audit_writer.append_approval(&approval).await?;
            serde_json::to_value(approval).map_err(output_error)
        }
        "ibkr_order_preview"
        | "ibkr_bracket_order_preview"
        | "ibkr_paper_order_submit"
        | "ibkr_paper_order_cancel"
        | "ibkr_paper_order_modify"
        | "ibkr_paper_bracket_order_submit" => {
            if name == "ibkr_paper_bracket_order_submit" {
                if !runtime.simulate_paper_groups {
                    return Err(GatewayError::new(
                        ErrorCode::BrokerCapabilityUnavailable,
                        "Selected paper writer has no broker-linked bracket capability",
                        false,
                        None,
                    ));
                }
                let account = parse_account_id(arg_string(args, "account_id")?)?;
                if !runtime.paper_trading_config.enabled
                    || !runtime
                        .paper_trading_config
                        .allowed_accounts
                        .contains(&account)
                {
                    return Err(GatewayError::new(
                        ErrorCode::PaperTradingDisabled,
                        "Paper account is not enabled in operator configuration",
                        false,
                        None,
                    ));
                }
            }
            if name == "ibkr_bracket_order_preview" || name == "ibkr_paper_bracket_order_submit" {
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: crate::internal::risk::LiveLimitPolicy::default(),
                    live_group_writer: &crate::internal::orders::LocalCandidateLiveGroupWriter,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let context = crate::internal::mcp::order_workflows::McpOrderWorkflowContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
            };
            let paper = crate::internal::mcp::order_workflows::McpPaperOrderRuntime {
                config: runtime.paper_trading_config,
                writer: runtime.paper_writer,
            };
            crate::internal::mcp::order_workflows::handle_order_workflow_tool_with_runtime(
                &context,
                &paper,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        "ibkr_live_order_submit"
        | "ibkr_live_order_cancel"
        | "ibkr_live_order_modify"
        | "ibkr_live_bracket_order_submit" => {
            if name == "ibkr_live_bracket_order_submit" {
                let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                    runtime.live_config,
                    runtime.live_limit_policy,
                )?;
                let live_group_writer =
                    crate::internal::orders::SequentialLiveOrderGroupWriter::new(
                        runtime.live_writer,
                    );
                let context = crate::internal::mcp::order_groups::McpOrderGroupContext {
                    backend: runtime.backend,
                    audit_writer: runtime.audit_writer,
                    live_config: runtime.live_config.clone(),
                    live_limit_policy: live_policy,
                    live_group_writer: &live_group_writer,
                    kill_switch: runtime.audit_writer.live_kill_switch().await?,
                    migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                        runtime.live_config.paper_to_live_checklist_acknowledged,
                    ),
                };
                return crate::internal::mcp::order_groups::handle_order_group_tool(
                    &context,
                    runtime.scopes,
                    name,
                    args,
                )
                .await;
            }
            let live_policy = crate::cli::commands::orders_live::configured_live_limit_policy(
                runtime.live_config,
                runtime.live_limit_policy,
            )?;
            let policy_registry = crate::internal::risk::StaticPolicyRegistry::single(live_policy);
            let context = crate::internal::mcp::live_orders::McpLiveOrderContext {
                backend: runtime.backend,
                audit_writer: runtime.audit_writer,
                writer: runtime.live_writer,
                policy_registry: &policy_registry,
                live_config: runtime.live_config.clone(),
                kill_switch: runtime.audit_writer.live_kill_switch().await?,
                migration_checklist: crate::cli::commands::orders_live::migration_checklist(
                    runtime.live_config.paper_to_live_checklist_acknowledged,
                ),
            };
            crate::internal::mcp::live_orders::handle_live_order_tool(
                &context,
                runtime.scopes,
                name,
                args,
            )
            .await
        }
        _ => Err(unavailable_mcp_tool(name)),
    }
}

async fn record_mcp_tool_audit(
    audit_writer: &SqliteAuditWriter,
    context: &crate::internal::mcp::audit::McpAuditContext,
    tool_name: &str,
    scope: &str,
    result: Option<&Result<Value, GatewayError>>,
) -> Result<(), GatewayError> {
    let status = match result {
        Some(Ok(_)) => AuditResultStatus::Completed,
        Some(Err(error)) => mcp_audit_status_for_error(error),
        None => AuditResultStatus::Called,
    };
    let safe_tool_name = crate::internal::audit::redaction::scrub_text(tool_name);
    let mut event = crate::internal::mcp::audit::build_contextual_mcp_tool_event(
        &safe_tool_name,
        scope,
        status,
        context,
    );
    if let Some(result) = result {
        let safe = crate::internal::audit::redaction::scrub_json(
            serde_json::to_value(result).map_err(output_error)?,
        )
        .0;
        event.output_hash = Some(crate::internal::audit::sha256_hex(
            &serde_json::to_vec(&safe).map_err(output_error)?,
        ));
        if let Err(error) = result {
            event.error_code = Some(error.code);
        }
    }
    audit_writer.append(&event).await
}

const fn mcp_audit_status_for_error(error: &GatewayError) -> AuditResultStatus {
    match error.code {
        ErrorCode::AuthMissingScope | ErrorCode::AuditReadForbidden => {
            AuditResultStatus::DeniedScope
        }
        ErrorCode::ReadonlyWriteForbidden
        | ErrorCode::ReadonlyOrderPreviewForbidden
        | ErrorCode::ReadonlyOrderSubmitForbidden
        | ErrorCode::ReadonlyOrderCancelForbidden
        | ErrorCode::OrderPreviewDisabled
        | ErrorCode::OrderPolicyRefused
        | ErrorCode::PaperTradingDisabled
        | ErrorCode::PaperApprovalRequired
        | ErrorCode::PaperIdempotencyConflict
        | ErrorCode::LiveTradingDisabled
        | ErrorCode::LiveGateMissing
        | ErrorCode::LiveLimitRefused
        | ErrorCode::LiveKillSwitchClosed
        | ErrorCode::LiveMigrationRequired => AuditResultStatus::Refused,
        _ => AuditResultStatus::Failed,
    }
}

fn unavailable_mcp_tool(name: &str) -> GatewayError {
    if crate::internal::mcp::is_forbidden_tool_name(name) {
        return crate::internal::mcp::refuse_forbidden_tool(name);
    }
    GatewayError::new(
        ErrorCode::ReadonlyWriteForbidden,
        format!("MCP tool {name} is not available on this MCP transport"),
        false,
        Some("Use a registered MCP tool with the required scope".to_string()),
    )
}

fn arg_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid_mcp_request(&format!("Missing MCP argument: {key}")))
}

fn parse_contract_id(contract_id: &str) -> Result<ContractId, GatewayError> {
    ContractId::new(contract_id).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::InputInvalidContract,
            "Contract id is required",
            false,
            Some("Use a resolved contract id".to_string()),
        )
    })
}

fn parse_orders_history_request(args: &Value) -> Result<OrdersHistoryRequest, GatewayError> {
    let account_id = parse_account_id(arg_string(args, "account_id")?)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(100)
        .clamp(
            OrdersHistoryRequest::MIN_LIMIT,
            OrdersHistoryRequest::MAX_LIMIT,
        );
    Ok(OrdersHistoryRequest {
        account_id,
        from: parse_optional_rfc3339(args, "from")?,
        to: parse_optional_rfc3339(args, "to")?,
        status: parse_optional_order_status(args)?,
        limit,
    })
}

fn parse_optional_rfc3339(
    args: &Value,
    key: &str,
) -> Result<Option<time::OffsetDateTime>, GatewayError> {
    let Some(value) = args.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(Some)
        .map_err(|_| invalid_mcp_request(&format!("{key} must be an RFC3339 timestamp")))
}

fn parse_optional_order_status(args: &Value) -> Result<Option<ReadOnlyOrderStatus>, GatewayError> {
    let Some(value) = args.get("status").and_then(Value::as_str) else {
        return Ok(None);
    };
    let status = match value {
        "open" => ReadOnlyOrderStatus::Open,
        "filled" => ReadOnlyOrderStatus::Filled,
        "cancelled" | "canceled" => ReadOnlyOrderStatus::Cancelled,
        "unknown" => ReadOnlyOrderStatus::Unknown,
        _ => {
            return Err(invalid_mcp_request(
                "status must be open, filled, cancelled, or unknown",
            ));
        }
    };
    Ok(Some(status))
}

fn build_limits_status(
    account_id: crate::internal::domain::AccountId,
    policy: &crate::internal::risk::LiveLimitPolicy,
    counts: crate::internal::audit::LiveRateCounts,
) -> Result<crate::internal::risk::LimitsStatus, GatewayError> {
    let remaining_window_orders = policy
        .frequency_limit
        .map(|limit| limit.max_orders.saturating_sub(counts.submitted_in_window));
    let remaining_session_orders = policy.session_limit.as_ref().map(|limit| {
        limit
            .max_orders_per_session
            .saturating_sub(counts.submitted_in_session)
    });
    let remaining_session_notional = match (
        policy
            .session_limit
            .as_ref()
            .and_then(|limit| limit.max_session_notional.as_ref()),
        counts.session_notional.as_ref(),
    ) {
        (Some(max), Some(used)) if max.currency == used.currency => {
            Some(crate::internal::domain::Money {
                amount: (max.amount - used.amount).max(rust_decimal::Decimal::ZERO),
                currency: max.currency.clone(),
            })
        }
        (Some(max), None) => Some(max.clone()),
        _ => None,
    };
    Ok(crate::internal::risk::LimitsStatus {
        account_id,
        policy_id: policy.policy_id.clone(),
        submitted_in_window: counts.submitted_in_window,
        submitted_in_session: counts.submitted_in_session,
        session_notional: counts.session_notional,
        remaining_window_orders,
        remaining_session_orders,
        remaining_session_notional,
        timestamp: time::OffsetDateTime::now_utc(),
    })
}

fn invalid_mcp_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid MCP tools/call request".to_string()),
    )
}

fn invalid_http_request(message: &str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Send a valid HTTP MCP request".to_string()),
    )
}

fn output_error(_error: serde_json::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::OutputUnsafe,
        "Failed to serialize MCP tool result",
        false,
        Some("Retry the MCP request".to_string()),
    )
}

fn missing_mcp_approval_preview() -> GatewayError {
    GatewayError::new(
        ErrorCode::PaperApprovalRequired,
        "MCP approval creation requires an existing order preview",
        false,
        Some("Call ibkr_order_preview and pass its preview_id".to_string()),
    )
}

fn io_error(_error: std::io::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerBackendUnavailable,
        "MCP stdio transport failed",
        true,
        Some("Restart the MCP client connection".to_string()),
    )
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": crate::internal::audit::redaction::scrub_text(message)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::audit::{AuditHmacKey, AuditTailRequest};
    use crate::internal::auth::{
        ACCOUNTS_READ, APPROVALS_CREATE, HEALTH_READ, ORDERS_PAPER_SUBMIT, ORDERS_PREVIEW, ScopeSet,
    };
    use crate::internal::backend::{FakeBackend, FakeFixtureStore};
    use crate::internal::config::LiveTradingConfig;
    use crate::internal::domain::{ErrorCode, GatewayError, OrderPreviewId};
    use crate::internal::orders::LocalCandidateLiveWriter;
    use std::sync::Arc;

    async fn test_writer() -> Result<SqliteAuditWriter, GatewayError> {
        let key = Arc::new(AuditHmacKey::ephemeral()?);
        SqliteAuditWriter::connect("sqlite::memory:", key).await
    }

    fn fake_backend() -> FakeBackend {
        FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
    }

    async fn stdio_request(
        backend: &FakeBackend,
        writer: &SqliteAuditWriter,
        scopes: &ScopeSet,
        request: &Value,
    ) -> Option<Value> {
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let runtime = StdioToolRuntime {
            backend,
            audit_writer: writer,
            scopes,
            user_id: LocalUserId::from_static("mcp-test"),
            request_id: None,
            session_id: SessionId::new(),
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
        };
        handle_stdio_request(&runtime, request).await
    }

    fn mcp_text_payload(response: &Value) -> Result<Value, GatewayError> {
        let Some(text) = response["result"]["content"][0]["text"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "MCP response did not include text content",
                false,
                None,
            ));
        };
        serde_json::from_str(text).map_err(|_| {
            GatewayError::new(
                ErrorCode::OutputUnsafe,
                "MCP response text was not valid JSON",
                false,
                None,
            )
        })
    }

    #[tokio::test]
    async fn an_existing_mcp_runtime_observes_operator_gate_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let backend = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let audit =
            SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?))
                .await?;
        let scopes = ScopeSet::read_only([crate::internal::auth::HEALTH_READ])?;
        let config = LiveTradingConfig::default();
        let runtime = StdioToolRuntime {
            backend: &backend,
            audit_writer: &audit,
            scopes: &scopes,
            user_id: LocalUserId::from_static("operator"),
            request_id: Some(crate::internal::domain::RequestId::new()),
            session_id: SessionId::new(),
            live_config: &config,
            live_writer: &LocalCandidateLiveWriter,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
        };
        let request = json!({"params":{"name":"ibkr_kill_switch_status","arguments":{}}});
        assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
        audit
            .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(true))
            .await?;
        assert_eq!(call_tool(&runtime, &request).await?["state"], "open");
        audit
            .set_live_kill_switch(&crate::cli::commands::orders_live::kill_switch(false))
            .await?;
        assert_eq!(call_tool(&runtime, &request).await?["state"], "closed");
        Ok(())
    }

    #[tokio::test]
    async fn transport_audit_records_call_and_result_with_identity_and_hashes()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([crate::internal::auth::PORTFOLIO_READ])?;
        let request = json!({"jsonrpc":"2.0", "id":42, "method":"tools/call",
            "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}});
        let response = stdio_request(&backend, &writer, &scopes, &request)
            .await
            .ok_or("response")?;
        assert!(response.get("result").is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        let completed = &tail.events[0].event;
        let called = &tail.events[1].event;
        assert_eq!(
            called.event_type,
            crate::internal::audit::AuditEventType::ToolCalled
        );
        assert_eq!(
            completed.event_type,
            crate::internal::audit::AuditEventType::ToolCompleted
        );
        assert_eq!(called.user_id.as_str(), "mcp-test");
        assert_eq!(called.user_id, completed.user_id);
        assert_eq!(called.session_id, completed.session_id);
        assert_eq!(called.request_id, completed.request_id);
        assert_eq!(
            called.account_id_hash,
            Some(writer.compute_account_id_hash("DU1234567")?)
        );
        assert_eq!(called.account_id_hash, completed.account_id_hash);
        assert!(called.input_hash.is_some());
        assert_eq!(called.input_hash, completed.input_hash);
        assert!(called.output_hash.is_none());
        assert!(completed.output_hash.is_some());
        assert!(!serde_json::to_string(&tail)?.contains("synthetic-input-secret"));
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_audit_refuses_before_preview_side_effect()
    -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "ibkr-audit-unavailable-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let writer = SqliteAuditWriter::connect(&url, Arc::new(AuditHmacKey::ephemeral()?)).await?;
        let pool = sqlx_sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await?;
        sqlx_core::query::query("DROP TABLE audit_events")
            .execute(&pool)
            .await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
        let response = stdio_request(&backend, &writer, &scopes, &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":"ibkr_order_preview", "arguments":{"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1", "order_type":"limit", "time_in_force":"day", "limit_price":"100"}}})).await.ok_or("response")?;
        assert!(response.get("error").is_some());
        let (count,): (i64,) =
            sqlx_core::query_as::query_as("SELECT COUNT(*) FROM order_preview_records")
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            count, 0,
            "preview was persisted before the audit precondition"
        );
        pool.close().await;
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[cfg(feature = "unstable-internal-test-support")]
    #[tokio::test]
    async fn remote_audit_correlates_callers_and_records_auth_and_scope_denials()
    -> Result<(), Box<dyn std::error::Error>> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use hmac::{Hmac, Mac};
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let config = RemoteMcpConfig {
            enabled: true,
            resource: Some(url::Url::parse("https://gateway.example/mcp")?),
            issuer: Some(url::Url::parse("https://issuer.example/")?),
            jwks_url: Some(url::Url::parse("https://issuer.example/jwks")?),
            audiences: vec!["https://gateway.example/mcp".to_string()],
            allowed_scopes: vec![
                HEALTH_READ.to_string(),
                ACCOUNTS_READ.to_string(),
                crate::internal::auth::PORTFOLIO_READ.to_string(),
            ],
            token_id_hmac_secret: Some("synthetic-token-fingerprint-secret".to_string()),
            ..RemoteMcpConfig::default()
        };
        let jwks_url = config.jwks_url.clone().ok_or("jwks")?;
        let jwks = crate::internal::oauth::Jwks {
            keys: vec![crate::internal::oauth::Jwk {
                kid: Some("synthetic-test-key".to_string()),
                kty: "oct".to_string(),
                alg: Some("HS256".to_string()),
                k: Some(URL_SAFE_NO_PAD.encode(b"synthetic-jwt-signing-key")),
                n: None,
                e: None,
            }],
        };
        let mut cache = crate::internal::oauth::JwksCache::default();
        cache.insert(&jwks_url, jwks, OffsetDateTime::now_utc());
        let cache = tokio::sync::Mutex::new(cache);
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::default(),
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let mut bearer_tokens = Vec::new();
        for (subject, scope, tool, expected_status) in [
            (
                "alice",
                crate::internal::auth::PORTFOLIO_READ,
                "ibkr_account_summary",
                200,
            ),
            (
                "bob",
                crate::internal::auth::PORTFOLIO_READ,
                "ibkr_account_summary",
                200,
            ),
            ("scope-denied", HEALTH_READ, "ibkr_accounts_list", 403),
            ("unknown-tool", HEALTH_READ, "synthetic_unknown_tool", 200),
        ] {
            let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                &json!({"alg":"HS256", "kid":"synthetic-test-key"}),
            )?);
            let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"sub":subject, "iss":"https://issuer.example/",
                "aud":"https://gateway.example/mcp", "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(5)).unix_timestamp(), "scope":scope}))?);
            let signing_input = format!("{header}.{claims}");
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"synthetic-jwt-signing-key")?;
            mac.update(signing_input.as_bytes());
            let token = format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            );
            bearer_tokens.push(token.clone());
            let request_id = RequestId::new();
            let session_id = SessionId::new();
            let headers = BTreeMap::from([
                ("authorization".to_string(), format!("Bearer {token}")),
                ("x-request-id".to_string(), request_id.as_uuid().to_string()),
                (
                    "mcp-session-id".to_string(),
                    session_id.as_uuid().to_string(),
                ),
            ]);
            let response = handle_http_request(&runtime, &cache, ParsedHttpRequest {method:"POST".to_string(),path:"/mcp".to_string(), headers,
                body:serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":tool, "arguments":{"account_id":"DU1234567"}}}))?}).await;
            assert_eq!(
                response.status,
                expected_status,
                "{subject}: {}",
                String::from_utf8_lossy(&response.body)
            );
            let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
            let events = tail
                .events
                .iter()
                .filter(|record| record.event.request_id == request_id)
                .collect::<Vec<_>>();
            assert_eq!(events.len(), 3, "{subject}");
            for record in &events {
                assert_eq!(
                    record.event.user_id.as_str(),
                    format!("https://issuer.example/:{subject}")
                );
                assert_eq!(record.event.session_id, session_id);
                assert!(record.event.input_hash.is_some());
            }
            assert_eq!(
                events[2].event.event_type,
                crate::internal::audit::AuditEventType::RemoteAuthSucceeded
            );
            assert_eq!(
                events[1].event.event_type,
                crate::internal::audit::AuditEventType::ToolCalled
            );
            if subject == "scope-denied" {
                assert_eq!(
                    events[0].event.result_status,
                    AuditResultStatus::DeniedScope
                );
            }
        }
        let response = handle_http_request(
            &runtime,
            &cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: "/mcp".to_string(),
                headers: BTreeMap::from([(
                    "authorization".to_string(),
                    "Bearer synthetic-invalid-bearer".to_string(),
                )]),
                body: serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}))?,
            },
        )
        .await;
        assert_eq!(response.status, 401);
        let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
        assert_eq!(
            tail.events[0].event.event_type,
            crate::internal::audit::AuditEventType::RemoteAuthDenied
        );
        let rendered = serde_json::to_string(&tail)?;
        assert!(!rendered.contains("synthetic-invalid-bearer"));
        for token in bearer_tokens {
            assert!(!rendered.contains(&token));
        }
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_validates_schema_before_preview_side_effects()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([ORDERS_PREVIEW])?;
        let base = json!({"account_id":"DU1234567", "symbol":"AAPL", "side":"buy", "quantity":"1",
            "order_type":"limit", "time_in_force":"day", "limit_price":"100"});
        for (field, value) in [
            ("unknown_flag", json!(true)),
            ("quantity", json!(1)),
            ("limit_price", json!(100)),
            ("time_in_force", json!("gtc")),
            ("quantity", json!("abc")),
        ] {
            let mut args = base.clone();
            args[field] = value;
            let response = stdio_request(
                &backend,
                &writer,
                &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
                "params":{"name":"ibkr_order_preview", "arguments":args}}),
            )
            .await
            .ok_or("response")?;
            assert!(
                response.get("error").is_some(),
                "accepted malformed {field}"
            );
        }
        let tail = writer.tail_verified(AuditTailRequest::new(100)).await?;
        assert_eq!(
            tail.events
                .iter()
                .filter(|record| record.event.result_status == AuditResultStatus::Completed)
                .count(),
            0
        );
        // The request still has a received and terminal audit event for every refusal.
        assert_eq!(tail.events.len(), 10);
        Ok(())
    }

    async fn parse_wire_request(raw: Vec<u8>) -> Result<ParsedHttpRequest, GatewayError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(io_error)?;
        let address = listener.local_addr().map_err(io_error)?;
        let client = async {
            let mut stream = TcpStream::connect(address).await.map_err(io_error)?;
            stream.write_all(&raw).await.map_err(io_error)?;
            stream.shutdown().await.map_err(io_error)
        };
        let server = async {
            let (mut stream, _) = listener.accept().await.map_err(io_error)?;
            read_http_request(&mut stream).await
        };
        let (sent, parsed) = tokio::join!(client, server);
        sent?;
        parsed
    }

    #[tokio::test]
    async fn http_framing_rejects_ambiguous_lengths_and_oversized_terminated_headers()
    -> Result<(), GatewayError> {
        for request in [
            "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(),
            "POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(),
            format!(
                "POST /mcp HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
                "a".repeat(MAX_HTTP_HEADER_BYTES)
            ),
            "POST /mcp HTTP/1.1 EXTRA\r\n\r\n".to_string(),
        ] {
            assert!(parse_wire_request(request.into_bytes()).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn listener_survives_slow_malformed_and_disconnected_clients()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let config = RemoteMcpConfig {
            bind_address: address.to_string(),
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url: url::Url::parse("https://issuer.example/jwks")?,
            jwks_client: crate::internal::oauth::JwksHttpClient::default(),
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let clients = async {
            // A closed peer must not terminate the listener's accept loop.
            drop(TcpStream::connect(address).await?);
            for incomplete in [
                b"POST /mcp HTTP/1.1\r\n".as_slice(),
                b"POST /mcp HTTP/1.1\r\nContent-Length: 100\r\n\r\n{}".as_slice(),
            ] {
                let mut slow = TcpStream::connect(address).await?;
                slow.write_all(incomplete).await?;
                let mut response = Vec::new();
                tokio::time::timeout(Duration::from_millis(500), slow.read_to_end(&mut response))
                    .await??;
                assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 408"));
            }
            for (request, status) in [
                ("GET /mcp HTTP/1.1\r\nAccept: text/event-stream\r\n\r\n".to_string(),405),
                ("POST /mcp HTTP/1.1\r\nMCP-Protocol-Version: 2099-01-01\r\nContent-Length: 0\r\n\r\n".to_string(),400),
                ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(), 400),
                ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: https://attacker.example\r\n\r\n".to_string(), 403),
                ("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\n\r\n[]".to_string(), 400),
                ("GET /.well-known/oauth-protected-resource HTTP/1.1\r\n\r\n".to_string(), 200),
                (format!("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nOrigin: http://localhost:{}\r\n\r\n", address.port()), 200),
            ] {
                let mut stream = TcpStream::connect(address).await?;
                stream.write_all(request.as_bytes()).await?;
                let mut response = Vec::new();
                tokio::time::timeout(Duration::from_millis(500), stream.read_to_end(&mut response)).await??;
                assert!(String::from_utf8_lossy(&response).starts_with(&format!("HTTP/1.1 {status}")), "{}", String::from_utf8_lossy(&response));
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result = serve_http_listener(&runtime, &cache, listener,
                HttpConnectionTimeouts {read:Duration::from_millis(30), write:Duration::from_millis(30)}) => {
                result?;
                Err("listener exited after client failure".into())
            }
            result = clients => result,
        }
    }

    #[tokio::test]
    async fn slow_http_reader_cannot_hold_a_response_write_forever()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let client = TcpStream::connect(listener.local_addr()?).await?;
        let (mut stream, _) = listener.accept().await?;
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            write_http_response_with_timeout(
                &mut stream,
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: vec![b'x'; 16 * 1024 * 1024],
                },
                Duration::from_millis(25),
            ),
        )
        .await?;
        assert!(result.is_err());
        drop(client);
        Ok(())
    }

    #[test]
    fn malformed_jsonrpc_envelopes_and_foreign_origins_are_rejected() {
        for body in [
            json!([]),
            json!({}),
            json!({"jsonrpc":"1.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":null,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":true,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":[]}),
        ] {
            assert!(!valid_jsonrpc_request(&body));
        }
        let config = RemoteMcpConfig::default();
        for origin in [
            "null",
            "https://attacker.example",
            "http://localhost.attacker.example",
            "http://localhost:9999",
            "http://localhost:8080/path",
        ] {
            assert!(!http_origin_allowed(
                &config,
                &BTreeMap::from([("origin".to_string(), origin.to_string())])
            ));
        }
    }

    #[tokio::test]
    async fn common_maintenance_ticks_refresh_session_and_reconcile_orders_without_sleep()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        writer
            .upsert_live_order_pending(&crate::internal::orders::LiveOrderLifecycleRecord {
                account_id: crate::internal::domain::AccountId::from_static("DU1234567"),
                broker_order_id: crate::internal::domain::BrokerOrderId::from_static("123"),
                status: crate::internal::orders::LiveOrderLifecycleStatus::Submitted,
                notional: None,
                execution_correlation: None,
                updated_at: OffsetDateTime::now_utc(),
            })
            .await?;
        let report = run_reconciliation_tick(&backend, &writer).await?;
        assert_eq!(report.scanned, 1);
        assert_eq!(report.transitions, 1);
        assert_eq!(
            writer.pending_live_orders().await?[0].last_status,
            crate::internal::orders::LiveOrderLifecycleStatus::Open
        );
        let session = run_keepalive_tick(&backend, &writer).await?;
        assert_eq!(
            session.status,
            crate::internal::domain::BrokerSessionVisibility::Usable
        );
        assert!(session.last_keepalive_at.is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(
            tail.events[0].event.event_type,
            crate::internal::audit::AuditEventType::BackendSessionChecked
        );
        assert_eq!(tail.events[0].event.user_id.as_str(), "mcp-maintenance");
        assert_eq!(
            tail.events[0].event.request_id,
            tail.events[1].event.request_id
        );
        assert_eq!(BROKER_KEEPALIVE_INTERVAL, Duration::from_secs(60));
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_stdio_read_keeps_partial_bytes_and_enforces_frame_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut reader = tokio::io::BufReader::new(reader);
        let mut buffer = Vec::new();
        writer.write_all(b"{\"jsonrpc\":").await?;
        tokio::select! {
            biased;
            result = read_bounded_stdio_frame(&mut reader, &mut buffer) => { result?; return Err("partial frame unexpectedly completed".into()); }
            _ = std::future::ready(()) => {}
        }
        assert_eq!(buffer, b"{\"jsonrpc\":");
        writer
            .write_all(b"\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await?;
        let frame = read_bounded_stdio_frame(&mut reader, &mut buffer)
            .await?
            .ok_or("frame")?;
        let request: Value = serde_json::from_slice(&frame)?;
        assert!(valid_jsonrpc_request(&request));
        assert!(buffer.is_empty());
        let mut oversized = tokio::io::BufReader::new(std::io::Cursor::new(vec![
            b'a';
            MAX_STDIO_FRAME_BYTES
                + 100
        ]));
        assert!(
            read_bounded_stdio_frame(&mut oversized, &mut buffer)
                .await
                .is_err()
        );
        assert_eq!(buffer.len(), MAX_STDIO_FRAME_BYTES + 1);
        Ok(())
    }

    #[tokio::test]
    async fn initialize_negotiates_supported_versions_and_falls_back_consistently()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        for version in SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .chain(["2099-01-01"])
        {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":version}}))
                .await.ok_or("initialize response")?;
            let expected = if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
                version
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            assert_eq!(response["result"]["protocolVersion"], expected);
        }
        let invalid = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{}}),
        )
        .await
        .ok_or("invalid response")?;
        assert_eq!(invalid["error"]["code"], -32602);
        let malformed = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"1.0", "id":1, "method":"tools/list"}),
        )
        .await
        .ok_or("malformed response")?;
        assert_eq!(malformed["error"]["code"], -32600);
        let ping = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"ping"}),
        )
        .await
        .ok_or("ping response")?;
        assert_eq!(ping["result"], json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn mcp_distinguishes_protocol_errors_from_business_and_broker_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([
            HEALTH_READ,
            crate::internal::auth::MARKETDATA_READ,
            ORDERS_PREVIEW,
            APPROVALS_CREATE,
            crate::internal::auth::PORTFOLIO_READ,
        ])?;
        for (name, arguments) in [
            ("synthetic_unknown_tool", json!({})),
            (
                "ibkr_order_preview",
                json!({"account_id":"DU1234567", "quantity":2}),
            ),
        ] {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
            assert_eq!(response["error"]["code"], -32602, "{name}");
            assert!(response.get("result").is_none());
        }
        for (name, arguments, code) in [
            (
                "ibkr_contract_resolve",
                json!({"symbol":"AMBIG"}),
                "InputAmbiguousContract",
            ),
            (
                "ibkr_approvals_create",
                json!({"account_id":"DU1234567", "preview_id":OrderPreviewId::new().as_uuid().to_string()}),
                "PaperApprovalRequired",
            ),
        ] {
            let response = stdio_request(&backend, &writer, &scopes,
                &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}})).await.ok_or("response")?;
            assert!(response.get("error").is_none(), "{response}");
            assert_eq!(response["result"]["isError"], true);
            assert!(
                response["result"]["content"][0]["text"]
                    .as_str()
                    .ok_or("text")?
                    .contains(code)
            );
        }
        let unavailable = FakeBackend::new(FakeFixtureStore::new(
            "/home/synthetic-broker-error-private-path",
        ));
        let response = stdio_request(&unavailable, &writer, &scopes,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"ibkr_account_summary", "arguments":{"account_id":"DU1234567"}}})).await.ok_or("response")?;
        assert_eq!(response["result"]["isError"], true);
        assert!(response.get("error").is_none());
        assert!(!serde_json::to_string(&response)?.contains("synthetic-broker-error-private-path"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_list_only_advertises_locally_enabled_scopes() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list"
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not produce a response",
                false,
                None,
            ));
        };

        let Some(tools) = response["result"]["tools"].as_array() else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not return an array",
                false,
                None,
            ));
        };
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();

        assert!(names.contains(&"ibkr_health"));
        assert!(!names.contains(&"ibkr_accounts_list"));
        assert!(!names.contains(&"ibkr_order_preview"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_list_advertises_preview_when_scope_is_enabled() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_preview([HEALTH_READ, ORDERS_PREVIEW])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/list"
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not produce a response",
                false,
                None,
            ));
        };

        let Some(tools) = response["result"]["tools"].as_array() else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/list did not return an array",
                false,
                None,
            ));
        };
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();

        assert!(names.contains(&"ibkr_health"));
        assert!(names.contains(&"ibkr_order_preview"));
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_routes_order_preview_and_paper_submit() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([
            HEALTH_READ,
            ORDERS_PREVIEW,
            APPROVALS_CREATE,
            ORDERS_PAPER_SUBMIT,
        ])?;
        let Some(preview_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_order_preview",
                    "arguments": {
                        "account_id": "DU1234567",
                        "symbol": "AAPL",
                        "side": "buy",
                        "quantity": "1",
                        "order_type": "limit",
                        "limit_price": "100",
                        "time_in_force": "day"
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a preview response",
                false,
                None,
            ));
        };
        let preview_payload = mcp_text_payload(&preview_response)?;
        let Some(preview_id) = preview_payload["preview_id"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "preview response did not include preview_id",
                false,
                None,
            ));
        };
        let _preview_id = OrderPreviewId::parse(preview_id)?;

        let Some(approval_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_approvals_create",
                    "arguments": {
                        "account_id": "DU1234567",
                        "preview_id": preview_id,
                        "ttl_seconds": 300
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce an approval response",
                false,
                None,
            ));
        };
        let approval_payload = mcp_text_payload(&approval_response)?;
        let Some(approval_id) = approval_payload["approval_id"].as_str() else {
            return Err(GatewayError::new(
                ErrorCode::OutputUnsafe,
                "approval response did not include approval_id",
                false,
                None,
            ));
        };

        let Some(submit_response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_paper_order_submit",
                    "arguments": {
                        "account_id": "DU1234567",
                        "approval_id": approval_id,
                        "idempotency_key": "mcp-paper-submit-key"
                    }
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a paper submit response",
                false,
                None,
            ));
        };
        let submit_payload = mcp_text_payload(&submit_response)?;
        assert_eq!(submit_payload["broker_order_id"], "paper-order-local");
        Ok(())
    }

    #[tokio::test]
    async fn approvals_create_requires_existing_preview() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::local_with_paper([APPROVALS_CREATE])?;
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_approvals_create",
                    "arguments": {
                        "account_id": "DU1234567",
                        "preview_id": OrderPreviewId::new().as_uuid().to_string(),
                        "ttl_seconds": 300
                    }
                }
            }),
        )
        .await
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce an approval refusal response",
                false,
                None,
            )
        })?;

        assert_eq!(response["result"]["isError"], true);
        let message = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("PaperApprovalRequired"));
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        assert_eq!(
            tail.events[0].event.error_code,
            Some(ErrorCode::PaperApprovalRequired)
        );
        Ok(())
    }

    #[tokio::test]
    async fn tools_call_denies_missing_scope_before_backend_and_audits() -> Result<(), GatewayError>
    {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let Some(response) = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ibkr_accounts_list",
                    "arguments": {}
                }
            }),
        )
        .await
        else {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "tools/call did not produce a response",
                false,
                None,
            ));
        };

        assert!(response.get("error").is_some());
        let tail = writer.tail_verified(AuditTailRequest::new(10)).await?;
        assert_eq!(tail.events.len(), 2);
        let event = &tail.events[0].event;
        assert_eq!(event.tool_name.as_deref(), Some("ibkr_accounts_list"));
        assert_eq!(event.scopes, vec![ACCOUNTS_READ.to_string()]);
        assert_eq!(event.error_code, Some(ErrorCode::AuthMissingScope));
        assert_eq!(
            event.event_type,
            crate::internal::audit::AuditEventType::ToolDeniedScope
        );
        Ok(())
    }

    #[tokio::test]
    async fn initialized_notification_has_no_stdio_response() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let scopes = ScopeSet::read_only([HEALTH_READ])?;
        let response = stdio_request(
            &backend,
            &writer,
            &scopes,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
        )
        .await;

        assert!(response.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn http_transport_applies_rate_limit_before_routing() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let jwks_url =
            url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "test JWKS URL did not parse",
                    false,
                    None,
                )
            })?;
        let config = RemoteMcpConfig {
            jwks_url: Some(jwks_url.clone()),
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::default(),
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let headers = std::collections::BTreeMap::from([(
            "x-forwarded-for".to_string(),
            "203.0.113.10".to_string(),
        )]);

        for _ in 0..120 {
            let response = handle_http_request(
                &runtime,
                &jwks_cache,
                ParsedHttpRequest {
                    method: "POST".to_string(),
                    path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                    headers: headers.clone(),
                    body: b"not-json".to_vec(),
                },
            )
            .await;
            assert_eq!(response.status, 400);
        }

        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers,
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 429);
        Ok(())
    }

    #[tokio::test]
    async fn http_transport_uses_configured_rate_limit() -> Result<(), GatewayError> {
        let writer = test_writer().await?;
        let backend = fake_backend();
        let live_writer = LocalCandidateLiveWriter;
        let live_config = LiveTradingConfig::default();
        let jwks_url =
            url::Url::parse("https://auth.example.com/.well-known/jwks.json").map_err(|_| {
                GatewayError::new(
                    ErrorCode::ConfigInvalid,
                    "test JWKS URL did not parse",
                    false,
                    None,
                )
            })?;
        let config = RemoteMcpConfig {
            jwks_url: Some(jwks_url.clone()),
            rate_limit_max_requests: 2,
            rate_limit_window_seconds: 60,
            ..RemoteMcpConfig::default()
        };
        let runtime = HttpServeRuntime {
            backend: &backend,
            audit_writer: &writer,
            live_config: &live_config,
            live_writer: &live_writer,
            live_limit_policy: None,
            paper_writer: &crate::internal::orders::LocalCandidatePaperWriter,
            paper_trading_config: &crate::internal::config::PaperTradingConfig {
                enabled: true,
                allowed_accounts: vec![crate::internal::domain::AccountId::from_static(
                    "DU1234567",
                )],
            },
            simulate_paper_groups: true,
            config: &config,
            jwks_url,
            jwks_client: crate::internal::oauth::JwksHttpClient::default(),
            rate_limiter: crate::internal::mcp::http_server::HttpMcpRateLimiter::from_config(
                &config,
            ),
        };
        let jwks_cache = tokio::sync::Mutex::new(crate::internal::oauth::JwksCache::default());
        let headers = std::collections::BTreeMap::from([(
            "x-forwarded-for".to_string(),
            "203.0.113.20".to_string(),
        )]);

        for _ in 0..2 {
            let response = handle_http_request(
                &runtime,
                &jwks_cache,
                ParsedHttpRequest {
                    method: "POST".to_string(),
                    path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                    headers: headers.clone(),
                    body: b"not-json".to_vec(),
                },
            )
            .await;
            assert_eq!(response.status, 400);
        }

        let response = handle_http_request(
            &runtime,
            &jwks_cache,
            ParsedHttpRequest {
                method: "POST".to_string(),
                path: crate::internal::mcp::http_server::MCP_HTTP_PATH.to_string(),
                headers,
                body: b"not-json".to_vec(),
            },
        )
        .await;
        assert_eq!(response.status, 429);
        Ok(())
    }

    #[test]
    fn http_connection_limit_rejects_when_active_count_reaches_configured_cap() {
        let config = RemoteMcpConfig {
            max_connections: 2,
            ..RemoteMcpConfig::default()
        };

        assert!(!http_connection_limit_reached(&config, 1));
        assert!(http_connection_limit_reached(&config, 2));

        let response = http_connection_limit_response(&config);
        assert_eq!(response.status, 503);
        let body: serde_json::Value =
            serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        assert_eq!(
            body.get("error").and_then(serde_json::Value::as_str),
            Some("connection_limit_reached")
        );
        assert_eq!(
            body.get("max_connections")
                .and_then(serde_json::Value::as_u64),
            Some(2)
        );
    }

    #[tokio::test]
    async fn http_connection_poller_does_not_wait_for_earlier_pending_connection()
    -> Result<(), GatewayError> {
        let mut connections: Vec<HttpConnectionFuture<'_>> = vec![
            Box::pin(async { std::future::pending::<Result<(), GatewayError>>().await }),
            Box::pin(async { Ok(()) }),
        ];

        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            poll_one_http_connection(&mut connections),
        )
        .await
        .map_err(|_| {
            GatewayError::new(
                ErrorCode::BrokerBackendUnavailable,
                "HTTP connection poller waited on a pending connection",
                true,
                None,
            )
        })??;

        assert_eq!(connections.len(), 1);
        Ok(())
    }
}
