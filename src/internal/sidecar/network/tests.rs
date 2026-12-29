use super::RelayHub;
use crate::internal::sidecar::network::{config::*, protocol::*};
use crate::internal::{
    audit::{AuditHmacKey, SqliteAuditWriter},
    domain::ErrorCode,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
const LOCAL: &str = "synthetic-sidecar-token-32-characters-abc";
const REMOTE: &str = "synthetic-gateway-token-32-characters-abc";
fn settings() -> serde_json::Result<RelaySettings> {
    serde_json::from_value(
        json!({"enabled":true,"sidecar_id":"sidecar-test","remote_instance_id":"remote-test","database_url":"sqlite::memory:","audit_key_env":"unused","sidecar_token_env":"local","gateway_token_env":"remote","heartbeat_timeout_seconds":4,"session_ttl_seconds":6,"max_pending_requests":2}),
    )
}
async fn hub() -> Result<Arc<RelayHub>, Box<dyn std::error::Error>> {
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    RelayHub::new(settings()?, LOCAL, REMOTE, audit)
        .await
        .map_err(Into::into)
}
fn hello() -> Hello {
    Hello {
        sidecar_id: "sidecar-test".into(),
        remote_instance_id: "remote-test".into(),
    }
}
#[test]
fn closed_protocol_and_configuration_refuse_unsafe_inputs() -> Result<(), Box<dyn std::error::Error>>
{
    assert!(
        serde_json::from_value::<ReadRequest>(
            json!({"operation":"submit_live","url":"https://evil.test"})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<ReadRequest>(
            json!({"operation":"list_accounts","cookie":"secret"})
        )
        .is_err()
    );
    for query in [
        "Bearer synthetic",
        "client_secret",
        "/home/user/.ibkr/session",
        &"x".repeat(1025),
    ] {
        assert!(
            ReadRequest::SearchContracts {
                query: query.into()
            }
            .validate()
            .is_err()
        );
    }
    ReadRequest::SearchContracts {
        query: "AAPL".into(),
    }
    .validate()?;
    for url in [
        "http://evil.test/",
        "http://localhost/",
        "http://[::2]/",
        "https://u:p@relay.test/",
        "https://relay.test/path",
        "https://relay.test/?token=a",
        "ftp://127.0.0.1/",
    ] {
        assert!(validate_url(&url::Url::parse(url)?).is_err(), "{url}");
    }
    for url in [
        "https://relay.test/",
        "http://127.0.0.1:1/",
        "http://[::1]:8090/",
    ] {
        validate_url(&url::Url::parse(url)?)?;
    }
    let mut s = settings()?;
    s.validate()?;
    s.enabled = false;
    assert!(s.validate().is_err());
    s.enabled = true;
    s.max_pending_requests = 0;
    assert!(s.validate().is_err());
    assert!(validate_token("short").is_err());
    assert!(validate_token(&" ".repeat(32)).is_err());
    validate_token(LOCAL)?;
    Ok(())
}
#[test]
fn daemon_requires_a_valid_loopback_client_portal_url() -> Result<(), Box<dyn std::error::Error>> {
    let mut daemon: DaemonSettings = serde_json::from_value(json!({
        "enabled": true,
        "sidecar_id": "sidecar-test",
        "remote_instance_id": "remote-test",
        "relay_url": "https://relay.test/",
        "sidecar_token_env": "local",
        "local_client_portal_base_url": "https://[::1]:5000/v1/api"
    }))?;
    daemon.validate()?;
    daemon.local_client_portal_base_url = url::Url::parse("https://localhost:5000/v1/api")?;
    daemon.validate()?;
    for url in [
        "https://remote.test/",
        "https://[::2]/",
        "https://[::1]/?token=a",
        "https://user@localhost/",
        "https://127.0.0.1/#fragment",
    ] {
        daemon.local_client_portal_base_url = url::Url::parse(url)?;
        assert!(daemon.validate().is_err(), "{url}");
    }
    Ok(())
}
#[tokio::test]
async fn relay_requires_a_single_json_media_type() -> Result<(), Box<dyn std::error::Error>> {
    for (types, allowed) in [
        (vec!["application/jsonp"], false),
        (vec!["application/json", "text/plain"], false),
        (vec!["Application/JSON; charset=utf-8"], true),
        (vec!["application/json"], true),
    ] {
        let mut builder = axum::http::Request::builder();
        for value in &types {
            builder = builder.header("content-type", *value);
        }
        let request = builder.body(axum::body::Body::from(serde_json::to_vec(&hello())?))?;
        assert_eq!(
            super::decode::<Hello>(request).await.is_ok(),
            allowed,
            "{types:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn unavailable_session_records_a_failed_read_with_the_original_request_id()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::audit::{AuditResultStatus, AuditTailRequest};
    let h = hub().await?;
    assert!(h.dispatch(ReadRequest::ListAccounts {}).await.is_err());
    let events = h
        .audit
        .tail_verified(AuditTailRequest::new(8))
        .await?
        .events;
    assert_eq!(events.len(), 2);
    let failed = &events[0].event;
    let called = &events[1].event;
    assert_eq!(failed.request_id, called.request_id);
    assert_eq!(called.result_status, AuditResultStatus::Called);
    assert_eq!(failed.result_status, AuditResultStatus::Failed);
    assert_eq!(failed.error_code, Some(ErrorCode::SidecarUnavailable));
    Ok(())
}

#[tokio::test]
async fn relay_is_disconnected_until_bound_and_cannot_authenticate_with_same_role_key()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    assert_eq!(
        h.dispatch(ReadRequest::ListAccounts {})
            .await
            .err()
            .ok_or("missing error")?
            .code,
        ErrorCode::SidecarUnavailable
    );
    let mut wrong = hello();
    wrong.remote_instance_id = "different".into();
    assert!(h.hello(wrong).await.is_err());
    let proof = h.hello(hello()).await?;
    assert!(
        h.renew(SessionProof {
            session_id: "wrong".into()
        })
        .await
        .is_err()
    );
    h.disconnect(proof).await?;
    assert!(h.dispatch(ReadRequest::ListAccounts {}).await.is_err());
    let audit =
        SqliteAuditWriter::connect("sqlite::memory:", Arc::new(AuditHmacKey::ephemeral()?)).await?;
    assert!(
        RelayHub::new(settings()?, LOCAL, LOCAL, audit)
            .await
            .is_err()
    );
    Ok(())
}
async fn post(
    hub: &Arc<RelayHub>,
    path: &str,
    token: &str,
    body: impl serde::Serialize,
) -> Result<axum::response::Response, Box<dyn std::error::Error>> {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(serde_json::to_vec(&body)?))?;
    Ok(super::endpoint(axum::extract::State(hub.clone()), request).await)
}

async fn success<T: serde::de::DeserializeOwned>(
    response: axum::response::Response,
) -> Result<T, Box<dyn std::error::Error>> {
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), super::MAX_BODY).await?;
    serde_json::from_slice::<Result<T, super::GatewayError>>(&bytes)?.map_err(Into::into)
}

