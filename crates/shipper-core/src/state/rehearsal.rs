//! Rehearsal outcome for one state directory. Only the current
//! `rehearsal.json` is eligible for the publish gate. A prior receipt
//! becomes history before a new start. The gate also checks any retained
//! rehearsal journal before admitting the current plan.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Canonical rehearsal receipt file name.
pub const REHEARSAL_FILE: &str = "rehearsal.json";

/// A v1 smoke result only recorded Cargo's exit status. It can still
/// establish a basic rehearsal when no install proof is required.
pub(crate) const EXIT_ONLY_REHEARSAL_VERSION: &str = "shipper.rehearsal.v1";

/// With v2 a successful smoke event requires an observed executable.
/// The fields are unchanged. Keep the matching journal for install proof.
pub const CURRENT_REHEARSAL_VERSION: &str = "shipper.rehearsal.v2";

/// Persisted outcome of a single rehearsal run.
///
/// A matching plan ID identifies the selected package versions. The
/// caller remains responsible for checking the source and target identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RehearsalReceipt {
    /// The publish gate checks which rehearsal and install claims this
    /// writer could establish.
    pub schema_version: String,
    /// Plan ID the rehearsal ran against.
    pub plan_id: String,
    /// Name of the registry the rehearsal published to.
    pub registry: String,
    /// Whether the rehearsal passed end-to-end.
    pub passed: bool,
    pub packages_attempted: usize,
    pub packages_published: usize,
    /// Human-readable one-line summary (matches the CLI's stdout line).
    pub summary: String,
    #[serde(with = "shipper_types::TimestampWire")]
    pub started_at: Timestamp,
    #[serde(with = "shipper_types::TimestampWire")]
    pub completed_at: Timestamp,
}

pub fn rehearsal_path(state_dir: &Path) -> PathBuf {
    state_dir.join(REHEARSAL_FILE)
}

/// Remove a receipt from gate consideration and keep its original bytes
/// for inspection. The caller must own the state directory for rehearsal
/// or cleanup. Call before a new start or removing a journal that can
/// invalidate an older receipt. Returns the archive path if a receipt existed.
pub fn archive_previous(state_dir: &Path) -> Result<Option<PathBuf>> {
    let path = rehearsal_path(state_dir);
    if !has_receipt(&path)? {
        return Ok(None);
    }
    let placeholder = tempfile::Builder::new()
        .prefix("rehearsal-")
        .suffix(".previous.json")
        .tempfile_in(state_dir)
        .context("failed to reserve a rehearsal archive")?;
    // Close the handle before rename on Windows. The destination belongs to
    // this writer, so no prior archive is replaced.
    let (file, archive) = placeholder.keep()?;
    drop(file);
    if let Err(error) = fs::rename(&path, &archive) {
        let _ = fs::remove_file(&archive);
        return Err(error).with_context(|| format!("failed to archive {}", path.display()));
    }
    Ok(Some(archive))
}

fn has_receipt(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => anyhow::bail!(
            "rehearsal receipt must be a regular file at {}",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Sync a private file, then atomically replace the current receipt.
pub fn save_rehearsal(state_dir: &Path, receipt: &RehearsalReceipt) -> Result<()> {
    fs::create_dir_all(state_dir)
        .with_context(|| format!("failed to create state dir {}", state_dir.display()))?;
    let path = rehearsal_path(state_dir);
    let mut tmp = tempfile::Builder::new()
        .prefix(".rehearsal-")
        .tempfile_in(state_dir)
        .with_context(|| format!("failed to prepare {}", path.display()))?;
    serde_json::to_writer_pretty(&mut tmp, receipt).context("failed to write rehearsal receipt")?;
    tmp.flush()?;
    super::file_sync::sync_all(tmp.as_file(), tmp.path())
        .with_context(|| format!("failed to sync {}", path.display()))?;
    tmp.persist(&path)
        .with_context(|| format!("failed to commit {}", path.display()))?;
    Ok(())
}

/// Load the rehearsal receipt, if any. `Ok(None)` when the file doesn't
/// exist — that's the common "no rehearsal run yet" case, not an error.
pub fn load_rehearsal(state_dir: &Path) -> Result<Option<RehearsalReceipt>> {
    let path = rehearsal_path(state_dir);
    if !has_receipt(&path)? {
        return Ok(None);
    }
    let mut s = String::new();
    File::open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?
        .read_to_string(&mut s)
        .with_context(|| format!("failed to read {}", path.display()))?;
    // A serde type error can contain arbitrary retained values. Report
    // location only, including in structured publication diagnostics.
    let receipt: RehearsalReceipt = serde_json::from_str(&s).map_err(|error| {
        anyhow::anyhow!(
            "failed to parse {} at line {}, column {}",
            path.display(),
            error.line(),
            error.column()
        )
    })?;
    Ok(Some(receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample() -> RehearsalReceipt {
        RehearsalReceipt {
            schema_version: CURRENT_REHEARSAL_VERSION.to_string(),
            plan_id: "abc123".to_string(),
            registry: "rehearsal".to_string(),
            passed: true,
            packages_attempted: 3,
            packages_published: 3,
            summary: "rehearsed 3 packages successfully".to_string(),
            started_at: Timestamp::now(),
            completed_at: Timestamp::now(),
        }
    }

    #[test]
    fn save_then_load_roundtrip() {
        let td = tempdir().expect("tempdir");
        let receipt = sample();
        save_rehearsal(td.path(), &receipt).expect("save");
        let loaded = load_rehearsal(td.path()).expect("load").expect("some");
        assert_eq!(loaded, receipt);
    }

    #[test]
    fn load_missing_file_returns_none() {
        let td = tempdir().expect("tempdir");
        assert!(load_rehearsal(td.path()).expect("load").is_none());
    }

    #[test]
    fn save_overwrites_existing() {
        let td = tempdir().expect("tempdir");
        let r1 = sample();
        save_rehearsal(td.path(), &r1).expect("save 1");
        let mut r2 = r1.clone();
        r2.passed = false;
        r2.summary = "rehearsal failed".into();
        save_rehearsal(td.path(), &r2).expect("save 2");
        let loaded = load_rehearsal(td.path()).expect("load").expect("some");
        assert_eq!(loaded, r2);
    }

    #[test]
    fn rehearsal_path_is_under_state_dir() {
        let p = rehearsal_path(Path::new("/tmp/x"));
        assert_eq!(p, Path::new("/tmp/x").join(REHEARSAL_FILE));
    }
}
