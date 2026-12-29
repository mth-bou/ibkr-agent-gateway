//! Verify the generated local client configurations with an isolated home.

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const BINARY: &str = env!("CARGO_BIN_EXE_ibkr-agent");

#[path = "common/cli_home.rs"]
mod cli_home;
use cli_home::Home;

impl Home {
    fn directory(&self) -> PathBuf {
        self.0.join(".ibkr-agent")
    }

    fn run(&self, args: &[&str], success: bool) -> TestResult<Value> {
        let output = self.command(BINARY).args(args).arg("--json").output()?;
        assert_eq!(output.status.success(), success, "{args:?}");
        if success {
            assert!(output.stderr.is_empty());
            Ok(serde_json::from_slice(&output.stdout)?)
        } else {
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr)?;
            assert_eq!(error["code"], "CONFIG_INVALID");
            Ok(error)
        }
    }

    fn describe(&self, entry: &Value, directory: &Path) -> TestResult<Vec<String>> {
        let executable = entry["command"].as_str().ok_or("missing executable")?;
        assert_eq!(fs::canonicalize(executable)?, fs::canonicalize(BINARY)?);
        let args: Vec<String> = serde_json::from_value(entry["args"].clone())?;
        assert_eq!(args[0], "--config");
        assert!(Path::new(&args[1]).is_absolute());
        assert_eq!(
            fs::canonicalize(&args[1])?,
            fs::canonicalize(directory.join("gateway.json"))?
        );
        assert_eq!(&args[2..6], ["mcp", "serve", "--transport", "stdio"]);
        let output = self
            .command(executable)
            .args(args)
            .args(["--describe", "--json"])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        Ok(serde_json::from_value(report["tools"].clone())?)
    }
}

fn read_json(path: &Path) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[test]
fn demo_state_is_private_per_home_and_never_opens_the_legacy_shared_database() -> TestResult {
    let alice = Home::new()?;
    let bob = Home::new()?;
    let legacy = alice.0.join("ibkr-agent-gateway-cli.sqlite3");
    fs::write(&legacy, b"untrusted legacy data")?;
    alice.run(&["health"], true)?;
    let events = alice.run(&["audit", "tail"], true)?;
    assert_eq!(events["events"][0]["event"]["tool_name"], "ibkr_health");
    let mut command = bob.command(BINARY);
    for key in ["TMPDIR", "TMP", "TEMP"] {
        command.env(key, &alice.0);
    }
    let output = command.args(["audit", "tail", "--json"]).output()?;
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout)?["events"],
        json!([])
    );
    assert_eq!(fs::read(&legacy)?, b"untrusted legacy data");
    for home in [&alice, &bob] {
        let directory = home.0.join(".ibkr-agent-demo");
        let database = directory.join("audit.sqlite3");
        assert!(database.is_file());
        assert!(!home.directory().exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&directory)?.permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(fs::metadata(&database)?.permissions().mode() & 0o777, 0o600);
        }
    }
    alice.run(&["init", "--non-interactive"], true)?;
    alice.run(&["doctor"], true)?;
    assert!(alice.directory().join("audit.sqlite3").is_file());
    Ok(())
}

#[test]
fn unsafe_demo_directory_cannot_redirect_explicit_config_or_block_init() -> TestResult {
    let home = Home::new()?;
    let directory = home.0.join(".ibkr-agent-demo");
    fs::write(&directory, b"not a directory")?;
    home.run(&["health"], false)?;
    home.run(&["init", "--non-interactive"], true)?;
    home.run(&["--config", ".ibkr-agent/gateway.json", "health"], true)?;
    assert_eq!(fs::read(&directory)?, b"not a directory");
    let output = home
        .command(BINARY)
        .env("HOME", &directory)
        .env("USERPROFILE", &directory)
        .args(["health", "--json"])
        .output()?;
    assert_eq!(output.status.code(), Some(7));
    Ok(())
}

#[cfg(unix)]
#[test]
fn demo_refuses_links_and_group_access_before_opening_sqlite() -> TestResult {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = Home::new()?;
    let directory = home.0.join(".ibkr-agent-demo");
    let database = directory.join("audit.sqlite3");
    let target = home.0.join("target");
    fs::create_dir(&target)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
    symlink(&target, &directory)?;
    home.run(&["health"], false)?;
    assert_eq!(fs::read_dir(&target)?.count(), 0);
    fs::remove_file(&directory)?;
    fs::create_dir(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o750))?;
    home.run(&["health"], false)?;
    assert!(!database.exists());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    fs::create_dir(&database)?;
    home.run(&["health"], false)?;
    fs::remove_dir(&database)?;
    let other = target.join("other.sqlite3");
    fs::write(&other, b"")?;
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600))?;
    symlink(&other, &database)?;
    home.run(&["health"], false)?;
    fs::remove_file(&database)?;
    fs::hard_link(&other, &database)?;
    home.run(&["health"], false)?;
    assert!(fs::read(&other)?.is_empty());
    fs::remove_file(&database)?;
    fs::write(&database, b"")?;
    fs::set_permissions(&database, fs::Permissions::from_mode(0o640))?;
    home.run(&["health"], false)?;
    assert!(fs::read(database)?.is_empty());
    Ok(())
}

