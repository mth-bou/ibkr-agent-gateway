use super::*;
use crate::internal::{
    audit::AuditHmacKey,
    auth::{ORDERS_PREVIEW, ScopeSet},
    backend::{ClientPortalBackend, FakeBackend, FakeFixtureStore},
    cpapi::ClientPortalClient,
    domain::{AuditEventId, ValidatedOrder},
    mcp::order_workflows::{McpOrderWorkflowContext, handle_order_preview},
};
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn demo() -> FakeBackend {
    FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"))
}

async fn db() -> Test<SqliteAuditWriter> {
    Ok(SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?)
}

async fn preview(audit: &SqliteAuditWriter) -> Test<ValidatedOrder> {
    let preview = handle_order_preview(
        &McpOrderWorkflowContext {
            backend: &demo(),
            audit_writer: audit,
        },
        &ScopeSet::local_with_paper([ORDERS_PREVIEW])?,
        &json!({
            "account_id":"DU1234567","symbol":"AAPL","side":"buy","quantity":"2",
            "order_type":"limit","limit_price":"100","time_in_force":"day"
        }),
    )
    .await?;
    let id = OrderPreviewId::parse(preview["preview_id"].as_str().ok_or("preview")?)?;
    Ok(audit
        .load_order_preview(&id)
        .await?
        .ok_or("missing preview")?
        .validated_order)
}

async fn portal() -> Test<(MockServer, ClientPortalBackend)> {
    let server = MockServer::start().await;
    let client =
        ClientPortalClient::new(url::Url::parse(&format!("{}/v1/api/", server.uri()))?, true)?;
    Ok((
        server,
        ClientPortalBackend::new(client, Arc::new(AuditHmacKey::ephemeral()?)),
    ))
}

async fn mock_read(server: &MockServer, route: &str, response: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/v1/api/iserver/{route}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(server)
        .await;
}

#[tokio::test]
async fn demo_has_no_synthetic_fees_or_margin_and_binds_the_preview_to_its_owner() -> Test {
    let audit = db().await?;
    let mut order = preview(&audit).await?;
    let id = order.preview_id.as_uuid().to_string();
    let result = impact(&demo(), &audit, &order.account_id, &id).await?;
    assert_eq!(result["local_estimated_cost"]["amount"], "200");
    assert_eq!(result["simulation"], true);
    assert_eq!(result["broker_submitted"], false);
    assert!(result["broker_estimate"].is_null());
    let wrong = AccountId::from_static("DU9999999");
    let missing = OrderPreviewId::new().as_uuid().to_string();
    order.preview_id = OrderPreviewId::new();
    order.expires_at = OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let expired = create_order_preview(&order, AuditEventId::new(), None, None)?;
    audit.append_order_preview(&expired, &order).await?;
    let old = order.preview_id.as_uuid().to_string();
    for (account, key) in [
        (&wrong, &id),
        (&order.account_id, &missing),
        (&order.account_id, &old),
    ] {
        let err = impact(&demo(), &audit, account, key)
            .await
            .err()
            .ok_or("accepted invalid preview")?;
        assert_eq!(err.code, ErrorCode::OrderValidationFailed);
        assert!(!err.message.contains("DU"));
    }
    Ok(())
}

#[tokio::test]
async fn only_the_nonexecuting_broker_endpoint_is_used_after_snapshot_preflight() -> Test {
    let audit = db().await?;
    let order = preview(&audit).await?;
    let id = order.preview_id.as_uuid().to_string();
    let (server, backend) = portal().await?;
    mock_read(&server, "accounts", json!({"selectedAccount":"DU1234567"})).await;
    mock_read(
        &server,
        "contract/265598/info",
        json!({"con_id":265598,"currency":"USD"}),
    )
    .await;
    let post = "/v1/api/iserver/account/DU1234567/orders/whatif";
    Mock::given(method("POST"))
        .and(path(post))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "amount":{"commission":"1 USD"},"initial":{"change":"20"},"warn":"private"
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        impact(&backend, &audit, &order.account_id, &id)
            .await
            .is_err()
    );
    Mock::given(method("GET"))
        .and(path("/v1/api/iserver/marketdata/snapshot"))
        .and(query_param("conids", "265598"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!([{"conid":265598,"31":"100","6509":"RpB","_updated":1712596911593i64}]),
        ))
        .mount(&server)
        .await;
    let result = impact(&backend, &audit, &order.account_id, &id).await?;
    assert_eq!(result["simulation"], false);
    assert_eq!(result["broker_submitted"], false);
    assert_eq!(
        result["broker_estimate"]["estimated_commission"]["amount"],
        "1"
    );
    assert_eq!(result["market_data_status"], "live");
    assert!(result["quote_at"].is_string());
    assert!(!result.to_string().contains("private"));
    let requests = server.received_requests().await.ok_or("no requests")?;
    let (last, preflight) = requests.split_last().ok_or("no preflight")?;
    assert!(preflight.iter().all(|r| r.method.as_str() == "GET"));
    assert_eq!(last.url.path(), post);
    assert_eq!(
        last.body_json::<Value>()?,
        json!({"orders":[{
            "acctId":"DU1234567", "conid":265598, "side":"BUY", "orderType":"LMT",
            "quantity":2, "price":100, "tif":"DAY"
        }]})
    );
    Ok(())
}
