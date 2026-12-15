//! Gate this repository's release train on the report, not just the CLI exit.
//! The CLI can successfully report a failed or inconclusive assessment.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use sha2::{Digest, Sha256};

use super::{EXPECTED_PUBLISHABLE_PACKAGES, ReleaseIdentity, validate_identity};

#[derive(Deserialize, PartialEq)]
struct Outcome {
    status: String,
    publication_performed: bool,
}

#[derive(Deserialize, PartialEq)]
struct Registry {
    name: String,
    api_base: String,
    index_base: Option<String>,
}

#[derive(Deserialize, PartialEq)]
struct Plan {
    schema_version: String,
    outcome: Outcome,
    plan_id: String,
    registry: Registry,
    publishable_count: usize,
    packages: Vec<Planned>,
}

#[derive(Deserialize, PartialEq)]
struct Planned {
    order: usize,
    name: String,
    version: String,
    dependencies: Vec<String>,
}

#[derive(Deserialize)]
struct Report {
    schema_version: String,
    outcome: Outcome,
    plan_id: String,
    finishability: String,
    token_detected: bool,
    dry_run_output: String,
    failed_checks: Vec<IgnoredAny>,
    proofs: Vec<EvidenceItem>,
    gaps: Vec<EvidenceItem>,
    packages: Vec<Checked>,
}

#[derive(Deserialize)]
struct EvidenceItem {
    id: String,
    status: String,
    packages: Vec<String>,
}

#[derive(Deserialize)]
struct Checked {
    name: String,
    version: String,
    auth_type: String,
    ownership_verified: bool,
    owners_query_status: String,
    dry_run_passed: bool,
    dry_run_status: String,
    dry_run_output: String,
    is_new_crate: bool,
    already_published: bool,
}