#[test]
fn relay_requires_one_bearer_credential_for_the_correct_role()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::http::{HeaderMap, header::AUTHORIZATION};
    let verifier = super::TokenVerifier::new(LOCAL);
    let mut headers = HeaderMap::new();
    assert!(!verifier.accepts(&headers));
    for rejected in [format!("Basic {LOCAL}"), format!("Bearer {REMOTE}")] {
        headers.insert(AUTHORIZATION, rejected.parse()?);
        assert!(!verifier.accepts(&headers));
    }
    let valid = format!("Bearer {LOCAL}");
    headers.insert(AUTHORIZATION, valid.parse()?);
    assert!(verifier.accepts(&headers));
    headers.append(AUTHORIZATION, valid.parse()?);
    assert!(!verifier.accepts(&headers));
    Ok(())
}

#[tokio::test]
async fn stalled_bodies_time_out_and_unrecognized_endpoints_cannot_start_a_session()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::{body::Body, http::Request};
    let h = hub().await?;
    let request = Request::builder()
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&hello())?))?;
    let unknown = super::execute_endpoint(&h, "/v1/other", request).await;
    assert_eq!(
        unknown.err().map(|error| error.code),
        Some(ErrorCode::SidecarSessionInvalid)
    );
    let stream = futures_util::stream::pending::<std::io::Result<Vec<u8>>>();
    let request = Request::builder()
        .header("content-type", "application/json")
        .body(Body::from_stream(stream))?;
    tokio::time::pause();
    let stalled = super::execute_endpoint(&h, "/v1/session", request).await;
    assert_eq!(
        stalled.err().map(|error| error.code),
        Some(ErrorCode::SidecarSessionInvalid)
    );
    assert!(h.state.lock().await.session.is_none());
    Ok(())
}