#[test]
fn default_setup_generates_six_private_runnable_fragments_without_sharing_the_key() -> TestResult {
    let home = Home::new()?;
    let summary = home.run(&["init", "--non-interactive"], true)?;
    let directory = home.directory();
    assert_eq!(summary["profile"], "read-only");
    assert_eq!(summary["next"], "ibkr-agent doctor");
    assert_eq!(summary["client_files"].as_array().ok_or("files")?.len(), 6);
    let config = read_json(&directory.join("gateway.json"))?;
    assert_eq!(
        config["audit"]["hmac_secret_file"],
        json!(directory.join("audit.key"))
    );
    assert_eq!(config["broker"], json!({"backend":"fake"}));
    assert_eq!(fs::read_to_string(directory.join(".gitignore"))?, "*\n");
    let key = fs::read_to_string(directory.join("audit.key"))?;
    assert!(key.len() >= 64 && key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!summary.to_string().contains(&key));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&directory)?.permissions().mode() & 0o777,
            0o700
        );
    }
    for file in fs::read_dir(&directory)? {
        let file = file?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        if file.file_name() != "audit.key" {
            assert!(!fs::read_to_string(file.path())?.contains(&key));
        }
    }
    let doctor = home.run(&["doctor"], true)?;
    assert_eq!(doctor["mode"], "demo");
    assert!(directory.join("audit.sqlite3").is_file());
    for (name, pointer) in [
        ("claude-desktop.json", "/mcpServers/ibkr-agent-gateway"),
        ("cursor.json", "/mcpServers/ibkr-agent-gateway"),
        ("continue.json", "/mcpServers/ibkr-agent-gateway"),
        ("vscode.json", "/servers/ibkr-agent-gateway"),
        ("generic.json", ""),
        ("codex.toml", "/mcp_servers/ibkr-agent-gateway"),
    ] {
        let path = directory.join(name);
        let fragment = if name == "codex.toml" {
            config::Config::builder()
                .add_source(config::File::from(path))
                .build()?
                .try_deserialize::<Value>()?
        } else {
            read_json(&path)?
        };
        let entry = fragment.pointer(pointer).ok_or("missing MCP entry")?;
        assert!(entry.get("env").is_none());
        match name {
            "generic.json" => assert_eq!(entry["transport"], "stdio"),
            "cursor.json" | "continue.json" | "vscode.json" => assert_eq!(entry["type"], "stdio"),
            _ => {}
        }
        let tools = home.describe(entry, &directory)?;
        assert_eq!(doctor["stdio_tools"], tools.len());
        assert!(tools.iter().any(|name| name == "ibkr_portfolio_snapshot"));
        assert!(tools.iter().all(|name| !name.contains("order")));
    }
    home.run(&["init", "--profile", "paper"], false)?;
    assert!(fs::read_to_string(directory.join("audit.key"))? == key);
    assert_eq!(read_json(&directory.join("gateway.json"))?, config);
    Ok(())
}

#[test]
fn incomplete_installation_neither_falls_back_to_demo_nor_overwrites_operator_files() -> TestResult
{
    let home = Home::new()?;
    fs::create_dir(home.directory())?;
    let existing = home.directory().join("audit.key");
    fs::write(&existing, "operator-owned")?;
    home.run(&["doctor"], false)?;
    home.run(&["init"], false)?;
    assert_eq!(fs::read_to_string(existing)?, "operator-owned");
    assert_eq!(fs::read_dir(home.directory())?.count(), 1);
    let path = home.directory().join("gateway.json");
    for (contents, expected) in [
        ("{invalid-private-data", "JSON"),
        (
            r#"{"auth":{"profile":"invalid-private-data"}}"#,
            "auth.profile",
        ),
    ] {
        fs::write(&path, contents)?;
        let error = home.run(&["doctor"], false)?;
        assert!(
            error["user_action"]
                .as_str()
                .is_some_and(|s| s.contains(expected))
        );
        assert!(!error.to_string().contains("invalid-private-data"));
    }
    Ok(())
}

