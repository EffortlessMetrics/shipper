//! Per-package preflight: registry probes, regime stamping, factual check evidence.

use anyhow::Result;
use jiff::Timestamp;

use crate::engine::Reporter;
use crate::plan::PlannedWorkspace;
use crate::registry::RegistryClient;
use crate::runtime::policy::PolicyEffects;
use crate::state::events;
use crate::types::{
    AuthType, EventType, PreflightCheckStatus, PreflightPackage, PublishEvent, PublishRegime,
    RuntimeOptions, VerifyMode,
};

use super::dry_run::DryRunOutcome;

pub(in crate::engine) struct PackageCheckOutcome {
    pub packages: Vec<PreflightPackage>,
    pub any_ownership_unverified: bool,
}

#[allow(clippy::too_many_arguments)]
pub(in crate::engine) fn check_packages(
    ws: &mut PlannedWorkspace,
    opts: &RuntimeOptions,
    effects: &PolicyEffects,
    reg: &RegistryClient,
    token: Option<&str>,
    token_detected: bool,
    auth_type: &Option<AuthType>,
    dry_run: &DryRunOutcome,
    event_log: &mut events::EventLog,
    reporter: &mut dyn Reporter,
) -> Result<PackageCheckOutcome> {
    reporter.info("checking packages against registry...");
    let mut packages: Vec<PreflightPackage> = Vec::new();
    let mut any_ownership_unverified = false;

    for p in ws.plan.packages.iter_mut() {
        let already_published = reg.version_exists(&p.name, &p.version)?;
        let is_new_crate = reg.check_new_crate(&p.name)?;

        // #106 PR 1: stamp the detected regime onto the plan so the
        // publish retry loop can consume it without re-querying the
        // registry. Classification is based purely on registry
        // presence here; finer-grained variants (e.g. Patch) can be
        // layered on in later PRs without breaking this contract.
        p.regime = Some(if is_new_crate {
            PublishRegime::FirstPublish
        } else {
            PublishRegime::Update
        });

        if is_new_crate {
            event_log.record(PublishEvent {
                timestamp: Timestamp::now(),
                event_type: EventType::PreflightNewCrateDetected {
                    crate_name: p.name.clone(),
                },
                package: format!("{}@{}", p.name, p.version),
            });
        }

        let (dry_run_status, dry_run_output) =
            dry_run_for_package(&p.name, opts.verify_mode, effects.run_dry_run, dry_run);

        let owners_query_status = query_owners(
            p.name.as_str(),
            is_new_crate,
            effects,
            reg,
            token,
            token_detected,
            reporter,
        )?;
        // Public enumeration is useful evidence, but cannot establish the
        // credential actor, package scope, or authority to publish.
        let ownership_verified = false;

        event_log.record(PublishEvent {
            timestamp: Timestamp::now(),
            event_type: EventType::PreflightOwnershipCheck {
                crate_name: p.name.clone(),
                owners_query_status,
                verified: ownership_verified,
            },
            package: format!("{}@{}", p.name, p.version),
        });

        if !ownership_verified {
            any_ownership_unverified = true;
        }

        packages.push(PreflightPackage {
            name: p.name.clone(),
            version: p.version.clone(),
            already_published,
            is_new_crate,
            auth_type: auth_type.clone(),
            ownership_verified,
            owners_query_status,
            dry_run_passed: dry_run_status.is_passed(),
            dry_run_status,
            dry_run_output,
        });
    }

    Ok(PackageCheckOutcome {
        packages,
        any_ownership_unverified,
    })
}

fn dry_run_for_package(
    name: &str,
    mode: VerifyMode,
    run_dry_run: bool,
    dry_run: &DryRunOutcome,
) -> (PreflightCheckStatus, Option<String>) {
    if !run_dry_run || mode == VerifyMode::None {
        (
            PreflightCheckStatus::Skipped,
            Some(dry_run.workspace_output.clone()),
        )
    } else if mode == VerifyMode::Package {
        dry_run
            .per_package
            .get(name)
            .cloned()
            .unwrap_or((PreflightCheckStatus::Unknown, None))
    } else {
        (
            dry_run.workspace_status,
            Some(dry_run.workspace_output.clone()),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn query_owners(
    name: &str,
    is_new_crate: bool,
    effects: &PolicyEffects,
    reg: &RegistryClient,
    token: Option<&str>,
    token_detected: bool,
    reporter: &mut dyn Reporter,
) -> Result<PreflightCheckStatus> {
    if !effects.check_ownership {
        return Ok(PreflightCheckStatus::Skipped);
    }
    if is_new_crate {
        reporter.info(&format!("{name}: new crate, no owners query is applicable"));
        return Ok(PreflightCheckStatus::NotApplicable);
    }
    if !token_detected {
        return Ok(PreflightCheckStatus::Skipped);
    }
    let Some(token) = token else {
        return Ok(PreflightCheckStatus::Skipped);
    };

    if effects.strict_ownership {
        // Strict mode requires a successful query, not an invented authority proof.
        reg.list_owners(name, token)?;
        Ok(PreflightCheckStatus::Passed)
    } else {
        match reg.list_owners(name, token) {
            Ok(_) => Ok(PreflightCheckStatus::Passed),
            Err(_) => {
                reporter.warn(&format!(
                    "owners query failed for {name}; publish authority remains unverified (non-strict mode)"
                ));
                Ok(PreflightCheckStatus::Failed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn absent_package_result_is_unknown_even_when_workspace_verification_passed() {
        let dry_run = DryRunOutcome {
            workspace_status: PreflightCheckStatus::Passed,
            workspace_output: "successful workspace summary".to_string(),
            per_package: BTreeMap::from([(
                "checked".to_string(),
                (PreflightCheckStatus::Passed, None),
            )]),
        };
        assert_eq!(
            dry_run_for_package("missing", VerifyMode::Package, true, &dry_run),
            (PreflightCheckStatus::Unknown, None)
        );
        assert_eq!(
            dry_run_for_package("checked", VerifyMode::Package, true, &dry_run).0,
            PreflightCheckStatus::Passed
        );
    }

    #[test]
    fn intentional_skip_is_neither_passed_nor_failed() {
        let dry_run = DryRunOutcome {
            workspace_status: PreflightCheckStatus::Failed,
            workspace_output: "not executed under current policy".to_string(),
            per_package: BTreeMap::new(),
        };
        for (mode, run) in [
            (VerifyMode::None, true),
            (VerifyMode::Workspace, false),
            (VerifyMode::Package, false),
        ] {
            assert_eq!(
                dry_run_for_package("demo", mode, run, &dry_run).0,
                PreflightCheckStatus::Skipped
            );
        }
        assert_eq!(
            dry_run_for_package("demo", VerifyMode::Workspace, true, &dry_run).0,
            PreflightCheckStatus::Failed
        );
    }
}
