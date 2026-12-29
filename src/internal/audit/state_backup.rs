//! Versioned, authenticated complete-state backups and quarantined restoration.

use super::{AuditHmacKey, SqliteAuditWriter};
use crate::internal::domain::{ErrorCode, GatewayError};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx_core::{query::query, row::Row};
use sqlx_sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAGIC: &[u8] = b"IBKR_STATE_V1\n";
const TAG_BYTES: u64 = 32;
const BUFFER_BYTES: usize = 64 * 1024;

/// Authenticated snapshot metadata. Reports contain no paths, accounts or keys.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StateBackupReport {
    /// Backup envelope version.
    pub format_version: u32,
    /// SQLite payload length, excluding envelope and authentication tag.
    pub bytes: u64,
    /// SHA-256 of the SQLite payload.
    pub sha256: String,
    /// Number of verified audit events in the snapshot.
    pub audit_events: usize,
}

/// Restoration always quarantines the restored runtime against broker writes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StateRestoreReport {
    /// Metadata of the authenticated original snapshot.
    pub backup: StateBackupReport,
    /// Always true; no automatic reconciliation or quarantine release is provided.
    pub writes_blocked: bool,
}

impl SqliteAuditWriter {
    /// Writes a consistent full-state backup to a new file without overwriting.
    ///
    /// The backup is authenticated, not encrypted. Use private storage and keep
    /// the configured HMAC key separately. Publication requires filesystem hard
    /// links; SQLite, filesystem and hardware durability limits still apply.
    pub async fn backup_state(
        &self,
        destination: &Path,
    ) -> Result<StateBackupReport, GatewayError> {
        let databases = query("PRAGMA database_list")
            .fetch_all(&self.pool)
            .await
            .map_err(|_| backup_error())?;
        let file_backed = databases.iter().any(|row| {
            row.try_get::<String, _>("name").ok().as_deref() == Some("main")
                && row
                    .try_get::<String, _>("file")
                    .is_ok_and(|file| !file.is_empty())
        });
        if !file_backed {
            return Err(GatewayError::new(
                ErrorCode::ConfigInvalid,
                "Full-state backup requires a file-backed workflow database",
                false,
                None,
            ));
        }
        let stage = Stage::new(destination)?;
        let snapshot = stage.path.join("snapshot.sqlite");
        query("VACUUM main INTO ?1")
            .bind(snapshot.to_str().ok_or_else(backup_error)?)
            .execute(&self.pool)
            .await
            .map_err(|_| backup_error())?;
        let audit_events = inspect_snapshot(&snapshot, self.audit_hmac_key.clone(), false).await?;
        let key = self.audit_hmac_key.clone();
        let destination = destination.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let envelope = stage.path.join("backup.ibkr");
            let mut output = private_file(&envelope)?;
            let mut input = File::open(snapshot).map_err(|_| backup_error())?;
            let mut mac = authenticator(&key)?;
            mac.update(MAGIC);
            output.write_all(MAGIC).map_err(|_| backup_error())?;
            let (bytes, sha256) = transfer(&mut input, &mut output, &mut mac)?;
            output
                .write_all(&mac.finalize().into_bytes())
                .map_err(|_| backup_error())?;
            output.sync_all().map_err(|_| backup_error())?;
            drop(output);
            publish(&envelope, &destination)?;
            Ok(StateBackupReport {
                format_version: 1,
                bytes,
                sha256,
                audit_events,
            })
        })
        .await
        .map_err(|_| backup_error())?
    }

    /// Reports whether this database was restored and requires reconciliation.
    pub async fn workflow_writes_blocked(&self) -> Result<bool, GatewayError> {
        let row =
            query("SELECT 1 FROM gateway_controls WHERE control_name = 'restoration_quarantine'")
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| backup_error())?;
        Ok(row.is_some())
    }

    /// Refuses new broker writes from a restored runtime, including paper writes.
    /// SDK hosts using custom writers must enforce this at their write boundary.
    pub async fn ensure_workflow_writes_allowed(&self) -> Result<(), GatewayError> {
        if self.workflow_writes_blocked().await? {
            return Err(quarantine_error());
        }
        Ok(())
    }
}

