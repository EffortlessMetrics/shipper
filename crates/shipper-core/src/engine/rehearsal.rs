use std::{fs, path::Path};

use anyhow::{Context, Result, bail, ensure};

use crate::engine::Reporter;
use crate::plan::PlannedWorkspace;
use crate::state::{
    events,
    rehearsal::{CURRENT_REHEARSAL_VERSION, EXIT_ONLY_REHEARSAL_VERSION, RehearsalReceipt},
};
use crate::types::{EventType, PlannedPackage, RuntimeOptions};

/// Use the same metadata that selected the package. Examples and build
/// scripts can have crate type `bin` but are not installable binary targets.
pub(super) fn smoke_binaries(
    metadata: &cargo_metadata::Metadata,
    package: &PlannedPackage,
) -> Result<Vec<String>> {
    let member = metadata
        .workspace_packages()
        .into_iter()
        .find(|member| {
            member.manifest_path.as_std_path() == package.manifest_path
                && member.name == package.name
                && member.version.to_string() == package.version
        })
        .with_context(|| {
            format!(
                "smoke-install target '{}' does not match the planned workspace",
                package.name
            )
        })?;
    let binaries: Vec<_> = member
        .targets
        .iter()
        .filter(|target| target.is_bin())
        .map(|target| format!("{}{}", target.name, std::env::consts::EXE_SUFFIX))
        .collect();
    ensure!(
        !binaries.is_empty(),
        "smoke-install target '{}' has no binary target. Choose a package with a binary from the rehearsal plan",
        package.name
    );
    Ok(binaries)
}

/// Cargo can exit zero when required features exclude every binary.
/// Observe the disposable install tree without running staged code. The
/// plan-only API has no target names, so it checks the output type alone.
pub(super) fn verify_smoke_install(root: &Path, expected: Option<&[String]>) -> Result<()> {
    let bin = root.join("bin");
    for dir in [root, bin.as_path()] {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => bail!("expected a regular installation directory"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("no installed executable found. Check required features and binary targets")
            }
            Err(error) => {
                return Err(error).context("could not inspect the installation directory");
            }
        }
    }
    for entry in fs::read_dir(&bin).context("could not list installed executables")? {
        let entry = entry.context("could not inspect an installed entry")?;
        let name = entry.file_name();
        if let Some(names) = expected
            && !names.iter().any(|target| name == target.as_str())
        {
            continue;
        }
        let metadata = entry
            .metadata()
            .context("could not check the installed file")?;
        // DirEntry::metadata does not follow symlinks.
        if !metadata.is_file() || metadata.len() == 0 {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        #[cfg(windows)]
        if !entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(std::ffi::OsStr::new("exe")))
        {
            continue;
        }
        return Ok(());
    }
    bail!("no installed executable found. Check required features and binary targets")
}

/// Check the configured rehearsal for this plan against one snapshot.
/// Only the check under the publish reservation can authorize execution.
pub(crate) fn enforce_gate(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    state_dir: &Path,
    log: &events::EventLog,
    reporter: &mut dyn Reporter,
) -> Result<()> {
    let requested_install = opts.rehearsal_smoke_install.as_deref();
    ensure!(
        requested_install.is_none() || (opts.rehearsal_registry.is_some() && !opts.rehearsal_skip),
        "checking a smoke-install requires a rehearsal registry and its journal. Do not combine this check with --skip-rehearsal"
    );
    let Some(rehearsal_name) = opts.rehearsal_registry.as_deref() else {
        return Ok(());
    };

    ensure!(
        !rehearsal_name.trim().is_empty(),
        "a rehearsal requirement needs a nonempty staging registry name"
    );
    if opts.rehearsal_skip {
        reporter.warn(&format!(
            "--skip-rehearsal was set. Publishing without checking a passing rehearsal against '{rehearsal_name}'."
        ));
        return Ok(());
    }

    // The historical plan hash includes the API but not the Cargo name.
    // A live selection can change the upload target without changing that
    // hash. Reject a conflicting batch before its first target can start.
    ensure!(
        ws.plan.registry.name != rehearsal_name
            && (opts.registries.len() <= 1
                || opts.registries.iter().all(|r| r.name != rehearsal_name)),
        "the rehearsal registry must differ from every live Cargo target. Check --registry, the catalog selection and Cargo's mappings"
    );
    let receipt = crate::state::rehearsal::load_rehearsal(state_dir)
        .context("failed to read rehearsal receipt while enforcing hard gate")?;

    let rehearsal_path = crate::state::rehearsal::rehearsal_path(state_dir);

    let receipt = receipt.with_context(|| {
        let install = requested_install
            .map(|name| format!(" Include --smoke-install {name}."))
            .unwrap_or_default();
        format!(
            "rehearsal is required for '{rehearsal_name}' but no rehearsal receipt was found at {}. \
             Check the journal and staging registry. For a stopped or unfinished publication, \
             preserve its directory and locate the original proof. Do not rehearse over that run. \
             A fresh rehearsal uploads real packages. Only if approved and no publication is open, \
             use `shipper rehearse` with the live configuration for '{}', the same package selection, \
             --state-dir pointing to {} and '{rehearsal_name}' as the isolated target for \
             --registries and --rehearsal-registry.{install}",
            rehearsal_path.display(),
            ws.plan.registry.name,
            state_dir.display(),
        )
    })?;
    match receipt.schema_version.as_str() {
        CURRENT_REHEARSAL_VERSION => {}
        EXIT_ONLY_REHEARSAL_VERSION => ensure!(
            requested_install.is_none(),
            "a v1 rehearsal cannot prove an installed executable. Preserve the original evidence. Do not rehearse over an unfinished publication. Check staging before authorizing a new rehearsal with --smoke-install"
        ),
        _ => bail!(
            "unsupported rehearsal receipt schema. Preserve the receipt and check the generating Shipper version"
        ),
    }
    ensure!(
        receipt.registry == rehearsal_name,
        "rehearsal receipt is stale: it records a different rehearsal registry. Check the selected registry and evidence directory"
    );
    ensure!(
        receipt.plan_id == ws.plan.plan_id,
        "rehearsal receipt is stale: plan_id differs from the current plan {}. Check the workspace, package selection and target registry",
        ws.plan.plan_id
    );
    ensure!(
        receipt.passed,
        "rehearsal against '{rehearsal_name}' did NOT pass. Inspect the rehearsal journal and check which versions are already visible before acting"
    );
    ensure!(
        receipt.packages_published == ws.plan.packages.len()
            && receipt.packages_attempted == receipt.packages_published,
        "rehearsal receipt package counts do not match the current plan. Preserve the receipt and check the journal"
    );
    verify_latest_run(ws, log, &receipt, requested_install)?;

    reporter.info(&format!(
        "rehearsal gate: passing receipt found ({} packages against '{}', plan_id {})",
        receipt.packages_published, receipt.registry, receipt.plan_id
    ));
    Ok(())
}

