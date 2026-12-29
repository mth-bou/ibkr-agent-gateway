//! Create a private, standalone gateway configuration and client fragments.
mod clients;
mod remote;

use super::profile::{CONFIG_FILE, Profile, default_directory};
use crate::internal::{
    audit::AuditHmacKey,
    cpapi::{ClientPortalClient, orders_write::is_paper_account},
    domain::{AccountId, BrokerBackendKind, ErrorCode, GatewayError},
    encoding::bytes_to_lower_hex,
    private_fs,
};
use clap::{Args, ValueEnum};
use clients::Client;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum Backend {
    /// Use embedded sample data without connecting to a broker.
    #[default]
    Fake,
    /// Connect to an operator-managed Client Portal Gateway.
    ClientPortal,
}

impl Backend {
    fn kind(self) -> BrokerBackendKind {
        match self {
            Self::Fake => BrokerBackendKind::Fake,
            Self::ClientPortal => BrokerBackendKind::ClientPortalGateway,
        }
    }
}

#[derive(Debug, Default, Args)]
pub struct InitOptions {
    /// New private directory (default ~/.ibkr-agent). Existing directories are never replaced.
    #[arg(long, alias = "output-dir")]
    directory: Option<PathBuf>,
    /// Permission preset. Live configuration is generated with writes disabled.
    #[arg(long, value_enum)]
    profile: Option<Profile>,
    /// Default to offline fixtures.
    #[arg(long, value_enum)]
    backend: Option<Backend>,
    /// Client configuration fragment to generate. Defaults to all local formats.
    #[arg(long, value_enum)]
    client: Option<Client>,
    /// Client Portal API URL. Defaults to https://localhost:5000/v1/api/.
    #[arg(long)]
    base_url: Option<String>,
    /// Trusted PEM bundle for a local HTTPS Client Portal Gateway.
    #[arg(long)]
    ca_file: Option<PathBuf>,
    /// Explicit DU account allowlist for the Client Portal paper profile.
    #[arg(long)]
    paper_account: Option<String>,
    #[command(flatten)]
    remote: remote::RemoteOptions,
    /// Use defaults for omitted values even on an interactive terminal.
    #[arg(long)]
    non_interactive: bool,
}

fn invalid(message: &'static str) -> GatewayError {
    GatewayError::new(
        ErrorCode::ConfigInvalid,
        message,
        false,
        Some("Check ibkr-agent init --help".into()),
    )
}

fn utf8(path: &Path) -> Result<&str, GatewayError> {
    path.to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| invalid("Use a UTF-8 path without control characters"))
}

fn read_answer(
    input: &mut impl BufRead,
    output: &mut impl Write,
    label: &str,
) -> Result<String, GatewayError> {
    let io_error = |_| invalid("Unable to read interactive settings");
    write!(output, "{label} ").map_err(io_error)?;
    output.flush().map_err(io_error)?;
    let mut answer = String::new();
    if input.read_line(&mut answer).map_err(io_error)? == 0 {
        return Err(invalid("Setup cancelled before completion"));
    }
    Ok(answer.trim().to_owned())
}

fn prompt<T: ValueEnum + Default>(
    input: &mut impl BufRead,
    output: &mut impl Write,
    label: &str,
) -> Result<T, GatewayError> {
    let choices: Vec<_> = T::value_variants()
        .iter()
        .filter_map(T::to_possible_value)
        .collect();
    let display = choices
        .iter()
        .enumerate()
        .map(|(index, item)| format!("{} {}", index + 1, item.get_name()))
        .collect::<Vec<_>>()
        .join(", ");
    let answer = read_answer(input, output, &format!("{label} ({display}) [1]"))?;
    if answer.is_empty() {
        return Ok(T::default());
    }
    if let Some(selected) = answer
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| T::value_variants().get(i))
    {
        return Ok(selected.clone());
    }
    T::from_str(&answer, true).map_err(|_| invalid("Choose one of the listed options"))
}