#[tokio::test]
async fn simultaneous_polls_cannot_dispatch_a_job_twice() -> Result<(), Box<dyn std::error::Error>>
{
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let first = h.clone();
    let first_proof = proof.clone();
    let poll = tokio::spawn(async move { first.poll(first_proof).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while h.poller.available_permits() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let duplicate = h.poll(proof.clone()).await;
    assert_eq!(
        duplicate.err().map(|error| error.code),
        Some(ErrorCode::SidecarUnavailable)
    );
    let caller = h.clone();
    let pending = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    let job = poll.await??.ok_or("missing job")?;
    h.reply(JobReply {
        session_id: proof.session_id,
        request_id: job.request_id,
        outcome: Ok(json!([])),
    })
    .await?;
    assert_eq!(pending.await??, json!([]));
    assert_eq!(h.poller.available_permits(), 1);
    Ok(())
}

#[tokio::test]
async fn idle_traffic_omits_only_successful_heartbeats_and_empty_polls_from_audit()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::internal::audit::{AuditResultStatus, AuditTailRequest};
    use axum::http::StatusCode;

    let h = hub().await?;
    let proof: SessionProof = success(post(&h, "/v1/session", LOCAL, hello()).await?).await?;
    let tail = AuditTailRequest::new(16);
    let opened = h.audit.tail_verified(tail).await?;
    assert_eq!(opened.events.len(), 2);

    let _: SessionProof = success(post(&h, "/v1/renew", LOCAL, &proof).await?).await?;
    let job: Option<Job> = success(post(&h, "/v1/poll", LOCAL, &proof).await?).await?;
    assert!(job.is_none());
    assert_eq!(h.audit.tail_verified(tail).await?, opened);

    for path in ["/v1/poll", "/v1/renew"] {
        let denied = post(&h, path, REMOTE, &proof).await?;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let invalid = post(&h, path, LOCAL, json!({"session_id":"wrong"})).await?;
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    }
    let events = h.audit.tail_verified(tail).await?.events;
    assert_eq!(events.len(), 6);
    for pair in events[..4].chunks_exact(2) {
        assert_eq!(pair[0].event.result_status, AuditResultStatus::Failed);
        assert_eq!(pair[1].event.result_status, AuditResultStatus::DeniedAuth);
    }
    Ok(())
}

#[tokio::test]
async fn relay_scrubs_untrusted_error_fields_even_from_an_older_daemon()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let caller = h.clone();
    let task = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    let job = h.poll(proof.clone()).await?.ok_or("job")?;
    h.reply(JobReply {
        session_id: proof.session_id,
        request_id: job.request_id,
        outcome: Err(super::GatewayError::new(
            ErrorCode::BrokerBackendUnavailable,
            "Bearer synthetic-marker",
            true,
            Some("/home/private-user/file".into()),
        )),
    })
    .await?;
    let error = task.await?.err().ok_or("relay reported success")?;
    assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
    assert_eq!(error.message, "[REDACTED]");
    assert_eq!(error.user_action.as_deref(), Some("[REDACTED]"));
    Ok(())
}

