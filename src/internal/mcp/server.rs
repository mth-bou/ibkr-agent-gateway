//! MCP server entrypoints.

use super::registry::{local_tool_schemas, transport_tool_schemas};
use crate::internal::auth::ScopeSet;
use crate::internal::config::RemoteMcpConfig;

/// Supported MCP transports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpTransport {
    /// Local stdio transport.
    Stdio,
    /// Remote Streamable HTTP transport.
    Http,
}

/// Describes the registered local catalog without assuming any client scopes.
#[must_use]
pub fn serve_stdio_description() -> String {
    format!(
        "local mcp stdio supports {} tools before scope filtering",
        local_tool_schemas().len()
    )
}

pub(crate) struct DiscoverySummary {
    pub status: String,
    pub tools: Vec<String>,
}

fn visible_names(
    scopes: &ScopeSet,
    enable_paper_simulation: bool,
    simulate_paper_groups: bool,
) -> Vec<String> {
    transport_tool_schemas(scopes, enable_paper_simulation, simulate_paper_groups)
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

pub(crate) fn stdio_summary(
    scopes: &ScopeSet,
    enable_paper_simulation: bool,
    simulate_paper_groups: bool,
) -> DiscoverySummary {
    let tools = visible_names(scopes, enable_paper_simulation, simulate_paper_groups);
    DiscoverySummary {
        status: format!(
            "local mcp stdio ready with {} scope-filtered tools",
            tools.len()
        ),
        tools,
    }
}

/// Describes the remote MCP HTTP server.
pub fn serve_http_description(
    config: &RemoteMcpConfig,
) -> Result<String, crate::internal::domain::GatewayError> {
    Ok(http_summary(config, true)?.status)
}

pub(crate) fn http_summary(
    config: &RemoteMcpConfig,
    simulate_paper_groups: bool,
) -> Result<DiscoverySummary, crate::internal::domain::GatewayError> {
    crate::internal::config::validate_remote_mcp_config(config, config.enabled)?;
    let scopes = ScopeSet::local_with_live(config.allowed_scopes.iter().cloned())?;
    let tools = visible_names(&scopes, false, simulate_paper_groups);
    Ok(DiscoverySummary {
        status: format!(
            "remote mcp http ready on {} with up to {} tools depending on OAuth scopes",
            config.bind_address,
            tools.len()
        ),
        tools,
    })
}