impl InitOptions {
    fn interactive(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> Result<(), GatewayError> {
        if self.backend.is_none() {
            self.backend = Some(prompt(
                input,
                output,
                "Broker — fake uses offline sample data",
            )?);
        }
        if self.profile.is_none() {
            self.profile = Some(prompt(input, output, "Access — live starts disabled")?);
        }
        if self.client.is_none() {
            self.client = Some(prompt(input, output, "Client")?);
        }
        if self.client == Some(Client::Remote) {
            self.remote.interactive(input, output)?;
        }
        if self.backend == Some(Backend::ClientPortal) {
            if self.ca_file.is_none() {
                let ca = read_answer(
                    input,
                    output,
                    "Local CA file in PEM format [use existing trust settings]",
                )?;
                if !ca.is_empty() {
                    self.ca_file = Some(ca.into());
                }
            }
            if self.profile == Some(Profile::Paper) && self.paper_account.is_none() {
                self.paper_account = Some(read_answer(
                    input,
                    output,
                    "DU account to allow for broker paper orders",
                )?);
            }
        }
        Ok(())
    }

    fn broker(&self, backend: Backend) -> Result<Value, GatewayError> {
        if backend == Backend::Fake {
            if self.ca_file.is_some() || self.base_url.is_some() {
                return Err(invalid(
                    "--base-url and --ca-file require --backend client-portal",
                ));
            }
            return Ok(json!({"backend":backend.kind()}));
        }
        let url = Url::parse(
            self.base_url
                .as_deref()
                .unwrap_or("https://localhost:5000/v1/api/"),
        )
        .map_err(|_| invalid("Invalid Client Portal API URL"))?;
        let ca_file = self
            .ca_file
            .as_ref()
            .map(std::path::absolute)
            .transpose()
            .map_err(|_| invalid("Cannot resolve the private CA file"))?;
        // Build, but do not contact, the broker client before creating any files.
        ClientPortalClient::with_local_ca_file(url.clone(), true, ca_file.as_deref())?;
        let mut broker = json!({"backend":backend.kind(), "base_url":url.as_str()});
        if let Some(path) = ca_file {
            broker["local_ca_file"] = json!(utf8(&path)?);
        }
        Ok(broker)
    }

    fn configuration(
        &self,
        directory: &Path,
        profile: Profile,
        backend: Backend,
    ) -> Result<Value, GatewayError> {
        if self.paper_account.is_some()
            && (backend != Backend::ClientPortal || profile != Profile::Paper)
        {
            return Err(invalid(
                "--paper-account requires --profile paper --backend client-portal",
            ));
        }
        let mut config = json!({
            "broker":self.broker(backend)?,
            "auth":{"profile":profile},
            "audit":{
                "sqlite_path":utf8(&directory.join("audit.sqlite3"))?,
                "hmac_secret_file":utf8(&directory.join("audit.key"))?,
            },
        });
        if profile == Profile::Paper {
            let account = match backend {
                Backend::Fake => "DU1234567",
                Backend::ClientPortal => self.paper_account.as_deref()
                    .filter(|value| AccountId::new(*value).as_ref().is_some_and(is_paper_account))
                    .ok_or_else(|| invalid("Client Portal paper mode requires --paper-account with a DU identifier"))?,
            };
            config["paper_trading"] = json!({"enabled":true, "allowed_accounts":[account]});
        }
        if profile == Profile::Live {
            if backend == Backend::Fake {
                return Err(invalid(
                    "Use --backend client-portal for live preparation or --profile paper for simulation",
                ));
            }
            config["safety"] = json!({"live_trading_enabled":false});
            config["live_trading"] = json!({"enabled":false,"allowed_accounts":[], "paper_to_live_checklist_acknowledged":false});
        }
        Ok(config)
    }
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), GatewayError> {
    private_fs::create_file(path)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .map_err(|_| {
            invalid(
                "Cannot create a private setup file. Check directory access and available space",
            )
        })
}

fn write_key(path: &Path) -> Result<(), GatewayError> {
    let material = Zeroizing::new(bytes_to_lower_hex(AuditHmacKey::ephemeral()?.as_bytes()));
    write_private(path, material.as_bytes())
}

pub(super) fn run(mut options: InitOptions, json: bool) -> Result<(), GatewayError> {
    if !options.non_interactive && !json && io::stdin().is_terminal() {
        options.interactive(&mut io::stdin().lock(), &mut io::stderr().lock())?;
    }
    let directory = match &options.directory {
        Some(dir) => {
            std::path::absolute(dir).map_err(|_| invalid("Cannot resolve setup directory"))?
        }
        None => default_directory()?,
    };
    if utf8(&directory)?.contains(['?', '#', '%']) {
        return Err(invalid("Choose a directory without SQLite URL delimiters"));
    }
    let profile = options.profile.unwrap_or_default();
    let backend = options.backend.unwrap_or_default();
    let mut config = options.configuration(&directory, profile, backend)?;
    let client = options.client.unwrap_or_default();
    options
        .remote
        .configure(&mut config, &directory, client, profile)?;
    private_fs::create_dir(&directory).map_err(|_| GatewayError::new(
        ErrorCode::ConfigInvalid, "Cannot create a new profile directory", false,
        Some("Choose an unused --directory under a writable parent. Existing profiles are never overwritten".into())
    ))?;
    write_private(&directory.join(".gitignore"), b"*\n")?;
    write_key(&directory.join("audit.key"))?;
    let (files, instructions) = if client == Client::Remote {
        (
            remote::write_clients(&directory, &config["remote_mcp"])?,
            "Keep both key files private. Configure HTTPS and OAuth before serving with --transport http --enable-remote-mcp.",
        )
    } else {
        (
            clients::write_clients(&directory, client, profile.stdio_mode(backend.kind()))?,
            "Merge the chosen client entry into your settings and restart the client. Keep audit.key private.",
        )
    };
    // Publish the entry point last, once the key and client fragments are durable.
    write_private(
        &directory.join(CONFIG_FILE),
        format!("{config:#}\n").as_bytes(),
    )?;
    let mode = if backend == Backend::Fake {
        "offline demo"
    } else {
        "Client Portal"
    };
    let next = if options.directory.is_some() {
        "ibkr-agent --config <directory>/gateway.json doctor"
    } else {
        "ibkr-agent doctor"
    };
    let access = match (profile, backend) {
        (Profile::ReadOnly, _) => "Portfolio reads only. No order submission.",
        (Profile::Research, _) => "Research and order previews. No order submission.",
        (Profile::Paper, Backend::Fake) => {
            "Offline paper simulation enabled. No broker connection."
        }
        (Profile::Paper, Backend::ClientPortal) => "Broker paper orders require explicit approval.",
        (Profile::Live, _) => {
            "Live trading remains disabled. Review the live runbook before enabling it."
        }
    };
    let summary = format!(
        "Created {mode} profile in the {} directory.\n{access}\nClient files: {}\nNext: {next}\n{instructions}",
        if options.directory.is_some() {
            "selected"
        } else {
            "~/.ibkr-agent"
        },
        files.join(", ")
    );
    super::output::print_output(
        json,
        &summary,
        &json!({
            "mode":mode, "profile":profile, "config":CONFIG_FILE, "client_files":files, "next":next, "live_enabled":false,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_answers_choose_the_offline_read_only_profile() -> Result<(), GatewayError> {
        let mut options = InitOptions::default();
        options.interactive(&mut &b"\n\n\n"[..], &mut io::sink())?;
        assert_eq!(options.profile, Some(Profile::ReadOnly));
        assert_eq!(options.backend, Some(Backend::Fake));
        assert_eq!(options.client, Some(Client::All));
        Ok(())
    }

    #[test]
    fn explicit_choices_skip_prompts_and_paper_requires_an_account() -> Result<(), GatewayError> {
        let mut options = InitOptions {
            client: Some(Client::Cursor),
            ..Default::default()
        };
        options.interactive(&mut &b"2\npaper\nca.pem\nDU1234567\n"[..], &mut io::sink())?;
        assert_eq!(options.backend, Some(Backend::ClientPortal));
        assert_eq!(options.client, Some(Client::Cursor));
        assert_eq!(options.profile, Some(Profile::Paper));
        assert_eq!(options.paper_account.as_deref(), Some("DU1234567"));
        assert_eq!(options.ca_file.as_deref(), Some(Path::new("ca.pem")));
        let mut prompts = Vec::new();
        options.interactive(&mut io::empty(), &mut prompts)?;
        assert!(prompts.is_empty());
        Ok(())
    }

    #[test]
    fn remote_setup_only_prompts_for_missing_urls() -> Result<(), GatewayError> {
        let mut options = InitOptions::default();
        options.interactive(
            &mut &b"fake\nresearch\nremote\nhttps://host/mcp\nhttps://issuer/\nhttps://issuer/keys\n"[..],
            &mut io::sink(),
        )?;
        let mut config = json!({});
        options.remote.configure(
            &mut config,
            Path::new("."),
            Client::Remote,
            Profile::Research,
        )?;
        assert_eq!(config["remote_mcp"]["issuer"], "https://issuer/");
        options.interactive(&mut io::empty(), &mut io::sink())?;
        for mut answers in [
            &b"fake\nresearch\nremote\n"[..],
            &b"fake\nresearch\nremote\nhttps://host/mcp\n"[..],
            &b"fake\nresearch\nremote\nhttps://host/mcp\nhttps://issuer/\n"[..],
        ] {
            assert!(
                InitOptions::default()
                    .interactive(&mut answers, &mut io::sink())
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn interactive_paper_profile_accepts_default_trust_but_requires_account_input()
    -> Result<(), GatewayError> {
        let mut options = InitOptions::default();
        options.interactive(
            &mut &b"client-portal\npaper\ncursor\n\nDU1234567\n"[..],
            &mut io::sink(),
        )?;
        assert!(options.ca_file.is_none());
        assert_eq!(options.paper_account.as_deref(), Some("DU1234567"));
        for mut answers in [
            &b"client-portal\npaper\ncursor\n"[..],
            &b"client-portal\npaper\ncursor\n\n"[..],
            &b"\xff\n"[..],
        ] {
            assert!(
                InitOptions::default()
                    .interactive(&mut answers, &mut io::sink())
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn setup_rejects_sqlite_url_delimiters_and_preserves_existing_private_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        for name in ["profile?mode=ro", "profile#fragment", "profile%3f"] {
            let options = InitOptions {
                directory: Some(dir.join(name)),
                ..Default::default()
            };
            let error = run(options, true).err().ok_or("invalid path accepted")?;
            assert!(error.message.contains("SQLite"));
        }
        std::fs::create_dir(&dir)?;
        let key = dir.join("secret");
        write_private(&key, b"original")?;
        assert!(write_private(&key, b"replacement").is_err());
        assert_eq!(std::fs::read(&key)?, b"original");
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn cancellation_and_invalid_answers_abort_setup() {
        for mut answer in ["", "0\n", "unknown\n", "fake\nresearch\n"].map(str::as_bytes) {
            assert!(
                InitOptions::default()
                    .interactive(&mut answer, &mut io::sink())
                    .is_err()
            );
        }
    }
}