#[tokio::test]
async fn request_response_is_bound_once_redacted_and_audited()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let caller = h.clone();
    let task = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    let job = success::<Option<Job>>(post(&h, "/v1/poll", LOCAL, &proof).await?)
        .await?
        .ok_or("job")?;
    let reply = JobReply {
        session_id: proof.session_id.clone(),
        request_id: job.request_id,
        outcome: Ok(json!({"accounts":["DU1"],"privateKey":"synthetic-secret"})),
    };
    let mut wrong = reply.clone();
    wrong.session_id = "wrong".into();
    assert!(h.reply(wrong).await.is_err());
    h.reply(reply.clone()).await?;
    assert!(h.reply(reply).await.is_err());
    assert_eq!(task.await??["privateKey"], "[REDACTED]");
    let events = h
        .audit
        .tail_verified(crate::internal::audit::AuditTailRequest::new(16))
        .await?
        .events;
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].event.tool_name.as_deref(), Some("sidecar_read"));
    assert_eq!(
        events[1].event.tool_name.as_deref(),
        Some("sidecar_transport")
    );
    assert_eq!(
        events[2].event.event_type,
        crate::internal::audit::AuditEventType::ToolCalled
    );
    assert_eq!(events[2].event.request_id, events[0].event.request_id);
    Ok(())
}
#[tokio::test]
async fn expiry_and_renewal_use_server_time_and_cannot_resurrect_a_dead_session()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    h.renew(proof.clone()).await?;
    {
        let mut state = h.state.lock().await;
        let session = state.session.as_mut().ok_or("session")?;
        assert!(session.expires > tokio::time::Instant::now() + Duration::from_secs(5));
        session.heartbeat = tokio::time::Instant::now() - Duration::from_secs(4);
    }
    assert!(h.renew(proof).await.is_err());
    let next = h.hello(hello()).await?;
    assert!(h.renew(next).await.is_ok());
    Ok(())
}
#[tokio::test]
async fn replacement_and_revocation_fail_closed_for_pending_reads()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let old = h.hello(hello()).await?;
    let c = h.clone();
    let task = tokio::spawn(async move { c.dispatch(ReadRequest::ListAccounts {}).await });
    let job = h.poll(old.clone()).await?.ok_or("job")?;
    let next = h.hello(hello()).await?;
    assert_ne!(old.session_id, next.session_id);
    assert!(
        h.reply(JobReply {
            session_id: old.session_id,
            request_id: job.request_id,
            outcome: Ok(json!([]))
        })
        .await
        .is_err()
    );
    assert!(task.await?.is_err());
    h.store.revoke().await?;
    assert!(h.renew(next).await.is_err());
    assert!(h.hello(hello()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn queued_success_cannot_escape_after_its_session_is_replaced()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let caller = h.clone();
    let task = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    let job = h.poll(proof.clone()).await?.ok_or("job")?;
    h.reply(JobReply {
        session_id: proof.session_id,
        request_id: job.request_id,
        outcome: Ok(json!(["DU123"])),
    })
    .await?;
    // Do not yield between publishing the reply and replacing the binding: this
    // exercises a response already queued for a controller that has not resumed.
    {
        let mut state = h.state.lock().await;
        state.session.as_mut().ok_or("session")?.id = "replacement-session".into();
    }
    assert!(
        task.await?.is_err(),
        "old session success escaped after replacement"
    );
    Ok(())
}

#[tokio::test]
async fn relay_configuration_defaults_and_storage_errors_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let mut defaults: RelaySettings = serde_json::from_value(json!({
        "enabled":true, "sidecar_id":"sidecar-test", "remote_instance_id":"remote-test",
        "database_url":"sqlite::memory:", "audit_key_env":"unused",
        "sidecar_token_env":"local", "gateway_token_env":"remote",
    }))?;
    defaults.validate()?;
    assert_eq!(defaults.heartbeat_timeout_seconds, 45);
    assert_eq!(defaults.session_ttl_seconds, 300);
    assert_eq!(defaults.max_pending_requests, 32);
    defaults.database_url = "sqlite::memory:?private-bad-option=on".into();
    let error = super::PairingStore::open(&defaults)
        .await
        .err()
        .ok_or("invalid database opened")?;
    assert_eq!(error.code, ErrorCode::AuditWriteFailed);
    assert!(!error.message.contains("private-bad-option"));
    Ok(())
}