/// Backs up an existing runtime database without initializing a broker backend.
pub async fn backup_state_file(
    source: &Path,
    destination: &Path,
    key: Arc<AuditHmacKey>,
) -> Result<StateBackupReport, GatewayError> {
    let reader = snapshot_writer(source, key, true).await?;
    let result = reader.backup_state(destination).await;
    reader.pool.close().await;
    result
}

/// Authenticates a backup before opening its SQLite payload and restores to a
/// new destination. The live kill switch is closed and broker writes remain
/// quarantined. Existing files, including symlinks, are never overwritten.
pub async fn restore_state(
    source: &Path,
    destination: &Path,
    key: Arc<AuditHmacKey>,
) -> Result<StateRestoreReport, GatewayError> {
    let stage = Stage::new(destination)?;
    let source = source.to_path_buf();
    let verify_key = key.clone();
    let (stage, bytes, sha256) = tokio::task::spawn_blocking(move || {
        let mut input = File::open(source).map_err(|_| backup_error())?;
        if !input.metadata().map_err(|_| backup_error())?.is_file() {
            return Err(backup_error());
        }
        let length = input.metadata().map_err(|_| backup_error())?.len();
        let payload_length = length
            .checked_sub(MAGIC.len() as u64 + TAG_BYTES)
            .filter(|value| *value > 0)
            .ok_or_else(authentication_error)?;
        let mut magic = vec![0_u8; MAGIC.len()];
        input
            .read_exact(&mut magic)
            .map_err(|_| authentication_error())?;
        if magic != MAGIC {
            return Err(authentication_error());
        }
        let mut output = private_file(&stage.path.join("snapshot.sqlite"))?;
        let mut mac = authenticator(&verify_key)?;
        mac.update(MAGIC);
        let (bytes, sha256) = transfer(
            &mut Read::by_ref(&mut input).take(payload_length),
            &mut output,
            &mut mac,
        )?;
        let mut tag = [0_u8; TAG_BYTES as usize];
        input
            .read_exact(&mut tag)
            .map_err(|_| authentication_error())?;
        mac.verify_slice(&tag).map_err(|_| authentication_error())?;
        if bytes != payload_length {
            return Err(authentication_error());
        }
        output.sync_all().map_err(|_| backup_error())?;
        drop(output);
        Ok((stage, bytes, sha256))
    })
    .await
    .map_err(|_| backup_error())??;
    let snapshot = stage.path.join("snapshot.sqlite");
    let audit_events = inspect_snapshot(&snapshot, key, true).await?;
    let destination = destination.to_path_buf();
    tokio::task::spawn_blocking(move || {
        OpenOptions::new()
            .write(true)
            .open(&snapshot)
            .and_then(|file| file.sync_all())
            .map_err(|_| backup_error())?;
        // A stale journal can replace pages of an otherwise verified database.
        // Never remove files that may belong to another SQLite connection.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sibling = destination.as_os_str().to_os_string();
            sibling.push(suffix);
            match std::fs::symlink_metadata(sibling) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(backup_error()),
            }
        }
        publish(&snapshot, &destination)?;
        drop(stage);
        Ok(StateRestoreReport {
            backup: StateBackupReport {
                format_version: 1,
                bytes,
                sha256,
                audit_events,
            },
            writes_blocked: true,
        })
    })
    .await
    .map_err(|_| backup_error())?
}

async fn snapshot_writer(
    path: &Path,
    key: Arc<AuditHmacKey>,
    readonly: bool,
) -> Result<SqliteAuditWriter, GatewayError> {
    let mut options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(readonly)
        .synchronous(SqliteSynchronous::Full);
    if !readonly {
        options = options.journal_mode(SqliteJournalMode::Delete);
    }
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|_| backup_error())?;
    Ok(SqliteAuditWriter::snapshot_reader(pool, key))
}

