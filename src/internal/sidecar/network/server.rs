//! Bounded authenticated rendezvous service for one explicitly paired sidecar.
use super::{config::RelaySettings, http::MAX_BODY, protocol::*, store::PairingStore};
use crate::internal::{
    audit::{AuditHmacKey, AuditResultStatus, SqliteAuditWriter},
    domain::GatewayError,
    sidecar::{
        ForwardedBrokerRequest, build_forwarded_broker_request, build_sidecar_relay_audit_event,
    },
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, Notify, Semaphore, oneshot},
    time::Instant,
};
use uuid::Uuid;

struct TokenVerifier {
    tag: ring::hmac::Tag,
}
impl TokenVerifier {
    fn new(token: &str) -> Self {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes());
        Self {
            tag: ring::hmac::sign(&key, b"ibkr-sidecar-relay-v1"),
        }
    }
    fn accepts(&self, headers: &HeaderMap) -> bool {
        if headers.get_all("authorization").iter().count() != 1 {
            return false;
        }
        let Some(token) = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
        else {
            return false;
        };
        if !(32..=256).contains(&token.len()) {
            return false;
        }
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes());
        ring::hmac::verify(&key, b"ibkr-sidecar-relay-v1", self.tag.as_ref()).is_ok()
    }
}
struct Session {
    id: String,
    heartbeat: Instant,
    expires: Instant,
}
struct Pending {
    job: Job,
    sender: oneshot::Sender<Result<Value, GatewayError>>,
    dispatched: bool,
    deadline: Instant,
}
#[derive(Default)]
struct RelayState {
    session: Option<Session>,
    pending: HashMap<String, Pending>,
    queue: VecDeque<String>,
}
/// Shared bounded relay state; all lease decisions use server monotonic time.
pub struct RelayHub {
    settings: RelaySettings,
    store: PairingStore,
    audit: SqliteAuditWriter,
    sidecar_auth: TokenVerifier,
    gateway_auth: TokenVerifier,
    state: Mutex<RelayState>,
    notify: Notify,
    poller: Semaphore,
    callers: Semaphore,
    requests: Semaphore,
    denials: Mutex<(Instant, u32)>,
}
impl RelayHub {
    pub async fn new(
        settings: RelaySettings,
        sidecar_token: &str,
        gateway_token: &str,
        audit: SqliteAuditWriter,
    ) -> Result<Arc<Self>, GatewayError> {
        settings.validate()?;
        super::config::validate_token(sidecar_token)?;
        super::config::validate_token(gateway_token)?;
        if sidecar_token == gateway_token {
            return Err(super::config::configuration_error());
        }
        let store = PairingStore::open(&settings).await?;
        Ok(Arc::new(Self {
            callers: Semaphore::new(settings.max_pending_requests),
            requests: Semaphore::new(128),
            denials: Mutex::new((Instant::now(), 0)),
            settings,
            store,
            audit,
            sidecar_auth: TokenVerifier::new(sidecar_token),
            gateway_auth: TokenVerifier::new(gateway_token),
            state: Mutex::new(RelayState::default()),
            notify: Notify::new(),
            poller: Semaphore::new(1),
        }))
    }
    fn available<'a>(
        &self,
        state: &'a mut RelayState,
        proof: Option<&SessionProof>,
    ) -> Result<&'a mut Session, GatewayError> {
        let now = Instant::now();
        let Some(session) = state.session.as_mut() else {
            return Err(super::unavailable());
        };
        if now >= session.expires
            || now.duration_since(session.heartbeat)
                >= Duration::from_secs(self.settings.heartbeat_timeout_seconds)
            || proof.is_some_and(|p| p.session_id != session.id)
        {
            return Err(super::unavailable());
        }
        Ok(session)
    }
    async fn hello(&self, hello: Hello) -> Result<SessionProof, GatewayError> {
        self.store.require_active().await?;
        if hello.sidecar_id != self.settings.sidecar_id
            || hello.remote_instance_id != self.settings.remote_instance_id
        {
            return Err(super::invalid());
        }
        let mut state = self.state.lock().await;
        // Replacement invalidates every old in-flight reply and wakes waiting callers.
        state.pending.clear();
        state.queue.clear();
        let id = Uuid::new_v4().to_string();
        let now = Instant::now();
        state.session = Some(Session {
            id: id.clone(),
            heartbeat: now,
            expires: now + Duration::from_secs(self.settings.session_ttl_seconds),
        });
        self.notify.notify_waiters();
        Ok(SessionProof { session_id: id })
    }
    async fn renew(&self, proof: SessionProof) -> Result<SessionProof, GatewayError> {
        self.store.require_active().await?;
        let mut state = self.state.lock().await;
        let session = self.available(&mut state, Some(&proof))?;
        session.heartbeat = Instant::now();
        session.expires =
            session.heartbeat + Duration::from_secs(self.settings.session_ttl_seconds);
        Ok(proof)
    }
    async fn poll(&self, proof: SessionProof) -> Result<Option<Job>, GatewayError> {
        let _permit = self
            .poller
            .try_acquire()
            .map_err(|_| super::unavailable())?;
        let deadline = Instant::now()
            + Duration::from_secs(self.settings.heartbeat_timeout_seconds.min(5) / 2);
        loop {
            let notified = self.notify.notified();
            self.store.require_active().await?;
            {
                let mut state = self.state.lock().await;
                self.available(&mut state, Some(&proof))?.heartbeat = Instant::now();
                while let Some(id) = state.queue.pop_front() {
                    if let Some(pending) = state.pending.get_mut(&id) {
                        if !pending.sender.is_closed() && pending.deadline > Instant::now() {
                            pending.dispatched = true;
                            return Ok(Some(pending.job.clone()));
                        }
                        state.pending.remove(&id);
                    }
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Ok(None);
            }
        }
    }
    async fn reply(&self, reply: JobReply) -> Result<(), GatewayError> {
        self.store.require_active().await?;
        let mut state = self.state.lock().await;
        self.available(
            &mut state,
            Some(&SessionProof {
                session_id: reply.session_id,
            }),
        )?;
        let pending = state
            .pending
            .get(&reply.request_id)
            .ok_or_else(super::invalid)?;
        if !pending.dispatched || pending.deadline <= Instant::now() || pending.sender.is_closed() {
            return Err(super::invalid());
        }
        let pending = state
            .pending
            .remove(&reply.request_id)
            .ok_or_else(super::invalid)?;
        let safe = reply
            .outcome
            .map(|v| crate::internal::audit::redaction::scrub_json(v).0)
            .map_err(|mut e| {
                e.message = crate::internal::audit::redaction::scrub_text(&e.message);
                e.user_action = e
                    .user_action
                    .map(|v| crate::internal::audit::redaction::scrub_text(&v));
                e
            });
        pending.sender.send(safe).map_err(|_| super::unavailable())
    }
    /// Accepts only typed reads after durable audit; bounded callers cannot build an unlimited queue.
    pub async fn dispatch(&self, request: ReadRequest) -> Result<Value, GatewayError> {
        request.validate()?;
        let _permit = self
            .callers
            .try_acquire()
            .map_err(|_| super::unavailable())?;
        self.store.require_active().await?;
        let payload = serde_json::to_value(&request).map_err(|_| super::invalid())?;
        let forwarded =
            build_forwarded_broker_request("sidecar_read", "ibkr:sidecar:relay", &payload)?;
        let event = build_sidecar_relay_audit_event(
            &forwarded,
            &self.settings.remote_instance_id,
            AuditResultStatus::Called,
            None,
        );
        self.audit.append(&event).await?;
        let id = forwarded.request_id.as_uuid().to_string();
        let outcome = self.dispatch_bound(id, request).await;
        self.record_outcome(&forwarded, outcome).await
    }

    async fn dispatch_bound(
        &self,
        id: String,
        request: ReadRequest,
    ) -> Result<Value, GatewayError> {
        let (sender, receiver) = oneshot::channel();
        let binding = {
            let mut state = self.state.lock().await;
            let binding = SessionProof {
                session_id: self.available(&mut state, None)?.id.clone(),
            };
            state
                .pending
                .retain(|_, p| !p.sender.is_closed() && p.deadline > Instant::now());
            let active: std::collections::HashSet<_> = state.pending.keys().cloned().collect();
            state.queue.retain(|key| active.contains(key));
            if state.pending.len() >= self.settings.max_pending_requests {
                return Err(super::unavailable());
            }
            state.pending.insert(
                id.clone(),
                Pending {
                    job: Job {
                        request_id: id.clone(),
                        request,
                    },
                    sender,
                    dispatched: false,
                    deadline: Instant::now() + Duration::from_secs(12),
                },
            );
            state.queue.push_back(id.clone());
            binding
        };
        self.notify.notify_one();
        let outcome = tokio::time::timeout(Duration::from_secs(12), receiver)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| Err(super::unavailable()));
        {
            let mut state = self.state.lock().await;
            state.pending.remove(&id);
            state.queue.retain(|key| key != &id);
        }
        // Recheck revocation and heartbeat before exposing a response to the gateway.
        self.store.require_active().await?;
        {
            let mut state = self.state.lock().await;
            self.available(&mut state, Some(&binding))?;
        }
        outcome
    }

    async fn record_outcome(
        &self,
        forwarded: &ForwardedBrokerRequest,
        outcome: Result<Value, GatewayError>,
    ) -> Result<Value, GatewayError> {
        let event = build_sidecar_relay_audit_event(
            forwarded,
            &self.settings.remote_instance_id,
            if outcome.is_ok() {
                AuditResultStatus::Completed
            } else {
                AuditResultStatus::Failed
            },
            outcome.as_ref().err().map(|e| e.code),
        );
        self.audit.append(&event).await?;
        outcome
    }
    pub async fn disconnect(&self, proof: SessionProof) -> Result<(), GatewayError> {
        let mut state = self.state.lock().await;
        self.available(&mut state, Some(&proof))?;
        state.session = None;
        state.pending.clear();
        state.queue.clear();
        self.notify.notify_waiters();
        Ok(())
    }
}
fn response<T: Serialize>(result: Result<T, GatewayError>) -> Response {
    (
        if result.is_ok() {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        },
        Json(result),
    )
        .into_response()
}
async fn decode<T: DeserializeOwned>(request: Request) -> Result<T, GatewayError> {
    let mut types = request.headers().get_all("content-type").iter();
    let json = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    if request.headers().contains_key("origin") || !json || types.next().is_some() {
        return Err(super::invalid());
    }
    let body = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(request.into_body(), MAX_BODY),
    )
    .await
    .map_err(|_| super::invalid())?
    .map_err(|_| super::invalid())?;
    serde_json::from_slice(&body).map_err(|_| super::invalid())
}
async fn execute_endpoint(
    hub: &RelayHub,
    path: &str,
    request: Request,
) -> Result<Value, GatewayError> {
    let value = match path {
        "/v1/session" => serde_json::to_value(hub.hello(decode(request).await?).await?),
        "/v1/renew" => serde_json::to_value(hub.renew(decode(request).await?).await?),
        "/v1/poll" => serde_json::to_value(hub.poll(decode(request).await?).await?),
        "/v1/result" => serde_json::to_value(hub.reply(decode(request).await?).await?),
        "/v1/disconnect" => serde_json::to_value(hub.disconnect(decode(request).await?).await?),
        "/v1/broker" => return hub.dispatch(decode(request).await?).await,
        _ => return Err(super::invalid()),
    };
    value.map_err(|_| super::invalid())
}
async fn endpoint(State(hub): State<Arc<RelayHub>>, request: Request) -> Response {
    // Admission precedes authentication and body reads, including slow bodies.
    let Ok(_slot) = hub.requests.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let path = request.uri().path().to_string();
    let auth = if path == "/v1/broker" {
        &hub.gateway_auth
    } else {
        &hub.sidecar_auth
    };
    let forwarded = match build_forwarded_broker_request(
        "sidecar_transport",
        "ibkr:sidecar:relay",
        &serde_json::json!({"endpoint":path}),
    ) {
        Ok(value) => value,
        Err(error) => return response::<Value>(Err(error)),
    };
    if !auth.accepts(request.headers()) {
        let mut denials = hub.denials.lock().await;
        if denials.0.elapsed() >= Duration::from_secs(60) {
            *denials = (Instant::now(), 0);
        }
        if denials.1 >= 60 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "60")],
                "authentication denied",
            )
                .into_response();
        }
        denials.1 += 1;
        drop(denials);
        let event = build_sidecar_relay_audit_event(
            &forwarded,
            &hub.settings.remote_instance_id,
            AuditResultStatus::DeniedAuth,
            Some(crate::internal::domain::ErrorCode::AuthTokenInvalid),
        );
        if hub.audit.append(&event).await.is_err() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return (StatusCode::UNAUTHORIZED, "authentication denied").into_response();
    }
    // Routine liveness traffic has no durable effect. A queued broker read is
    // already audited by dispatch before a poll can deliver it.
    let heartbeat = path == "/v1/renew";
    let poll = path == "/v1/poll";
    if !heartbeat && !poll {
        let event = build_sidecar_relay_audit_event(
            &forwarded,
            &hub.settings.remote_instance_id,
            AuditResultStatus::Called,
            None,
        );
        if let Err(error) = hub.audit.append(&event).await {
            return response::<Value>(Err(error));
        }
    }
    let outcome = execute_endpoint(&hub, &path, request).await;
    if let Ok(value) = &outcome
        && (heartbeat || (poll && value.is_null()))
    {
        return response(outcome);
    }
    response(hub.record_outcome(&forwarded, outcome).await)
}
/// Builds the private relay router; TLS termination must expose it only over HTTPS.
pub fn router(hub: Arc<RelayHub>) -> Router {
    Router::new()
        .route("/v1/session", post(endpoint))
        .route("/v1/renew", post(endpoint))
        .route("/v1/poll", post(endpoint))
        .route("/v1/result", post(endpoint))
        .route("/v1/disconnect", post(endpoint))
        .route("/v1/broker", post(endpoint))
        .with_state(hub)
}
/// Runs the loopback HTTP service behind operator-managed TLS, gracefully draining on shutdown.
pub async fn serve(
    settings: RelaySettings,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), GatewayError> {
    settings.validate()?;
    let key = super::config::secret(&settings.audit_key_env)?;
    let audit = SqliteAuditWriter::connect(
        &settings.database_url,
        Arc::new(AuditHmacKey::new(key.as_bytes().to_vec())?),
    )
    .await?;
    let sidecar = super::config::secret(&settings.sidecar_token_env)?;
    let gateway = super::config::secret(&settings.gateway_token_env)?;
    let address = settings.bind_address;
    let hub = RelayHub::new(settings, &sidecar, &gateway, audit).await?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|_| super::unavailable())?;
    axum::serve(listener, router(hub))
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|_| super::unavailable())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
