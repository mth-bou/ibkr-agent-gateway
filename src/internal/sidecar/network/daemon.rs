//! Outbound-only daemon with independent heartbeat, bounded reads and jittered reconnect.
use super::{config::DaemonSettings, http::WireClient, protocol::*};
use crate::internal::{
    backend::IbkrBackend,
    domain::{ErrorCode, GatewayError},
};
use std::{sync::Arc, time::Duration};
use tokio::{
    task::JoinSet,
    time::{MissedTickBehavior, interval},
};

/// Runs until shutdown; credentials are never sent to the local broker.
pub async fn run(
    settings: DaemonSettings,
    token: &str,
    backend: Arc<dyn IbkrBackend>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> Result<(), GatewayError> {
    settings.validate()?;
    let client = WireClient::new(settings.relay_url.clone(), token)?;
    tokio::pin!(shutdown);
    let mut attempts = 0u32;
    loop {
        let hello = Hello {
            sidecar_id: settings.sidecar_id.clone(),
            remote_instance_id: settings.remote_instance_id.clone(),
        };
        let connected = tokio::select! { _=&mut shutdown=>return Ok(()), result=client.post::<_,SessionProof>("v1/session",&hello)=>result };
        let proof = match connected {
            Ok(proof) => proof,
            Err(error) if terminal(error.code) => return Err(error),
            Err(_) => {
                let delay = reconnect_delay(attempts);
                attempts = attempts.saturating_add(1);
                tokio::select! { _=&mut shutdown=>return Ok(()), _=tokio::time::sleep(delay)=>continue }
            }
        };
        let heartbeat = heartbeat(&client, &proof, settings.heartbeat_interval_seconds);
        let keepalive = keepalive(backend.as_ref());
        tokio::pin!(heartbeat);
        tokio::pin!(keepalive);
        let mut reads = JoinSet::<Result<(), GatewayError>>::new();
        let mut stop = false;
        let mut fatal = None;
        'session: loop {
            // Keep this request alive across timer and completion branches; cancelling
            // a delivered poll could lose its request/response correlation.
            let polling = client.post::<_, Option<Job>>("v1/poll", &proof);
            tokio::pin!(polling);
            loop {
                tokio::select! {
                    _=&mut shutdown=>{stop=true;break 'session;},
                    error = &mut heartbeat => {
                        fatal = terminal(error.code).then_some(error);
                        break 'session;
                    }
                    _=&mut keepalive=>break 'session,
                    done = reads.join_next(), if !reads.is_empty() => match done {
                        Some(Ok(Ok(()))) => {}
                        Some(Ok(Err(error))) => {
                            fatal = terminal(error.code).then_some(error);
                            break 'session;
                        }
                        _ => break 'session,
                    },
                    result=&mut polling,if reads.len()<settings.max_concurrent_reads=>{
                        match result {
                            Ok(Some(job))=>{
                                attempts=0;
                                let backend=backend.clone();let client=client.clone();let session_id=proof.session_id.clone();
                                reads.spawn(async move {
                                    let outcome=tokio::time::timeout(Duration::from_secs(8),job.request.execute(backend.as_ref())).await.unwrap_or_else(|_|Err(super::unavailable()));
                                    client.post::<_,()>("v1/result",&JobReply{session_id,request_id:job.request_id,outcome}).await
                                });
                            },
                            Ok(None)=>{attempts=0;},
                            Err(error) => {
                                fatal = terminal(error.code).then_some(error);
                                break 'session;
                            }
                        }
                        break;
                    }
                }
            }
        }
        reads.shutdown().await;
        // Best effort bounded disconnect removes server leases immediately. Expiry
        // remains authoritative after transport failure or process termination.
        let _ = tokio::time::timeout(
            Duration::from_millis(250),
            client.post::<_, ()>("v1/disconnect", &proof),
        )
        .await;
        if stop {
            return Ok(());
        }
        if let Some(error) = fatal {
            return Err(error);
        }
        tokio::select! { _=&mut shutdown=>return Ok(()), _=tokio::time::sleep(reconnect_delay(attempts))=>{} }
        attempts = attempts.saturating_add(1);
    }
}
fn terminal(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::AuthTokenInvalid | ErrorCode::SidecarPairingRequired | ErrorCode::ConfigInvalid
    )
}
async fn heartbeat(client: &WireClient, proof: &SessionProof, seconds: u64) -> GatewayError {
    let mut timer = interval(Duration::from_secs(seconds));
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if let Err(error) = client.post::<_, SessionProof>("v1/renew", proof).await {
            return error;
        }
    }
}
async fn keepalive(backend: &dyn IbkrBackend) {
    let mut timer = interval(Duration::from_secs(60));
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let _ = backend.keepalive().await;
    }
}
fn reconnect_delay(attempt: u32) -> Duration {
    let maximum = 100u64.saturating_mul(1u64 << attempt.min(8));
    let random = uuid::Uuid::new_v4().as_u128() as u64;
    Duration::from_millis(maximum / 2 + random % (maximum / 2 + 1))
}