async fn inspect_snapshot(
    path: &Path,
    key: Arc<AuditHmacKey>,
    quarantine: bool,
) -> Result<usize, GatewayError> {
    let reader = snapshot_writer(path, key, !quarantine).await?;
    let result = async {
        let integrity = query("PRAGMA integrity_check").fetch_all(&reader.pool).await.map_err(|_| backup_error())?;
        if integrity.len() != 1 || integrity[0].try_get::<String,_>(0).map_err(|_| backup_error())? != "ok" {
            return Err(authentication_error());
        }
        let report = reader.verify_chain().await?;
        if !report.chain_valid { return Err(authentication_error()); }
        if quarantine {
            let mut tx = reader.pool.begin().await.map_err(|_| backup_error())?;
            query("INSERT INTO gateway_controls (control_name, payload_json) VALUES ('restoration_quarantine', 'true') ON CONFLICT(control_name) DO UPDATE SET payload_json = 'true'")
                .execute(&mut *tx).await.map_err(|_| backup_error())?;
            query("DELETE FROM gateway_controls WHERE control_name = 'live_kill_switch'").execute(&mut *tx).await.map_err(|_| backup_error())?;
            tx.commit().await.map_err(|_| backup_error())?;
        }
        Ok(report.events_scanned)
    }.await;
    reader.pool.close().await;
    result
}

fn authenticator(key: &AuditHmacKey) -> Result<Hmac<Sha256>, GatewayError> {
    Hmac::<Sha256>::new_from_slice(key.as_bytes()).map_err(|_| authentication_error())
}

fn transfer(
    input: &mut impl Read,
    output: &mut impl Write,
    mac: &mut Hmac<Sha256>,
) -> Result<(u64, String), GatewayError> {
    let mut buffer = [0_u8; BUFFER_BYTES];
    let mut digest = Sha256::new();
    let mut bytes = 0_u64;
    loop {
        let count = input.read(&mut buffer).map_err(|_| backup_error())?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|_| backup_error())?;
        mac.update(&buffer[..count]);
        digest.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok((
        bytes,
        crate::internal::encoding::bytes_to_lower_hex(&digest.finalize()),
    ))
}

fn private_file(path: &Path) -> Result<File, GatewayError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| backup_error())
}

fn publish(source: &Path, destination: &Path) -> Result<(), GatewayError> {
    // Same-filesystem hard-link publication is atomic and never replaces an entry.
    std::fs::hard_link(source, destination).map_err(|_| backup_error())?;
    #[cfg(unix)]
    File::open(
        destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .and_then(|directory| directory.sync_all())
    .map_err(|_| backup_error())?;
    Ok(())
}

struct Stage {
    path: PathBuf,
}
impl Stage {
    fn new(destination: &Path) -> Result<Self, GatewayError> {
        if destination.file_name().is_none() || destination.symlink_metadata().is_ok() {
            return Err(backup_error());
        }
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent.join(format!(".ibkr-state-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&path);
        created.map_err(|_| backup_error())?;
        Ok(Self { path })
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn backup_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditWriteFailed,
        "State backup or restoration failed",
        false,
        Some(
            "Use private storage, a new destination and a valid complete-state backup".to_string(),
        ),
    )
}
fn authentication_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::AuditChainInvalid,
        "State backup authentication or integrity verification failed",
        false,
        Some("Use an intact backup and its original audit HMAC key".to_string()),
    )
}
pub(super) fn quarantine_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::ReadonlyWriteForbidden,
        "Restored runtime state is quarantined against broker writes",
        false,
        Some(
            "Reconcile restored state externally; automatic write reactivation is unavailable"
                .to_string(),
        ),
    )
}

#[test]
fn backup_stage_is_private_and_removed_on_drop() -> Result<(), Box<dyn std::error::Error>> {
    let destination = std::env::temp_dir().join(format!("backup-{}.ibkr", uuid::Uuid::new_v4()));
    let stage = Stage::new(&destination)?;
    let path = stage.path.clone();
    assert!(path.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = path.metadata()?;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }
    drop(stage);
    assert!(!path.exists());
    Ok(())
}