#[tokio::test]
async fn audit_outage_refuses_both_unauthenticated_and_authorized_session_requests()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::http::StatusCode;
    let h = hub().await?;
    h.audit.test_pool().close().await;
    let denied = post(&h, "/v1/session", "short", hello()).await?;
    assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
    let refused = post(&h, "/v1/session", LOCAL, hello()).await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(h.state.lock().await.session.is_none());
    Ok(())
}

#[tokio::test]
async fn unpolled_jobs_cannot_be_completed_and_expired_replies_are_discarded()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let caller = h.clone();
    let task = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    tokio::time::timeout(Duration::from_secs(2), h.notify.notified()).await?;
    let request_id = h
        .state
        .lock()
        .await
        .queue
        .front()
        .cloned()
        .ok_or("queued request")?;
    let reply = JobReply {
        request_id: request_id.clone(),
        session_id: proof.session_id.clone(),
        outcome: Ok(json!([])),
    };
    assert!(h.reply(reply.clone()).await.is_err());
    let job = h.poll(proof.clone()).await?.ok_or("job missing")?;
    assert_eq!(request_id, job.request_id);
    h.state
        .lock()
        .await
        .pending
        .get_mut(&request_id)
        .ok_or("job")?
        .deadline = tokio::time::Instant::now();
    assert!(h.reply(reply).await.is_err());
    h.disconnect(proof).await?;
    assert_eq!(
        task.await?.err().map(|e| e.code),
        Some(ErrorCode::SidecarUnavailable)
    );
    Ok(())
}

#[tokio::test]
async fn http_admission_precedes_decoding_and_authentication_denials_are_bounded()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::{
        body::Body,
        extract::State,
        http::{Request, StatusCode},
    };
    let h = hub().await?;
    let permit = h.requests.acquire_many(128).await?;
    let request = Request::builder()
        .method("POST")
        .uri("/v1/session")
        .body(Body::empty())?;
    assert_eq!(
        super::endpoint(State(h.clone()), request).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(permit);
    for attempt in 0..61 {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/session")
            .body(Body::empty())?;
        let status = super::endpoint(State(h.clone()), request).await.status();
        assert_eq!(
            status,
            if attempt < 60 {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::TOO_MANY_REQUESTS
            }
        );
    }
    h.denials.lock().await.0 = tokio::time::Instant::now() - Duration::from_secs(60);
    assert_eq!(
        post(&h, "/v1/session", "short", hello()).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
async fn backpressure_and_cancelled_callers_cannot_grow_the_queue()
-> Result<(), Box<dyn std::error::Error>> {
    let h = hub().await?;
    let proof = h.hello(hello()).await?;
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let caller = h.clone();
        tasks.push(tokio::spawn(async move {
            caller.dispatch(ReadRequest::ListAccounts {}).await
        }));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if h.state.lock().await.pending.len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(
        h.dispatch(ReadRequest::ListAccounts {}).await.is_err(),
        "capacity was not enforced"
    );
    for task in tasks {
        task.abort();
        let _ = task.await;
    }
    let caller = h.clone();
    let task = tokio::spawn(async move { caller.dispatch(ReadRequest::ListAccounts {}).await });
    let job = h
        .poll(proof.clone())
        .await?
        .ok_or("cancelled jobs were not removed")?;
    assert!(h.state.lock().await.pending.len() <= 2);
    h.reply(JobReply {
        session_id: proof.session_id,
        request_id: job.request_id,
        outcome: Ok(json!([])),
    })
    .await?;
    assert!(task.await?.is_ok());
    assert!(h.state.lock().await.pending.is_empty());
    Ok(())
}
