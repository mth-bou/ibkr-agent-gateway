//! Local sidecar relay primitives for retail Client Portal Gateway sessions.

pub mod audit;
pub mod client_portal_forwarder;
pub mod heartbeat;
pub mod identity;
pub mod network;
pub mod pairing;
pub mod relay;
pub mod session_state;

pub use audit::build_sidecar_relay_audit_event;
pub use client_portal_forwarder::{ForwardedBrokerResponse, build_forwarded_broker_request};
pub use heartbeat::{SidecarHeartbeat, apply_heartbeat};
pub use identity::{SidecarCapability, SidecarId, SidecarIdentity};
pub use pairing::{PairingId, PairingRecord, PairingStatus, create_pairing};
pub use relay::{ForwardedBrokerRequest, RelaySession, RelaySessionId, create_relay_session};
pub use session_state::{RelayAvailability, require_available_session};

#[test]
fn simulation_expiry_is_representable_for_every_cli_ttl() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::internal::domain::LocalUserId;
    for ttl in [i64::MIN, 0, 60, i64::MAX] {
        let id = SidecarId::default();
        let pairing = create_pairing("remote", id.clone(), LocalUserId::from_static("test"), ttl);
        let session = create_relay_session(id, "remote", ttl);
        assert_eq!(pairing.sidecar_id, session.sidecar_id);
        for (start, end) in [
            (pairing.created_at, pairing.expires_at),
            (session.heartbeat_at, session.expires_at),
        ] {
            assert!(end > start);
            if ttl < i64::MAX {
                assert_eq!((end - start).whole_seconds(), ttl.max(1));
            }
        }
        serde_json::to_value(pairing)?;
        serde_json::to_value(session)?;
    }
    Ok(())
}
