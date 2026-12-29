//! Upcoming stock events from the Wall Street Horizon snapshot fields.
use super::{ClientPortalClient, invalid_broker_response};
use crate::internal::{
    backend::IbkrBackend,
    domain::{BrokerBackendKind, ContractId, ErrorCode, GatewayError},
};
use serde_json::{Value, json};
use time::{
    Date, OffsetDateTime, PrimitiveDateTime, format_description::well_known::Rfc3339,
    macros::format_description,
};

const WSH_FIELDS: &str = "7684,7685,7686,7687";

pub(crate) async fn calendar(
    backend: &dyn IbkrBackend,
    contract_id: &str,
) -> Result<Value, GatewayError> {
    let contract = ContractId::new(contract_id)
        .filter(|id| ClientPortalClient::valid_conid(id.as_str()))
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::InputInvalidContract,
                "A positive numeric contract ID is required",
                false,
                None,
            )
        })?;
    let simulation = backend.kind() == BrokerBackendKind::Fake;
    let events = if simulation {
        let date = match contract.as_str() {
            "265598" => "2030-01-15",
            "8314" => "2030-01-23",
            _ => {
                return Err(unavailable(
                    "The demo calendar covers contracts 265598 and 8314",
                ));
            }
        };
        json!([{"kind":"earnings","date":date}])
    } else {
        let client = backend
            .portal_client()
            .ok_or_else(|| unavailable("Use a direct Client Portal connection"))?;
        client
            .grouped_snapshot(
                std::slice::from_ref(&contract),
                WSH_FIELDS,
                |_, definition, rows| {
                    if definition["assetClass"] != "STK" {
                        return Err(GatewayError::new(
                            ErrorCode::InputUnsupportedAssetClass,
                            "The company event calendar requires a stock contract",
                            false,
                            None,
                        ));
                    }
                    dates(&rows[0])
                },
            )
            .await?
            .pop()
            .ok_or_else(invalid_broker_response)?
    };
    Ok(json!({
        "source":backend.kind(), "contract_id":contract, "simulation":simulation, "events":events
    }))
}

fn unavailable(action: &'static str) -> GatewayError {
    GatewayError::new(
        ErrorCode::BrokerCapabilityUnavailable,
        "Upcoming corporate event dates are unavailable",
        false,
        Some(action.into()),
    )
}

fn dates(row: &Value) -> Result<Value, GatewayError> {
    let mut events = Vec::new();
    for (field, kind) in [
        ("7684", "upcoming_event"),
        ("7685", "analyst_meeting"),
        ("7686", "earnings"),
        ("7687", "other_event"),
    ] {
        if row[field].is_null() {
            continue;
        }
        let text = row[field]
            .as_str()
            .filter(|s| s.len() <= 40)
            .ok_or_else(invalid_broker_response)?
            .trim();
        if matches!(text, "" | "N/A" | "--") {
            continue;
        }
        let date = event_date(text).ok_or_else(invalid_broker_response)?;
        events.push(json!({"kind":kind,"date":date.to_string()}));
    }
    if events.is_empty() {
        return Err(unavailable(
            "Check Wall Street Horizon permissions and snapshot readiness. Missing dates do not establish that no events are scheduled",
        ));
    }
    Ok(Value::Array(events))
}

// Report only validated calendar dates. Preserve the supplied local day even for offset timestamps.
fn event_date(text: &str) -> Option<Date> {
    Date::parse(text, format_description!("[year]-[month]-[day]"))
        .ok()
        .or_else(|| Date::parse(text, format_description!("[year][month][day]")).ok())
        .or_else(|| {
            OffsetDateTime::parse(text, &Rfc3339)
                .ok()
                .map(|ts| ts.date())
        })
        .or_else(|| {
            PrimitiveDateTime::parse(
                text,
                format_description!("[year]-[month]-[day] [hour]:[minute][optional [:[second]]]"),
            )
            .ok()
            .map(|ts| ts.date())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::{
        audit::AuditHmacKey,
        backend::{ClientPortalBackend, FakeBackend, FakeFixtureStore},
    };
    use std::sync::Arc;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    type Test = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn dates_are_strict_and_do_not_leak_broker_text_or_imply_no_events() -> Test {
        let result = dates(&json!({
            "7683":"private","7684":"2028-02-29","7685":"20280301",
            "7686":"2028-03-02T00:15:00+05:00","7687":"2028-03-03 14:30:45"
        }))?;
        assert_eq!(result[0]["date"], "2028-02-29");
        assert_eq!(result[1]["date"], "2028-03-01");
        assert_eq!(result[2], json!({"kind":"earnings","date":"2028-03-02"}));
        assert_eq!(result[3]["date"], "2028-03-03");
        assert!(!result.to_string().contains("private"));
        let missing = dates(&json!({"7685":"--","7687":"N/A"}))
            .err()
            .ok_or("missing")?;
        assert_eq!(missing.code, ErrorCode::BrokerCapabilityUnavailable);
        for invalid in ["2026-02-29", "2027-01-01 private", "2029-03-02 25:00"] {
            let error = dates(&json!({"7686":invalid})).err().ok_or("malformed")?;
            assert_eq!(error.code, ErrorCode::BrokerResponseInvalid);
            assert!(!error.message.contains("private"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn demo_calendar_is_explicit_and_limited_to_sample_instruments() -> Test {
        let fake = FakeBackend::new(FakeFixtureStore::new("tests/fixtures/cpapi"));
        let first = calendar(&fake, "265598").await?;
        assert_eq!(first["simulation"], true);
        assert_ne!(first["events"], calendar(&fake, "8314").await?["events"]);
        for id in ["265598,8314", "1", "0", ""] {
            assert!(calendar(&fake, id).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn broker_calendar_waits_for_the_snapshot_and_requests_only_event_dates() -> Test {
        let server = MockServer::start().await;
        let client = ClientPortalClient::new(url::Url::parse(&server.uri())?, true)?;
        let backend = ClientPortalBackend::new(client, Arc::new(AuditHmacKey::ephemeral()?));
        for (route, body) in [
            ("/iserver/accounts", json!({})),
            (
                "/trsrv/secdef",
                json!({"secdef":[{"conid":265598,"assetClass":"STK"}]}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
        }
        for row in [
            json!({"conid":265598}),
            json!({"conid":"265598","_updated":1702317649000i64,"7686":"2028-01-05 16:00"}),
        ] {
            Mock::given(method("GET"))
                .and(path("/iserver/marketdata/snapshot"))
                .and(query_param("conids", "265598"))
                .and(query_param("fields", "7684,7685,7686,7687"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([row])))
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
        }
        let calendar = calendar(&backend, "265598").await?;
        assert_eq!(calendar["simulation"], false);
        assert_eq!(
            calendar["events"],
            json!([{"kind":"earnings","date":"2028-01-05"}])
        );
        Ok(())
    }
}
