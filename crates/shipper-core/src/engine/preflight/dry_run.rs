//! Workspace- and package-scope dry-run verification for preflight.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use crate::cargo;
use crate::engine::Reporter;
use crate::plan::PlannedWorkspace;
use crate::runtime::policy::PolicyEffects;
use crate::types::{PreflightCheckStatus, RuntimeOptions, VerifyMode};

/// Combined result of the workspace and per-package dry-run phases.
///
/// `workspace_status` / `workspace_output` represent the workspace-level
/// dry-run when `VerifyMode::Workspace` is active (or a synthesized
/// "skipped" summary otherwise). `per_package` is populated only when
/// `VerifyMode::Package` is active.
pub(in crate::engine) struct DryRunOutcome {
    pub workspace_status: PreflightCheckStatus,
    pub workspace_output: String,
    pub per_package: BTreeMap<String, (PreflightCheckStatus, Option<String>)>,
}

pub(in crate::engine) fn execute(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    effects: &PolicyEffects,
    state_dir: &Path,
    events_path: &Path,
    reporter: &mut dyn Reporter,
) -> DryRunOutcome {
    let (workspace_status, workspace_output) =
        workspace_dry_run(ws, opts, effects, state_dir, events_path, reporter);

    let per_package = per_package_dry_run(ws, opts, effects, reporter);

    DryRunOutcome {
        workspace_status,
        workspace_output,
        per_package,
    }
}

fn workspace_dry_run(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    effects: &PolicyEffects,
    state_dir: &Path,
    events_path: &Path,
    reporter: &mut dyn Reporter,
) -> (PreflightCheckStatus, String) {
    // Event-payload handling (#92): the raw dry-run stderr is cargo's
    // human-facing log with embedded ANSI escapes - historically ~2KB per
    // event and not useful in a structured log. We now:
    //   1. Strip ANSI from the full captured output,
    //   2. Write the full stripped output to a sidecar at
    //      <state_dir>/preflight_workspace_verify.txt or a session file,
    //   3. Put only a short summary (exit_code + last ~200 chars tail) into
    //      the event's `output` field, preserving the field shape for
    //      backward compatibility.
    let workspace_root = &ws.workspace_root;
    if effects.run_dry_run && opts.verify_mode == VerifyMode::Workspace {
        reporter.info("running workspace dry-run verification...");
        let dry_run_result = cargo::cargo_publish_dry_run_workspace(
            workspace_root,
            &ws.plan.registry.name,
            opts.allow_dirty,
            // The sidecar retains both sanitized streams. Limit only the event summary below.
            usize::MAX,
        );
        match &dry_run_result {
            Ok(output) => {
                let status = if output.exit_code == 0 {
                    PreflightCheckStatus::Passed
                } else {
                    PreflightCheckStatus::Failed
                };
                let full_stripped = format!(
                    "workspace dry-run: exit_code={}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
                    output.exit_code,
                    shipper_output_sanitizer::strip_ansi(&output.stdout_tail),
                    shipper_output_sanitizer::strip_ansi(&output.stderr_tail),
                );
                let sidecar = match write_evidence(state_dir, events_path, &full_stripped) {
                    Ok(path) => path.display().to_string(),
                    Err(error) => {
                        reporter.warn(&format!(
                            "failed to write preflight workspace-verify sidecar: {error}"
                        ));
                        "unavailable".to_string()
                    }
                };
                // Slim summary for the event log: exit code + tail of
                // ANSI-stripped stderr (the interesting signal).
                let tail_summary = shipper_output_sanitizer::tail_lines(
                    &shipper_output_sanitizer::strip_ansi(&output.stderr_tail),
                    6,
                );
                let summary = format!(
                    "workspace dry-run: exit_code={}; sidecar={}; sidecar_bytes={}; stderr_tail_summary={:?}",
                    output.exit_code,
                    sidecar,
                    full_stripped.len(),
                    tail_summary
                );
                (status, summary)
            }
            Err(err) => (
                PreflightCheckStatus::Failed,
                format!("workspace dry-run failed: {err:#}"),
            ),
        }
    } else if !effects.run_dry_run || opts.verify_mode == VerifyMode::None {
        reporter.info("skipping dry-run (policy, --no-verify, or verify_mode=none)");
        (
            PreflightCheckStatus::Skipped,
            "workspace dry-run skipped (policy, --no-verify, or verify_mode=none)".to_string(),
        )
    } else {
        // Package mode - handled per-package below
        (
            PreflightCheckStatus::NotApplicable,
            "workspace dry-run skipped (verify_mode=package)".to_string(),
        )
    }
}

// The release validator expects the conventional name on a fresh checkout.
// Never truncate an earlier assessment, even if two audits race to write it.
fn write_evidence(
    state_dir: &Path,
    events: &Path,
    text: &str,
) -> std::io::Result<std::path::PathBuf> {
    let mut path = state_dir.join("preflight_workspace_verify.txt");
    let mut file = std::fs::File::create_new(&path).or_else(|error| {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        path = if events == crate::state::events::events_path(state_dir) {
            super::session_events_path(state_dir).with_extension("txt")
        } else {
            events.with_extension("txt")
        };
        std::fs::File::create_new(&path)
    })?;
    file.write_all(text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
#[test]
fn preflight_workspace_evidence_preserves_the_original_dry_run() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let events = super::session_events_path(dir.path());
    let original = write_evidence(dir.path(), &events, "release")?;
    let diagnostic = write_evidence(dir.path(), &events, "assessment")?;
    assert_eq!(original, dir.path().join("preflight_workspace_verify.txt"));
    assert_eq!(diagnostic, events.with_extension("txt"));
    assert!(write_evidence(dir.path(), &events, "collision").is_err());
    assert_eq!(std::fs::read_to_string(original)?, "release");
    assert_eq!(std::fs::read_to_string(diagnostic)?, "assessment");
    Ok(())
}

fn per_package_dry_run(
    ws: &PlannedWorkspace,
    opts: &RuntimeOptions,
    effects: &PolicyEffects,
    reporter: &mut dyn Reporter,
) -> BTreeMap<String, (PreflightCheckStatus, Option<String>)> {
    if effects.run_dry_run && opts.verify_mode == VerifyMode::Package {
        reporter.info("running per-package dry-run verification...");
        let mut results = BTreeMap::new();
        for p in &ws.plan.packages {
            let result = cargo::cargo_publish_dry_run_package(
                &ws.workspace_root,
                &p.name,
                &ws.plan.registry.name,
                opts.allow_dirty,
                opts.output_lines,
            );
            let (status, output) = match &result {
                Ok(out) => (
                    if out.exit_code == 0 {
                        PreflightCheckStatus::Passed
                    } else {
                        PreflightCheckStatus::Failed
                    },
                    Some(format!(
                        "exit_code={}; stdout_tail={:?}; stderr_tail={:?}",
                        out.exit_code, out.stdout_tail, out.stderr_tail
                    )),
                ),
                Err(e) => (
                    PreflightCheckStatus::Failed,
                    Some(format!("dry-run failed: {e:#}")),
                ),
            };
            if status == PreflightCheckStatus::Failed {
                reporter.warn(&format!("{}@{}: dry-run failed", p.name, p.version));
            }
            results.insert(p.name.clone(), (status, output));
        }
        results
    } else {
        BTreeMap::new()
    }
}
