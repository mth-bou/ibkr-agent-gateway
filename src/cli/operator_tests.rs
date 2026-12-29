//! Defensive guards that normally run before dispatch or output.

use super::*;
use std::collections::BTreeMap;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(
        ["ibkr-agent", "--json"]
            .into_iter()
            .chain(args.iter().copied()),
    )
}

#[tokio::test]
async fn standalone_commands_cannot_be_routed_through_the_local_simulator() -> TestResult {
    let runtime = CliRuntime::load(None).await?;
    for args in [
        &["init"][..],
        &["sidecar", "revoke", "--settings", "unused"],
    ] {
        let error = audit::run_guarded(&parse(args)?, &runtime)
            .await
            .err()
            .ok_or("command unexpectedly succeeded")?;
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }
    let error = run(parse(&["--config", "unused", "init"])?)
        .await
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(error.message.contains("--directory"));
    Ok(())
}

#[test]
fn unserializable_json_has_a_dedicated_exit_code_and_safe_error() -> TestResult {
    let data = BTreeMap::from([(("not", "a key"), "sensitive")]);
    let error = output::print_output(true, "summary", &data)
        .err()
        .ok_or("command unexpectedly succeeded")?;
    assert_eq!(error.code, ErrorCode::OutputUnsafe);
    assert_eq!(exit_code(&error), 6);
    assert!(!error.message.contains("sensitive"));
    Ok(())
}