#[test]
fn local_profiles_select_scopes_and_writers_without_enabling_live_trading() -> TestResult {
    let home = Home::new()?;
    let ca = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/loopback-ca.pem");
    fs::copy(ca, home.0.join("local.pem"))?;
    let mut keys = std::collections::BTreeSet::new();
    for (profile, backend) in [
        ("research", "fake"),
        ("research", "client-portal"),
        ("paper", "fake"),
        ("paper", "client-portal"),
        ("live", "client-portal"),
    ] {
        let folder = format!("{profile} {backend}");
        let directory = home.0.join(&folder);
        let mut args = vec![
            "init",
            "--directory",
            &folder,
            "--profile",
            profile,
            "--backend",
            backend,
            "--client",
            "generic",
        ];
        if backend == "client-portal" {
            args.extend(["--ca-file", "local.pem"]);
            if profile == "paper" {
                args.extend(["--paper-account", "DU789123"]);
            }
        }
        let summary = home.run(&args, true)?;
        assert_eq!(summary["live_enabled"], false);
        assert_eq!(summary["client_files"], json!(["generic.json"]));
        assert!(!directory.join("codex.toml").exists());
        assert!(keys.insert(fs::read(directory.join("audit.key"))?));
        let cfg = read_json(&directory.join("gateway.json"))?;
        assert_eq!(cfg["auth"]["profile"], profile);
        if backend == "client-portal" {
            let path = Path::new(
                cfg["broker"]["local_ca_file"]
                    .as_str()
                    .ok_or("missing CA")?,
            );
            assert!(path.is_absolute());
            assert_eq!(
                fs::canonicalize(path)?,
                fs::canonicalize(home.0.join("local.pem"))?
            );
        }
        let entry = read_json(&directory.join("generic.json"))?;
        if profile == "live" {
            assert_eq!(cfg["safety"]["live_trading_enabled"], false);
            assert_eq!(cfg["live_trading"]["enabled"], false);
            assert_eq!(cfg["live_trading"]["allowed_accounts"], json!([]));
            let args = entry["args"].as_array().ok_or("missing client arguments")?;
            assert!(args.ends_with(&[json!("--live-broker"), json!("refusing")]));
            assert!(!args.contains(&json!("client-portal")));
        }
        let tools = home.describe(&entry, &directory)?;
        if backend == "fake" {
            let config = format!("{folder}/gateway.json");
            let report = home.run(&["doctor", "--config", &config], true)?;
            assert_eq!(report["stdio_tools"], tools.len());
        }
        assert!(tools.iter().any(|tool| tool == "ibkr_order_preview"));
        for line in include_str!("../docs/agent-analytics.md")
            .lines()
            .filter(|line| line.starts_with("{\"name\":"))
        {
            let example: Value = serde_json::from_str(line)?;
            let name = example["name"].as_str().ok_or("example name")?;
            assert!(
                tools.iter().any(|tool| tool == name),
                "{backend} {profile}: {name}"
            );
        }
        assert!(!tools.iter().any(|tool| tool == "ibkr_limits_status"));
        for tool in ["ibkr_pnl_daily", "ibkr_pnl_realtime", "ibkr_orders_history"] {
            assert_eq!(
                tools.iter().any(|name| name == tool),
                backend == "fake",
                "{tool}"
            );
        }
        assert!(tools.iter().all(|tool| !tool.contains("_live_")));
        assert_eq!(
            tools.iter().any(|tool| tool == "ibkr_paper_order_submit"),
            profile == "paper"
        );
        assert_eq!(
            tools.iter().any(|tool| tool == "ibkr_paper_order_simulate"),
            profile == "paper" && backend == "fake"
        );
        if profile == "paper" && backend == "client-portal" {
            assert_eq!(
                cfg["paper_trading"]["allowed_accounts"],
                json!(["DU789123"])
            );
            assert!(
                !tools
                    .iter()
                    .any(|name| name == "ibkr_paper_bracket_order_submit")
            );
            assert_eq!(entry["args"][6], "--paper-broker");
            assert_eq!(entry["args"][7], "client-portal");
            assert!(!entry.to_string().contains("DU789123"));
        }
    }
    Ok(())
}

