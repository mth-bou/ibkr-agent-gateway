//! Emit standalone client fragments. Never edit a user's existing client settings.
use super::{Backend, Profile, invalid, write_private};
use crate::internal::domain::GatewayError;
use clap::ValueEnum;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Client {
    /// Generate all local client formats.
    #[default]
    All,
    ClaudeDesktop,
    Cursor,
    Continue,
    #[value(name = "vscode", alias = "vs-code")]
    VsCode,
    Codex,
    Generic,
    /// Prepare an HTTPS/OAuth endpoint with restricted read or research scopes.
    Remote,
}

pub(super) fn write_clients(
    directory: &Path,
    selected: Client,
    profile: Profile,
    backend: Backend,
) -> Result<Vec<&'static str>, GatewayError> {
    let executable =
        std::env::current_exe().map_err(|_| invalid("Cannot locate the gateway executable"))?;
    let config = directory.join(super::CONFIG_FILE);
    let mut args = vec![
        "--config",
        super::utf8(&config)?,
        "mcp",
        "serve",
        "--transport",
        "stdio",
    ];
    match (profile, backend) {
        (Profile::Paper, Backend::Fake) => args.push("--enable-paper-simulation"),
        (Profile::Paper, Backend::ClientPortal) => args.extend(["--paper-broker", "client-portal"]),
        // Enabling live configuration alone must never produce simulated broker receipts.
        (Profile::Live, _) => args.extend(["--live-broker", "refusing"]),
        (Profile::ReadOnly | Profile::Research, _) => {}
    }
    let entry = json!({"command":super::utf8(&executable)?, "args":args});
    let mut files = Vec::new();
    for &client in Client::value_variants() {
        if matches!(client, Client::All | Client::Remote)
            || (selected != Client::All && selected != client)
        {
            continue;
        }
        let (file, contents) = fragment(client, &entry)?;
        write_private(&directory.join(file), contents.as_bytes())?;
        files.push(file);
    }
    Ok(files)
}

fn fragment(client: Client, entry: &Value) -> Result<(&'static str, String), GatewayError> {
    let mut stdio = entry.clone();
    stdio["type"] = json!("stdio");
    let (file, settings) = match client {
        Client::ClaudeDesktop => (
            "claude-desktop.json",
            json!({"mcpServers":{"ibkr-agent-gateway":entry}}),
        ),
        Client::Cursor => (
            "cursor.json",
            json!({"mcpServers":{"ibkr-agent-gateway":stdio}}),
        ),
        Client::Continue => (
            "continue.json",
            json!({"mcpServers":{"ibkr-agent-gateway":stdio}}),
        ),
        Client::VsCode => (
            "vscode.json",
            json!({"servers":{"ibkr-agent-gateway":stdio}}),
        ),
        Client::Generic => {
            let mut profile = entry.clone();
            profile["name"] = json!("ibkr-agent-gateway");
            profile["transport"] = json!("stdio");
            ("generic.json", profile)
        }
        Client::Codex => {
            // JSON-encoded strings and string arrays are valid TOML basic strings/arrays.
            return Ok((
                "codex.toml",
                format!(
                    "[mcp_servers.ibkr-agent-gateway]\ncommand = {}\nargs = {}\n",
                    entry["command"], entry["args"]
                ),
            ));
        }
        Client::All | Client::Remote => {
            return Err(invalid("Select an individual local client format"));
        }
    };
    Ok((file, format!("{settings:#}\n")))
}
