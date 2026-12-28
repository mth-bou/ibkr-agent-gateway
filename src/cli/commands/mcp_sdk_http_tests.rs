mod sdk_http_interop {
    use super::*;
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::streamable_http_client::{
            StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
        },
    };

    fn rsa_token(scope: &str) -> Result<String, Box<dyn std::error::Error>> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let key = ring::signature::RsaKeyPair::from_pkcs8(include_bytes!(
            "../../../tests/fixtures/oauth/sdk-test-only-rsa-key.pk8"
        ))
        .map_err(|_| "invalid synthetic RSA fixture")?;
        let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
            &json!({"alg":"RS256","kid":"sdk-test-only-rsa"}),
        )?);
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
            "sub":"official-sdk-test", "iss":"https://issuer.example/",
            "aud":"https://gateway.example/mcp",
            "exp":(OffsetDateTime::now_utc()+time::Duration::minutes(5)).unix_timestamp(),
            "scope":scope,
        }))?);
        let input = format!("{header}.{claims}");
        let mut signature = vec![0; key.public().modulus_len()];
        key.sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &ring::rand::SystemRandom::new(),
            input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| "cannot sign synthetic RSA fixture")?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    #[tokio::test]
    async fn official_rust_sdk_http_interoperates_with_rs256_scopes_and_structured_results()
    -> Result<(), Box<dyn std::error::Error>> {
        let harness = Harness::new().await?;
        let mut cache = crate::internal::oauth::JwksCache::default();
        cache.insert(
            harness.remote.jwks_url.as_ref().ok_or("JWKS URL")?,
            serde_json::from_str(include_str!(
                "../../../tests/fixtures/oauth/sdk-test-only-rsa-jwks.json"
            ))?,
            OffsetDateTime::now_utc(),
        );
        let cache = tokio::sync::Mutex::new(cache);
        let runtime = harness.http()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let url = format!("http://{address}/mcp");
        let clients = async {
            for (scope, accounts_allowed) in [
                ("ibkr:health:read ibkr:accounts:read", true),
                ("ibkr:health:read", false),
            ] {
                let token = rsa_token(scope)?;
                let transport = StreamableHttpClientTransport::from_config(
                    StreamableHttpClientTransportConfig::with_uri(url.clone())
                        .auth_header(token.clone())
                        .control_request_timeout(Duration::from_secs(1)),
                );
                // serve() independently sends initialize and notifications/initialized.
                let client = ().serve(transport).await?;
                let info = client.peer_info().ok_or("initialize response")?;
                assert_eq!(info.protocol_version.as_str(), "2025-11-25");
                let tools = client.list_tools(None).await?;
                assert!(tools.tools.iter().any(|tool| tool.name == "ibkr_health"));
                assert_eq!(
                    tools
                        .tools
                        .iter()
                        .any(|tool| tool.name == "ibkr_accounts_list"),
                    accounts_allowed
                );
                assert!(
                    !tools
                        .tools
                        .iter()
                        .any(|tool| tool.name == "ibkr_order_preview")
                );
                for name in if accounts_allowed {
                    vec!["ibkr_health", "ibkr_accounts_list"]
                } else {
                    vec!["ibkr_health"]
                } {
                    let result = client
                        .call_tool(
                            CallToolRequestParams::new(name).with_arguments(Default::default()),
                        )
                        .await?;
                    assert_eq!(result.is_error, Some(false));
                    let structured = result
                        .structured_content
                        .as_ref()
                        .ok_or("structuredContent")?;
                    assert!(structured.is_object());
                    if name == "ibkr_health" {
                        assert_eq!(structured["data"]["gateway"], "ok");
                    } else {
                        assert_eq!(structured["data"][0]["account_id"], "DU1234567");
                    }
                    let tool = tools
                        .tools
                        .iter()
                        .find(|tool| tool.name == name)
                        .ok_or("advertised tool")?;
                    let schema = Value::Object(
                        (**tool.output_schema.as_ref().ok_or("outputSchema")?).clone(),
                    );
                    let validator = jsonschema::validator_for(&schema)?;
                    validator
                        .validate(structured)
                        .map_err(|error| error.to_string())?;
                    let result_json = serde_json::to_value(&result)?;
                    let text = result_json["content"][0]["text"]
                        .as_str()
                        .ok_or("legacy text")?;
                    assert_eq!(serde_json::from_str::<Value>(text)?, structured["data"]);
                    assert!(!serde_json::to_string(&result)?.contains(&token));
                }
                if !accounts_allowed {
                    assert!(
                        client
                            .call_tool(
                                CallToolRequestParams::new("ibkr_accounts_list")
                                    .with_arguments(Default::default())
                            )
                            .await
                            .is_err()
                    );
                }
                client.cancel().await?;
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        let outcome = {
            let serving = serve_http_listener(
                &runtime,
                &cache,
                listener,
                HttpConnectionTimeouts::default(),
            );
            tokio::pin!(serving);
            tokio::select! {
                result = &mut serving => {
                    result?;
                    Err("production HTTP listener exited early".into())
                }
                result = tokio::time::timeout(Duration::from_secs(10), clients) => {
                    match result {
                        Ok(result) => result,
                        Err(error) => Err(error.into()),
                    }
                }
            }
        };
        // Dropping the production listener future closes its socket and every
        // connection future; no detached server task survives this test.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(address))
                .await?
                .is_err()
        );
        outcome?;
        let audit = harness
            .audit
            .tail_verified(AuditTailRequest::new(50))
            .await?;
        // Each SDK independently sends initialize, initialized, tools/list and
        // health; the fifth authenticated request is the allowed/denied accounts call.
        assert_eq!(
            audit
                .events
                .iter()
                .filter(|row| row.event.result_status == AuditResultStatus::Authenticated)
                .count(),
            10
        );
        assert!(
            audit
                .events
                .iter()
                .any(|row| row.event.result_status == AuditResultStatus::DeniedScope)
        );
        assert!(!serde_json::to_string(&audit)?.contains("Bearer "));
        Ok(())
    }
}
