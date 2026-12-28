use ibkr_agent_gateway::testing::mcp::broker_tool_schemas;

#[test]
fn mcp_audit_tail_is_exposed_after_us4_with_audit_scope() -> Result<(), Box<dyn std::error::Error>>
{
    let tools = broker_tool_schemas();
    let mut found = false;

    for tool in tools {
        if tool.name == "ibkr_audit_tail" {
            found = true;
            assert_eq!(tool.scope, "ibkr:audit:read");
            let validator = jsonschema::validator_for(&tool.input_schema)?;
            assert!(
                validator.is_valid(&serde_json::json!({})),
                "omitting limit uses the server default"
            );
            assert!(validator.is_valid(&serde_json::json!({"limit":20})));
            assert!(!validator.is_valid(&serde_json::json!({"limit":"twenty"})));
        }
    }

    assert!(found);
    Ok(())
}
