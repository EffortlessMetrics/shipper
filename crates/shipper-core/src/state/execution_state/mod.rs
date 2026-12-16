//! Execution state and receipt persistence (atomic write + schema-versioned migration).
//!
//! **Layer:** state (layer 3).
//!
//! Absorbed from the former `shipper-state` microcrate (Phase 2 decrating).
//! This module provides atomic persistence for [`ExecutionState`] and
//! [`Receipt`] with schema-versioned migration.
//!
//! # Invariants
//!
//! - Plaintext JSON writes require `.tmp` write and `sync_all` success before
//!   rename. Parent-directory sync is best effort, not a host-loss guarantee.
//! - Encrypted helper writes have a separate persistence implementation and are
//!   not covered by this atomic JSON contract.
//! - Forward-compatible schema: unknown receipt versions are best-effort
//!   deserialized.
//! - v1 → v2 receipt migration fills missing `git_context` (null) and
//!   `environment` fields and rewrites `receipt_version`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::runtime::environment::collect_environment_fingerprint;
use shipper_types::{ExecutionResult, ExecutionState, PackageState, Receipt, ReconciliationReport};

#[cfg(test)]
mod tests;

/// Current receipt schema version
pub const CURRENT_RECEIPT_VERSION: &str = "shipper.receipt.v2";

/// Minimum supported receipt schema version
pub const MINIMUM_SUPPORTED_VERSION: &str = "shipper.receipt.v1";

/// Current state schema version
pub const CURRENT_STATE_VERSION: &str = "shipper.state.v1";

/// Current plan schema version
pub const CURRENT_PLAN_VERSION: &str = "shipper.plan.v1";

pub const STATE_FILE: &str = "state.json";
pub const RECEIPT_FILE: &str = "receipt.json";
pub const RECONCILIATION_FILE: &str = "reconciliation.json";
pub const REMEDIATION_PLAN_FILE: &str = "remediation-plan.json";

/// The v0.4.0 writer recorded its execution result only in the journal.
/// Mirror its rule for nonterminal receipt rows in memory. An explicit
/// result always wins and the original receipt bytes remain untouched.
pub(crate) fn decode_receipt(bytes: &[u8]) -> serde_json::Result<Receipt> {
    let mut receipt = serde_json::from_slice::<Receipt>(bytes)?;
    if receipt.receipt_version == CURRENT_RECEIPT_VERSION
        && receipt.environment.shipper_version == "0.4.0"
        && receipt.packages.iter().any(|p| {
            !matches!(
                p.state,
                PackageState::Published | PackageState::Skipped { .. }
            )
        })
        && serde_json::from_slice::<serde_json::Value>(bytes)?
            .get("execution_result")
            .is_none()
    {
        receipt.execution_result = ExecutionResult::PartialFailure;
    }
    Ok(receipt)
}

pub fn state_path(state_dir: &Path) -> PathBuf {
    state_dir.join(STATE_FILE)
}

pub fn receipt_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECEIPT_FILE)
}

pub fn reconciliation_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECONCILIATION_FILE)
}

pub fn remediation_plan_path(state_dir: &Path) -> PathBuf {
    state_dir.join(REMEDIATION_PLAN_FILE)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum InvalidEvidenceEntry {
    #[error("expected a regular file at {}. Preserve the retained evidence and inspect the path", .0.display())]
    File(PathBuf),
    #[error("cannot resolve state directory {}. Preserve the original run and inspect the path", .0.display())]
    Directory(PathBuf),
}

/// A child lookup can return NotFound below a lost directory link. Inspect
/// directory entries up to the first existing ancestor and require it to
/// resolve to a directory. Valid directory aliases still share one writer.
pub(crate) fn state_directory_exists(path: &Path) -> Result<bool> {
    let check = || -> std::io::Result<bool> {
        use std::io::{Error, ErrorKind};
        // Strip trailing separators before inspecting the link itself.
        let normalized = path.components().as_path();
        for candidate in normalized.ancestors() {
            let entry = if candidate.as_os_str().is_empty() {
                Path::new(".")
            } else {
                candidate
            };
            let meta = match fs::symlink_metadata(entry) {
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    // Creating a missing component before ".." could expose
                    // an existing run that this lookup cannot see.
                    if candidate.components().next_back() == Some(std::path::Component::ParentDir) {
                        return Err(error);
                    }
                    continue;
                }
                result => result?,
            };
            let resolved = if meta.is_symlink() {
                fs::metadata(entry)?
            } else {
                meta
            };
            if !resolved.is_dir() {
                return Err(Error::from(ErrorKind::NotADirectory));
            }
            return Ok(candidate == normalized);
        }
        Err(Error::from(ErrorKind::NotFound))
    };
    check().with_context(|| InvalidEvidenceEntry::Directory(path.to_owned()))
}

