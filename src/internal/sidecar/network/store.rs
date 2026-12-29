//! Durable operator pairing and revocation. No bearer credentials are persisted.
use super::config::RelaySettings;
use crate::internal::domain::{ErrorCode, GatewayError};
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

#[derive(Clone)]
pub struct PairingStore {
    pool: SqlitePool,
    sidecar: String,
    remote: String,
}

impl PairingStore {
    async fn connect(
        settings: &RelaySettings,
        options: SqliteConnectOptions,
    ) -> Result<Self, GatewayError> {
        settings.validate()?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(storage_error)?;
        Ok(Self {
            pool,
            sidecar: settings.sidecar_id.clone(),
            remote: settings.remote_instance_id.clone(),
        })
    }

    /// Initialize the configured binding on relay startup, preserving any prior revocation.
    pub async fn open(settings: &RelaySettings) -> Result<Self, GatewayError> {
        let options = settings.database_url.parse().map_err(storage_error)?;
        let store = Self::connect(settings, options).await?;
        query(
            "CREATE TABLE IF NOT EXISTS sidecar_network_pairings (
                sidecar_id TEXT NOT NULL, remote_instance_id TEXT NOT NULL,
                revoked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (sidecar_id,remote_instance_id)
            )",
        )
        .execute(&store.pool)
        .await
        .map_err(storage_error)?;
        query(
            "INSERT INTO sidecar_network_pairings (sidecar_id, remote_instance_id)
             VALUES (?,?) ON CONFLICT DO NOTHING",
        )
        .bind(&store.sidecar)
        .bind(&store.remote)
        .execute(&store.pool)
        .await
        .map_err(storage_error)?;
        Ok(store)
    }

    /// A separate operator process cannot revoke bindings in a temporary database.
    pub(super) async fn require_file_backing(&self) -> Result<(), GatewayError> {
        let file = query("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(&self.pool)
            .await
            .map_err(storage_error)?
            .try_get::<String, _>("file")
            .map_err(storage_error)?;
        if file.is_empty() {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Sidecar revocation requires a persistent SQLite database",
                false,
                Some("Configure the relay and revoke commands with the same database file".into()),
            ));
        }
        Ok(())
    }

    /// Revoke without bootstrapping a new database or inserting an unknown pairing.
    pub(crate) async fn revoke_existing(settings: &RelaySettings) -> Result<(), GatewayError> {
        let options = settings
            .database_url
            .parse::<SqliteConnectOptions>()
            .map_err(storage_error)?
            .create_if_missing(false);
        let store = Self::connect(settings, options).await?;
        store.require_file_backing().await?;
        store.revoke().await
    }

    pub async fn require_active(&self) -> Result<(), GatewayError> {
        let row = query(
            "SELECT revoked FROM sidecar_network_pairings WHERE sidecar_id=? AND remote_instance_id=?",
        )
        .bind(&self.sidecar)
        .bind(&self.remote)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_error)?;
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
        let result = query(
            "UPDATE sidecar_network_pairings SET revoked=1 WHERE sidecar_id=? AND remote_instance_id=?",
        )
        .bind(&self.sidecar)
        .bind(&self.remote)
        .execute(&self.pool)
        .await
        .map_err(storage_error)?;
        if result.rows_affected() != 1 {
            return Err(GatewayError::new(
                ErrorCode::SidecarPairingRequired,
                "No matching sidecar pairing was revoked",
                false,
                Some("Check the active relay settings and database".into()),
            ));
        }
        Ok(())
    }
}

fn storage_error(_: sqlx_core::Error) -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "Sidecar pairing storage unavailable",
        false,
        None,
    )
}