fn read<T: DeserializeOwned>(directory: &Path, name: &str) -> Result<T> {
    let bytes = fs::read(directory.join(name)).with_context(|| format!("cannot read {name}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("invalid {name}"))
}

fn approved_plan(directory: &Path) -> Result<(Plan, ReleaseIdentity)> {
    let identity: ReleaseIdentity = read(directory, "release-identity.json")?;
    let plan: Plan = read(directory, "plan.txt")?;
    validate_identity(&identity)?;

    ensure!(
        plan.schema_version == "shipper.plan.v1"
            && plan.plan_id.len() == 64
            && plan.plan_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            && plan.registry.name == identity.registry
            && plan.registry.api_base == "https://crates.io"
            && matches!(
                plan.registry.index_base.as_deref(),
                None | Some("https://index.crates.io")
            )
            && plan.outcome.status == "planned"
            && !plan.outcome.publication_performed,
        "expected an approved, non-publishing crates.io plan"
    );
    let mut remaining: BTreeSet<_> = EXPECTED_PUBLISHABLE_PACKAGES.iter().copied().collect();
    ensure!(
        plan.publishable_count == remaining.len() && plan.packages.len() == remaining.len(),
        "release plan package count differs from the approved workspace"
    );
    // Match shipper-core's compute_plan_id. A consistently reordered plan
    // and preflight must not borrow a different train's durable identity.
    let mut digest = Sha256::new();
    digest.update(plan.registry.api_base.as_bytes());
    digest.update(b"\n");
    for (index, planned) in plan.packages.iter().enumerate() {
        ensure!(
            planned.order == index + 1
                && remaining.remove(planned.name.as_str())
                && planned.version == identity.approved_version,
            "release plan contains an invalid position, name or version"
        );
        digest.update(format!("{}@{}\n", planned.name, planned.version));
    }
    ensure!(
        plan.plan_id == hex::encode(digest.finalize()),
        "plan ID does not bind the approved registry and package order"
    );
    let approved = std::env::var("APPROVED_PREFLIGHT_PLAN_ID")
        .context("missing independently approved preflight plan ID")?;
    ensure!(
        plan.plan_id == approved,
        "release plan differs from the independently approved plan ID"
    );
    Ok((plan, identity))
}

pub(crate) fn verify_plan(directory: &Path) -> Result<()> {
    let (plan, _) = approved_plan(directory)?;
    println!(
        "Verified crates.io plan for {} packages",
        plan.publishable_count
    );
    Ok(())
}

pub(crate) fn verify(
    directory: &Path,
    current_plan: Option<&Path>,
    recovery_dir: Option<&Path>,
) -> Result<()> {
    let (plan, identity) = approved_plan(directory)?;
    if let Some(path) = current_plan {
        // Paths and human-readable ordering explanations vary across runners.
        // The package sequence and workspace dependency edges must agree.
        let current: Plan = serde_json::from_slice(&fs::read(path)?)
            .context("invalid plan from the approved checkout")?;
        ensure!(
            current == plan,
            "retained plan differs from the approved checkout"
        );
    }
    verify_report(directory, &plan, &identity, None)?;
    if let Some(fresh) = recovery_dir {
        let state: Checkpoint = read(directory, "state.json")?;
        ensure!(
            state.plan_id == plan.plan_id && state.packages.len() == plan.packages.len(),
            "incomplete or mismatched recovery checkpoint"
        );
        let status: serde_json::Value = read(fresh, "status.json")?;
        let outcome = &status["outcome"];
        ensure!(
            status["schema_version"] == "shipper.status.durable.v1"
                && outcome["plan_id"] == plan.plan_id
                && outcome["publication_performed"] == false
                && outcome["safe_to_resume"]["value"] == true
                && outcome["next_action"]["kind"] == "resume"
                && ((outcome["status"] == "interrupted"
                    && outcome.get("execution_result").is_none())
                    || (outcome["status"] == "terminal"
                        && matches!(
                            outcome["execution_result"].as_str(),
                            Some("partial_failure" | "complete_failure")
                        ))),
            "checkpoint does not support a safe resume"
        );
        verify_report(fresh, &plan, &identity, Some(&state))?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Checkpoint {
    plan_id: String,
    packages: std::collections::BTreeMap<String, Progress>,
}

#[derive(Deserialize)]
struct Progress {
    name: String,
    version: String,
    state: Disposition,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Disposition {
    Published,
    Skipped,
    Pending,
    Uploaded,
    Failed { class: String },
}

fn verify_report(
    directory: &Path,
    plan: &Plan,
    identity: &ReleaseIdentity,
    checkpoint: Option<&Checkpoint>,
) -> Result<()> {
    let report: Report = read(directory, "preflight.json")?;
    ensure!(
        report.schema_version == "shipper.preflight.v1"
            && report.plan_id == plan.plan_id
            && report.outcome.status == report.finishability
            && !report.outcome.publication_performed
            && report.token_detected
            && report.failed_checks.is_empty(),
        "preflight did not satisfy the current plan. Inspect preflight.json before proceeding"
    );

    let packages = plan
        .packages
        .iter()
        .map(|p| format!("{}@{}", p.name, p.version))
        .collect::<Vec<_>>();
    let authority_gap = identity.preflight_authority_policy == "public_owners_unverified"
        && report.finishability == "not_proven"
        && report.gaps.len() == 1
        && exact_evidence(
            &report.gaps,
            "ownership_unverified",
            "not_proven",
            &packages,
        );
    let proven = identity.preflight_authority_policy == "require_proven"
        && report.finishability == "proven"
        && report.gaps.is_empty();
    ensure!(
        proven || authority_gap,
        "preflight authority gap has no matching protected approval, or contains other gaps"
    );
    ensure!(
        exact_evidence(&report.proofs, "local_dry_run", "passed", &packages)
            && exact_evidence(
                &report.proofs,
                "registry_version_checks",
                "completed",
                &packages
            )
            && exact_evidence(&report.proofs, "owners_query", "completed", &packages)
            && report.proofs.iter().all(|item| match item.id.as_str() {
                "local_dry_run" | "registry_version_checks" | "owners_query" => true,
                "registry_pacing_estimate" =>
                    item.status == "completed" && item.packages.is_empty(),
                _ => false,
            })
            && report
                .proofs
                .iter()
                .filter(|item| item.id == "registry_pacing_estimate")
                .count()
                <= 1,
        "missing or contradictory preflight check evidence"
    );

    ensure!(
        report.packages.len() == plan.publishable_count,
        "expected a complete report"
    );
    let expected_workspace_bytes = retained_workspace_bytes(&report.dry_run_output)
        .context("missing successful workspace transcript reference or byte length")?;
    let mut remaining = false;
    for (planned, checked) in plan.packages.iter().zip(&report.packages) {
        ensure!(
            checked.name == planned.name && checked.version == planned.version,
            "preflight package identity or order differs from the approved train"
        );
        ensure!(
            checked.dry_run_output == report.dry_run_output,
            "inconsistent workspace dry-run evidence for {}",
            planned.name
        );
        ensure!(
            checked.dry_run_passed
                && checked.dry_run_status == "passed"
                && checked.auth_type == "token"
                && !checked.is_new_crate
                && checked.owners_query_status == "passed"
                && checked.ownership_verified != authority_gap,
            "missing dry-run or existing-crate evidence for {}",
            planned.name
        );
        if let Some(state) = checkpoint {
            let key = format!("{}@{}", planned.name, planned.version);
            let progress = state
                .packages
                .get(&key)
                .context("missing recovery package")?;
            ensure!(
                progress.name == planned.name && progress.version == planned.version,
                "wrong recovery package identity"
            );
            match &progress.state {
                Disposition::Published | Disposition::Skipped => {
                    ensure!(
                        checked.already_published,
                        "completed version is no longer visible for {key}"
                    );
                    continue;
                }
                // Only the durable reader can establish acknowledgement. Either
                // observation is safe for visibility-only continuation.
                Disposition::Uploaded => (),
                Disposition::Failed { class } if class == "ambiguous" => (),
                Disposition::Failed { class } => ensure!(
                    class == "retryable" && !checked.already_published,
                    "unsafe retry for {key}"
                ),
                Disposition::Pending => ensure!(
                    !checked.already_published,
                    "unexpected visible pending version for {key}"
                ),
            }
            remaining = true;
        } else {
            ensure!(
                !checked.already_published,
                "version already published for {}. Inspect the prior release before recovery",
                planned.name
            );
        }
    }
    ensure!(
        checkpoint.is_none() || remaining,
        "recovery has no remaining work"
    );

    // Require the actual workspace transcript as well as typed per-package status.
    let evidence = fs::read_to_string(directory.join("preflight_workspace_verify.txt"))
        .context("workspace dry-run evidence is missing")?;
    ensure!(
        evidence.len() == expected_workspace_bytes && complete_workspace_transcript(&evidence),
        "workspace dry-run did not succeed or its transcript is incomplete"
    );
    println!(
        "Release preflight accepted for all {} planned updates; authority policy: {}",
        plan.publishable_count, identity.preflight_authority_policy
    );
    Ok(())
}

fn retained_workspace_bytes(summary: &str) -> Option<usize> {
    let (sidecar, rest) = summary
        .strip_prefix("workspace dry-run: exit_code=0; sidecar=")?
        .split_once("; sidecar_bytes=")?;
    let (bytes, tail) = rest.split_once("; stderr_tail_summary=")?;
    // A checkpoint may move between checkouts or operating systems. Read only
    // the retained local file; its reported prior directory is not authority.
    if tail.is_empty()
        || sidecar.rsplit(['/', '\\']).next() != Some("preflight_workspace_verify.txt")
        || bytes.is_empty()
        || !bytes.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    bytes.parse().ok()
}

fn complete_workspace_transcript(evidence: &str) -> bool {
    evidence
        .strip_prefix("workspace dry-run: exit_code=0\n\n--- stdout ---\n")
        .and_then(|body| body.split_once("\n\n--- stderr ---\n"))
        .is_some_and(|(_, stderr)| stderr.ends_with('\n'))
}

fn exact_evidence(items: &[EvidenceItem], id: &str, status: &str, packages: &[String]) -> bool {
    let mut matching = items.iter().filter(|item| item.id == id);
    matches!(matching.next(), Some(item) if item.status == status && item.packages == packages)
        && matching.next().is_none()
}