/// A publisher may replace these entries or append to the journal. A link
/// (even to a regular file) is not the entry the operator expects it to update.
/// Only an absent directory entry can represent missing publication evidence.
pub(crate) fn retained_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(_) => Err(InvalidEvidenceEntry::File(path.to_owned()).into()),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

pub(crate) fn check_publication_files(state_dir: &Path) -> Result<()> {
    state_directory_exists(state_dir)?;
    for path in [
        state_path(state_dir),
        super::events::events_path(state_dir),
        receipt_path(state_dir),
        reconciliation_path(state_dir),
    ] {
        retained_file(&path)?;
    }
    Ok(())
}

pub fn load_state(state_dir: &Path) -> Result<Option<ExecutionState>> {
    let path = state_path(state_dir);
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("failed to read state file {}", path.display()))?;
    let st: ExecutionState = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse state JSON {}", path.display()))?;
    Ok(Some(st))
}

pub fn save_state(state_dir: &Path, state: &ExecutionState) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;

    let path = state_path(state_dir);
    atomic_write_json(&path, state)
}

pub fn write_receipt(state_dir: &Path, receipt: &Receipt) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;

    let path = receipt_path(state_dir);
    atomic_write_json(&path, receipt)
}

pub fn write_reconciliation_report(state_dir: &Path, report: &ReconciliationReport) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;

    let path = reconciliation_path(state_dir);
    atomic_write_json(&path, report)
}

/// Clear state file (state.json) from state directory
pub fn clear_state(state_dir: &Path) -> Result<()> {
    let path = state_path(state_dir);
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("failed to remove state file {}", path.display()))?;
    }
    Ok(())
}

/// Check if there's incomplete state (state.json exists but receipt.json doesn't)
pub fn has_incomplete_state(state_dir: &Path) -> bool {
    state_path(state_dir).exists() && !receipt_path(state_dir).exists()
}

/// Load state with encryption support
pub fn load_state_encrypted(
    state_dir: &Path,
    encrypt_config: &shipper_encrypt::EncryptionConfig,
) -> Result<Option<ExecutionState>> {
    let path = state_path(state_dir);
    if !path.exists() {
        return Ok(None);
    }

    let encryption = shipper_encrypt::StateEncryption::new(encrypt_config.clone())?;
    let content = encryption.read_file(&path)?;

    let st: ExecutionState = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse state JSON {}", path.display()))?;
    Ok(Some(st))
}

/// Save state with encryption support
pub fn save_state_encrypted(
    state_dir: &Path,
    state: &ExecutionState,
    encrypt_config: &shipper_encrypt::EncryptionConfig,
) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;

    let path = state_path(state_dir);

    let encryption = shipper_encrypt::StateEncryption::new(encrypt_config.clone())?;
    let data = serde_json::to_vec_pretty(state).context("failed to serialize state JSON")?;
    encryption.write_file(&path, &data)
}

/// Write receipt with encryption support
pub fn write_receipt_encrypted(
    state_dir: &Path,
    receipt: &Receipt,
    encrypt_config: &shipper_encrypt::EncryptionConfig,
) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;

    let path = receipt_path(state_dir);

    let encryption = shipper_encrypt::StateEncryption::new(encrypt_config.clone())?;
    let data = serde_json::to_vec_pretty(receipt).context("failed to serialize receipt JSON")?;
    encryption.write_file(&path, &data)
}

/// Load receipt with encryption support
pub fn load_receipt_encrypted(
    state_dir: &Path,
    encrypt_config: &shipper_encrypt::EncryptionConfig,
) -> Result<Option<Receipt>> {
    let path = receipt_path(state_dir);
    if !path.exists() {
        return Ok(None);
    }

    let encryption = shipper_encrypt::StateEncryption::new(encrypt_config.clone())?;
    let content = encryption.read_file(&path)?;

    // Try to parse as Receipt directly
    if let Ok(receipt) = decode_receipt(content.as_bytes()) {
        // Validate the version
        if let Err(_e) = validate_receipt_version(&receipt.receipt_version) {
            // If version is too old, attempt migration
            // Note: migration requires raw file access, so we'll handle this case separately
            return migrate_receipt_encrypted(&path, encrypt_config).map(Some);
        }
        return Ok(Some(receipt));
    }

    // If direct parsing failed, attempt migration
    migrate_receipt_encrypted(&path, encrypt_config).map(Some)
}

