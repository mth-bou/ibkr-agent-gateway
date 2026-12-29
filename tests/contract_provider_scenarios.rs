#![cfg(feature = "unstable-internal-test-support")]

use ibkr_agent_gateway::testing::{
    mcp::broker_tool_schemas,
    provider_compat::{
        ClientKind, CompatAuthMode, CompatTransport, ProviderName, anthropic, generic_mcp, openai,
    },
};
use std::collections::BTreeSet;

#[test]
fn local_inspector_scenarios_cover_the_registry_and_match_each_snapshot_once() {
    let scenarios = generic_mcp::scenarios();
    let snapshots = generic_mcp::schema_snapshots();
    let mut names: BTreeSet<_> = broker_tool_schemas()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(names.len(), scenarios.len());
    assert_eq!(scenarios.len(), snapshots.len());
    for (scenario, snapshot) in scenarios.iter().zip(snapshots) {
        assert!(names.remove(&scenario.tool_name));
        assert_eq!(scenario.scenario_id, snapshot.scenario_id);
        assert_eq!(
            snapshot.snapshot_id,
            format!("schema-{}", scenario.tool_name)
        );
        assert_eq!(scenario.provider_target.provider, ProviderName::GenericMcp);
        assert_eq!(scenario.provider_target.client_kind, ClientKind::Inspector);
        assert_eq!(
            scenario.provider_target.mcp_transport,
            CompatTransport::Stdio
        );
        assert_eq!(
            scenario.provider_target.auth_mode,
            CompatAuthMode::LocalConfig
        );
        assert_eq!(scenario.expected_auth_behavior, "local_scope_required");
    }
    assert!(names.is_empty());
}

#[test]
fn remote_scenarios_use_discoverable_tools_with_valid_arguments_and_distinct_access_outcomes()
-> Result<(), Box<dyn std::error::Error>> {
    for (scenario, provider, expected) in [
        (
            openai::scenario(),
            ProviderName::OpenAi,
            "oauth_bearer_required",
        ),
        (
            anthropic::scenario(),
            ProviderName::Anthropic,
            "insufficient_scope_403",
        ),
    ] {
        let target = &scenario.provider_target;
        assert_eq!(target.provider, provider);
        assert_eq!(target.client_kind, ClientKind::RemoteConnector);
        assert_eq!(target.auth_mode, CompatAuthMode::OAuthBearer);
        assert_eq!(target.mcp_transport, CompatTransport::Http);
        assert_eq!(scenario.expected_auth_behavior, expected);
        let schema = broker_tool_schemas()
            .into_iter()
            .find(|t| t.name == scenario.tool_name)
            .ok_or("obsolete tool name")?;
        assert_eq!(schema.scope, "ibkr:accounts:read");
        assert!(jsonschema::is_valid(
            &schema.input_schema,
            &scenario.input_fixture
        ));
    }
    Ok(())
}
