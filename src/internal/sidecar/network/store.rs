//! Durable operator pairing and revocation. No bearer credentials are persisted.
use super::config::RelaySettings;
use crate::internal::domain::{ErrorCode, GatewayError};
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqlitePool, SqlitePoolOptions};
#[derive(Clone)]
pub struct PairingStore {
    pool: SqlitePool,
    sidecar: String,
    remote: String,
}
impl PairingStore {
    pub async fn open(settings: &RelaySettings) -> Result<Self, GatewayError> {
        settings.validate()?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&settings.database_url)
            .await
            .map_err(|_| storage_error())?;
        query("CREATE TABLE IF NOT EXISTS sidecar_network_pairings (sidecar_id TEXT NOT NULL, remote_instance_id TEXT NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (sidecar_id,remote_instance_id))").execute(&pool).await.map_err(|_|storage_error())?;
        query("INSERT INTO sidecar_network_pairings (sidecar_id, remote_instance_id) VALUES (?,?) ON CONFLICT DO NOTHING").bind(&settings.sidecar_id).bind(&settings.remote_instance_id).execute(&pool).await.map_err(|_|storage_error())?;
        Ok(Self {
            pool,
            sidecar: settings.sidecar_id.clone(),
            remote: settings.remote_instance_id.clone(),
        })
    }
    pub async fn require_active(&self) -> Result<(), GatewayError> {
        let row=query("SELECT revoked FROM sidecar_network_pairings WHERE sidecar_id=? AND remote_instance_id=?").bind(&self.sidecar).bind(&self.remote).fetch_optional(&self.pool).await.map_err(|_|storage_error())?;
        if row.is_some_and(|r| r.try_get::<i64, _>("revoked").ok() == Some(0)) {
            Ok(())
        } else {
            Err(GatewayError::new(
                ErrorCode::SidecarPairingRequired,
                "Sidecar pairing is revoked or unavailable",
                false,
                None,
            ))
        }
    }
    pub async fn revoke(&self) -> Result<(), GatewayError> {
        query("UPDATE sidecar_network_pairings SET revoked=1 WHERE sidecar_id=? AND remote_instance_id=?").bind(&self.sidecar).bind(&self.remote).execute(&self.pool).await.map_err(|_|storage_error())?;
        Ok(())
    }
}
fn storage_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Sidecar pairing storage unavailable",
        false,
        None,
    )
}