#[test]
fn invalid_broker_settings_leave_no_profile_or_secret() -> TestResult {
    let home = Home::new()?;
    for flags in [
        &["--profile", "live"][..],
        &["--paper-account", "DU1234"],
        &["--base-url", "https://localhost/"],
        &["--ca-file", "missing.pem"],
        &["--backend", "client-portal", "--base-url", "not-a-url"],
        &[
            "--backend",
            "client-portal",
            "--base-url",
            "http://example.invalid/",
        ],
        &[
            "--backend",
            "client-portal",
            "--base-url",
            "https://user:password@localhost/",
        ],
        &["--backend", "client-portal", "--ca-file", "missing.pem"],
        &["--backend", "client-portal", "--profile", "paper"],
        &[
            "--backend",
            "client-portal",
            "--profile",
            "paper",
            "--paper-account",
            "U1234",
        ],
    ] {
        let error = home.run(&[&["init"][..], flags].concat(), false)?;
        assert!(!error.to_string().contains("password"));
        assert!(!home.directory().exists());
    }
    Ok(())
}

const REMOTE: &[&str] = &[
    "--remote-url",
    "https://gateway.example.com/mcp",
    "--issuer",
    "https://issuer.example.com/",
    "--jwks-url",
    "https://issuer.example.com/keys",
];

#[test]
fn remote_setup_separates_keys_and_does_not_grant_broker_writes_or_start_http() -> TestResult {
    for profile in ["read-only", "research"] {
        let home = Home::new()?;
        let flags = ["init", "--client", "remote", "--profile", profile];
        let report = home.run(&[&flags[..], REMOTE].concat(), true)?;
        assert_eq!(
            report["client_files"],
            json!(["cursor-remote-oauth.json", "remote.json"])
        );
        let dir = home.directory();
        let config = read_json(&dir.join("gateway.json"))?;
        let remote = &config["remote_mcp"];
        let cursor = read_json(&dir.join("cursor-remote-oauth.json"))?;
        let generic = read_json(&dir.join("remote.json"))?;
        assert_eq!(remote["bind_address"], "127.0.0.1:8080");
        assert_eq!(remote["audiences"], json!([REMOTE[1]]));
        assert_eq!(generic["url"], REMOTE[1]);
        assert_eq!(generic["scopes"], remote["allowed_scopes"]);
        let entry = &cursor["mcpServers"]["ibkr-agent-gateway-remote"];
        assert_eq!(entry["url"], generic["url"]);
        assert_eq!(entry["auth"]["scopes"], generic["scopes"]);
        assert_eq!(
            entry["auth"]["CLIENT_ID"],
            "${env:IBKR_MCP_OAUTH_CLIENT_ID}"
        );
        let audit = fs::read_to_string(dir.join("audit.key"))?;
        let token = fs::read_to_string(dir.join("token.key"))?;
        assert!(audit != token && token.len() >= 64);
        for value in [report, config, cursor, generic] {
            let text = value.to_string();
            assert!(!text.contains(&token) && !text.contains(&audit));
        }
        let doctor = home.run(&["doctor"], true)?;
        assert_eq!(doctor["remote_oauth"], "configured");
        assert_eq!(doctor["remote_deployment"], "not_tested");
        let args = [
            "--config",
            ".ibkr-agent/gateway.json",
            "mcp",
            "serve",
            "--transport",
            "http",
            "--describe",
        ];
        let denied = home.command(BINARY).args(args).arg("--json").output()?;
        assert!(!denied.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&denied.stderr)?["code"],
            "CONFIG_REMOTE_MCP_FORBIDDEN"
        );
        let summary = home.run(&[&args[..], &["--enable-remote-mcp"]].concat(), true)?;
        assert_eq!(summary["tool_count"], doctor["stdio_tools"]);
        let names = summary["tools"].to_string();
        assert_eq!(names.contains("preview"), profile == "research");
        assert!(
            !names.contains("submit") && !names.contains("simulate") && !names.contains("approval")
        );
    }
    Ok(())
}

#[test]
fn invalid_remote_settings_are_rejected_before_profile_creation() -> TestResult {
    let home = Home::new()?;
    let init = &["init", "--client", "remote"][..];
    for (index, replacement) in [
        (1, "https://gateway.example.com/invalid"),
        (1, "http://host/mcp"),
        (3, "https://user:credential@host"),
        (5, "https://host/jwks?key=credential"),
        (5, "https://host/jwks#credential"),
    ] {
        let mut flags = REMOTE.to_vec();
        flags[index] = replacement;
        let error = home.run(&[init, &flags].concat(), false)?;
        assert!(!error.to_string().contains("credential"));
    }
    home.run(init, false)?;
    home.run(&[&["init"][..], REMOTE].concat(), false)?;
    home.run(&[init, REMOTE, &["--profile", "paper"]].concat(), false)?;
    assert!(!home.directory().exists());
    Ok(())
}
