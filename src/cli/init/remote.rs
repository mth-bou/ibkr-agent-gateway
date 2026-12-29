//! Prepare an OAuth-protected HTTP endpoint without opening a socket.
use super::{Client, Profile, invalid, read_answer, utf8, write_key, write_private};
use crate::internal::{config::validation::is_https_endpoint, domain::GatewayError};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::Path,
};
use url::Url;

#[derive(Debug, Default, Args)]
pub(super) struct RemoteOptions {
    /// Public HTTPS /mcp endpoint for --client remote.
    #[arg(long)]
    remote_url: Option<String>,
    /// Trusted OAuth issuer for --client remote.
    #[arg(long)]
    issuer: Option<String>,
    /// Trusted HTTPS signing-key endpoint for --client remote.
    #[arg(long)]
    jwks_url: Option<String>,
}

impl RemoteOptions {
    pub(super) fn interactive(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> Result<(), GatewayError> {
        for (setting, prompt) in [
            (&mut self.remote_url, "Public HTTPS MCP URL ending in /mcp"),
            (&mut self.issuer, "Trusted HTTPS OAuth issuer"),
            (&mut self.jwks_url, "Trusted HTTPS JWKS URL"),
        ] {
            if setting.is_none() {
                *setting = Some(read_answer(input, output, prompt)?);
            }
        }
        Ok(())
    }

    pub(super) fn configure(
        &self,
        config: &mut Value,
        directory: &Path,
        client: Client,
        profile: Profile,
    ) -> Result<(), GatewayError> {
        if client != Client::Remote {
            if self.remote_url.is_some() || self.issuer.is_some() || self.jwks_url.is_some() {
                return Err(invalid("OAuth settings require --client remote"));
            }
            return Ok(());
        }
        if !matches!(profile, Profile::ReadOnly | Profile::Research) {
            return Err(invalid(
                "Remote setup supports --profile read-only or research",
            ));
        }
        let resource = endpoint(
            self.remote_url.as_deref(),
            "Provide a public HTTPS --remote-url ending in /mcp",
        )?;
        if !resource.path().ends_with("/mcp") {
            return Err(invalid("The public --remote-url must end in /mcp"));
        }
        let issuer = endpoint(self.issuer.as_deref(), "Provide the trusted HTTPS --issuer")?;
        let jwks = endpoint(
            self.jwks_url.as_deref(),
            "Provide the trusted HTTPS --jwks-url",
        )?;
        config["safety"] = json!({"remote_mcp_enabled":true});
        config["remote_mcp"] = json!({
            "enabled":true, "bind_address":"127.0.0.1:8080",
            "resource":resource.as_str(), "audiences":[resource.as_str()],
            "issuer":issuer.as_str(), "jwks_url":jwks.as_str(),
            "allowed_scopes":profile.scopes(false, false)?.as_set(),
            "token_id_hmac_secret_file":utf8(&directory.join("token.key"))?,
        });
        Ok(())
    }
}

fn endpoint(input: Option<&str>, message: &'static str) -> Result<Url, GatewayError> {
    input
        .and_then(|value| Url::parse(value).ok())
        .filter(is_https_endpoint)
        .ok_or_else(|| invalid(message))
}

pub(super) fn write_clients(
    directory: &Path,
    remote: &Value,
) -> Result<Vec<&'static str>, GatewayError> {
    write_key(&directory.join("token.key"))?;
    let cursor = json!({"mcpServers":{"ibkr-agent-gateway-remote":{
        "url": remote["resource"],
        "auth":{"CLIENT_ID":"${env:IBKR_MCP_OAUTH_CLIENT_ID}", "scopes":remote["allowed_scopes"]}
    }}});
    let generic =
        json!({"url":remote["resource"], "transport":"http", "scopes":remote["allowed_scopes"]});
    let mut files = Vec::new();
    for (name, entry) in [
        ("cursor-remote-oauth.json", cursor),
        ("remote.json", generic),
    ] {
        write_private(&directory.join(name), format!("{entry:#}\n").as_bytes())?;
        files.push(name);
    }
    Ok(files)
}