/// A transferred receipt can stand alone. When its journal is present, an
/// older pass cannot overrule a later start, failure, or missing completion.
/// Use append order even when the wall clock moved backwards.
fn verify_latest_run(
    ws: &PlannedWorkspace,
    log: &events::EventLog,
    receipt: &RehearsalReceipt,
    requested_install: Option<&str>,
) -> Result<()> {
    let records = log.all_events();
    let latest = records
        .iter()
        .rposition(|event| matches!(event.event_type, EventType::RehearsalStarted { .. }));
    let mut expected = ws.plan.packages.iter();
    let mut install_started = None;
    let mut installed = None;
    let mut complete = false;
    let mismatch = "rehearsal receipt disagrees with the latest journal evidence. Preserve the files and check the staging registry before acting";
    for event in records.iter().skip(latest.unwrap_or(0)) {
        match &event.event_type {
            EventType::RehearsalStarted {
                registry,
                plan_id,
                package_count,
            } => {
                // Earlier v1 writers sampled the start times separately.
                // Only the completion timestamp is shared with the receipt.
                ensure!(
                    registry == &receipt.registry
                        && plan_id == &receipt.plan_id
                        && *package_count == receipt.packages_attempted,
                    "{mismatch}"
                );
            }
            EventType::RehearsalPackagePublished { name, version, .. } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && expected
                            .next()
                            .is_some_and(|p| p.name == *name && p.version == *version),
                    "{mismatch}"
                );
            }
            EventType::RehearsalSmokeCheckStarted {
                name,
                version,
                registry,
            } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && expected.len() == 0
                        && registry == &receipt.registry
                        && install_started.is_none()
                        && ws
                            .plan
                            .packages
                            .iter()
                            .any(|p| p.name == *name && p.version == *version),
                    "{mismatch}"
                );
                install_started = Some((name, version));
            }
            EventType::RehearsalSmokeCheckSucceeded { name, version, .. } => {
                ensure!(
                    !complete && installed.is_none() && install_started == Some((name, version)),
                    "{mismatch}"
                );
                installed = Some(name.as_str());
            }
            EventType::RehearsalPackageFailed { .. }
            | EventType::RehearsalSmokeCheckFailed { .. } => bail!("{mismatch}"),
            EventType::RehearsalComplete {
                passed,
                registry,
                plan_id,
                ..
            } => {
                ensure!(
                    latest.is_some()
                        && !complete
                        && *passed
                        && expected.len() == 0
                        && registry == &receipt.registry
                        && plan_id == &receipt.plan_id
                        && event.timestamp == receipt.completed_at
                        && install_started.is_some() == installed.is_some(),
                    "{mismatch}"
                );
                complete = true;
            }
            _ => {}
        }
    }
    ensure!(latest.is_none() || complete, "{mismatch}");
    if let Some(name) = requested_install {
        ensure!(
            installed == Some(name),
            "no matching smoke-install success for '{name}' in the latest rehearsal. Check the retained journal and rehearsal plan"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_requires_an_installed_executable_and_matches_any_declared_binary() {
        let root = tempfile::tempdir().unwrap();
        let names = ["gated", "renamed"].map(|s| format!("{s}{}", std::env::consts::EXE_SUFFIX));
        let verify = || verify_smoke_install(root.path(), Some(&names));
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let installed = bin.join(&names[1]);
        fs::write(&installed, b"").unwrap();
        assert!(verify().is_err());
        fs::write(&installed, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(verify().is_err());
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();
        }
        verify().unwrap();
        verify_smoke_install(root.path(), None).unwrap();
        assert!(verify_smoke_install(root.path(), Some(&names[..1])).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn linked_file_or_bin_directory_cannot_stand_in_for_a_smoke_install() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let other = root.path().join("other");
        fs::create_dir(&other).unwrap();
        let file = other.join("tool");
        fs::write(&file, b"fixture").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&other, &bin).unwrap();
        assert!(verify_smoke_install(root.path(), None).is_err());
        fs::remove_file(&bin).unwrap();
        fs::create_dir(&bin).unwrap();
        symlink(&file, bin.join("tool")).unwrap();
        assert!(verify_smoke_install(root.path(), None).is_err());
    }
}