/// Migrate receipt with encryption support
fn migrate_receipt_encrypted(
    path: &Path,
    encrypt_config: &shipper_encrypt::EncryptionConfig,
) -> Result<Receipt> {
    let encryption = shipper_encrypt::StateEncryption::new(encrypt_config.clone())?;
    let content = encryption.read_file(path)?;

    let value: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse receipt JSON {}", path.display()))?;

    let receipt_version = value
        .get("receipt_version")
        .and_then(|v| v.as_str())
        .unwrap_or("shipper.receipt.v1")
        .to_string();

    validate_receipt_version(&receipt_version)?;

    let receipt = match receipt_version.as_str() {
        "shipper.receipt.v1" => migrate_v1_to_v2(value)?,
        "shipper.receipt.v2" => decode_receipt(content.as_bytes())
            .with_context(|| format!("failed to deserialize receipt v2 from {}", path.display()))?,
        _ => serde_json::from_value(value).with_context(|| {
            format!(
                "failed to deserialize receipt with unknown version {} from {}",
                receipt_version,
                path.display()
            )
        })?,
    };

    Ok(receipt)
}

/// Validate receipt schema version
pub fn validate_receipt_version(version: &str) -> Result<()> {
    shipper_types::schema::validate_schema_version(version, MINIMUM_SUPPORTED_VERSION, "receipt")
}

/// Migrate a receipt from an older schema version to the current version
pub fn migrate_receipt(path: &Path) -> Result<Receipt> {
    // Load the receipt JSON
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read receipt file {}", path.display()))?;

    let value: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse receipt JSON {}", path.display()))?;

    // Check the receipt_version field
    let receipt_version = value
        .get("receipt_version")
        .and_then(|v| v.as_str())
        .unwrap_or("shipper.receipt.v1") // Default to v1 if missing
        .to_string(); // Clone to avoid borrow issues

    // Validate the version
    validate_receipt_version(&receipt_version)?;

    // Apply migrations based on version
    let receipt = match receipt_version.as_str() {
        "shipper.receipt.v1" => migrate_v1_to_v2(value)?,
        "shipper.receipt.v2" => decode_receipt(content.as_bytes())
            .with_context(|| format!("failed to deserialize receipt v2 from {}", path.display()))?,
        _ => {
            // Unknown version - try to deserialize anyway (may fail on unknown fields)
            serde_json::from_value(value).with_context(|| {
                format!(
                    "failed to deserialize receipt with unknown version {} from {}",
                    receipt_version,
                    path.display()
                )
            })?
        }
    };

    Ok(receipt)
}

/// Migrate v1 receipt to v2
fn migrate_v1_to_v2(mut receipt: serde_json::Value) -> Result<Receipt> {
    let obj = receipt
        .as_object_mut()
        .context("receipt root is not an object during v1->v2 migration")?;

    // Add git_context: None if not present
    if !obj.contains_key("git_context") {
        obj.insert("git_context".to_string(), serde_json::Value::Null);
    }

    // Add environment: default EnvironmentFingerprint if not present
    if !obj.contains_key("environment") {
        let environment = collect_environment_fingerprint();
        obj.insert(
            "environment".to_string(),
            serde_json::to_value(environment)
                .context("failed to serialize environment fingerprint")?,
        );
    }

    // Update receipt_version to v2
    obj.insert(
        "receipt_version".to_string(),
        serde_json::Value::String(CURRENT_RECEIPT_VERSION.to_string()),
    );

    // Deserialize as Receipt
    serde_json::from_value(receipt).context("failed to deserialize migrated receipt")
}

/// Load receipt from state directory with migration support
pub fn load_receipt(state_dir: &Path) -> Result<Option<Receipt>> {
    let path = receipt_path(state_dir);
    if !path.exists() {
        return Ok(None);
    }

    // Try to load directly first
    let content = fs::read_to_string(&path)
        .with_context(|| format!("failed to read receipt file {}", path.display()))?;

    // Try to parse as Receipt directly
    if let Ok(receipt) = decode_receipt(content.as_bytes()) {
        // Validate the version
        if let Err(_e) = validate_receipt_version(&receipt.receipt_version) {
            // If version is too old, attempt migration
            return migrate_receipt(&path).map(Some);
        }
        return Ok(Some(receipt));
    }

    // If direct parsing failed, attempt migration
    migrate_receipt(&path).map(Some)
}

/// Best-effort fsync of the parent directory after a rename.
///
/// Errors are ignored for portability (some platforms cannot open directories
/// for sync), so success of the file write does not guarantee that the directory
/// entry survives a host crash or power loss.
pub fn fsync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

pub(crate) fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_vec_pretty(value).context("failed to serialize JSON")?;

    {
        let mut f = fs::File::create(&tmp)
            .with_context(|| format!("failed to create tmp file {}", tmp.display()))?;
        f.write_all(&data)
            .with_context(|| format!("failed to write tmp file {}", tmp.display()))?;
        super::file_sync::sync_all(&f, &tmp)
            .with_context(|| format!("failed to sync tmp file {}", tmp.display()))?;
    }

    fs::rename(&tmp, path).with_context(|| {
        format!(
            "failed to rename tmp file {} to {}",
            tmp.display(),
            path.display()
        )
    })?;

    fsync_parent_dir(path);

    Ok(())
}
