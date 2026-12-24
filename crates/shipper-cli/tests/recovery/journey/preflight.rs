//! A failed assessment exits zero too. Match each rendering to its own
//! workspace check and isolated evidence before proceeding in the simulator.
use super::*;

pub(super) fn check(cli: &Registry, source: &Path, plan: &str) -> Result<()> {
    let dir = source.join(".shipper");
    let ledger = source.parent().context("fixture root")?.join("audits");
    ensure!(!ledger.exists(), "fast checks ran Cargo verification");
    let mut expected = Vec::new();
    for exit in [23, 0] {
        let status = if exit == 0 { "passed" } else { "failed" };
        let verdict = if exit == 0 { "not_proven" } else { "failed" };
        let next = if exit == 0 {
            "publish"
        } else {
            "resolve_blockers"
        };
        let mut reason = String::new();
        for json in [true, false] {
            let before = evidence(&dir)?;
            let seen = cli.observations().len();
            let body = cli.assess(source, json, exit)?;
            let mut reads = cli.observations().split_off(seen);
            let mut lookups = PACKAGES
                .iter()
                .flat_map(|name| {
                    let path = format!("/api/v1/crates/{name}");
                    [(format!("{path}/0.1.0"), 404), (path, 404)]
                })
                .collect::<Vec<_>>();
            reads.sort_unstable();
            lookups.sort_unstable();
            ensure!(reads == lookups, "preflight lookups: {reads:?}");
            expected.push("publish --workspace --dry-run --registry journey");
            let calls = fs::read_to_string(&ledger)?;
            ensure!(
                calls.lines().eq(expected.iter().copied()),
                "dry runs: {calls}"
            );
            ensure!(cli.uploads()?.is_empty(), "preflight dispatched an upload");
            let mut added = evidence(&dir)?;
            for (file, bytes) in before {
                ensure!(
                    added.remove(&file) == Some(bytes),
                    "preflight changed {file:?}"
                );
            }
            ensure!(added.len() == 2, "unexpected files: {:?}", added.keys());
            let (audit, bytes) = added
                .iter()
                .find(|(name, _)| name.extension().is_some_and(|s| s == "jsonl"))
                .context("isolated preflight events")?;
            ensure!(audit.to_string_lossy().starts_with("preflight-only-"));
            let events = journal(bytes)?;
            let end = &events.last().context("assessment")?["event_type"];
            ensure!(end["type"] == "preflight_complete" && end["finishability"] == verdict);
            let verify = &events
                .iter()
                .find(|e| e["event_type"]["type"] == "preflight_workspace_verify")
                .context("workspace check")?["event_type"];
            ensure!(verify["status"] == status && verify["passed"] == (exit == 0));
            let (log, output) = added
                .iter()
                .find(|(name, _)| name.extension().is_some_and(|s| s == "txt"))
                .context("workspace verification output")?;
            let reference = format!("sidecar={};", dir.join(log).display());
            ensure!(
                verify["output"]
                    .as_str()
                    .context("check summary")?
                    .contains(&reference)
            );
            ensure!(
                std::str::from_utf8(output)?
                    .contains(&format!("workspace dry-run: exit_code={exit}"))
            );
            if json {
                let report: Value = serde_json::from_str(&body)?;
                let outcome = &report["outcome"];
                let action = &outcome["next_action"];
                ensure!(
                    report["schema_version"] == "shipper.preflight.v1"
                        && report["plan_id"] == plan
                        && report["token_detected"] == true
                        && report["finishability"] == verdict
                        && outcome["status"] == verdict
                        && outcome["publication_performed"] == false
                        && action["kind"] == next
                        && action["requires_confirmation"] == (exit == 0)
                        && action.get("command").is_none()
                        && report["dry_run_output"] == verify["output"],
                    "{report}"
                );
                let live = report["live_release_evidence"]
                    .as_array()
                    .context("live-release boundary")?;
                let keys = PACKAGES.map(|name| format!("{name}@0.1.0"));
                ensure!(
                    live.len() == 1
                        && live[0]["id"] == "registry_acceptance_visibility"
                        && live[0]["status"] == "pending_publish"
                        && live[0]["packages"] == serde_json::json!(keys),
                    "preflight cannot assert registry acceptance: {live:?}"
                );
                let packages = report["packages"]
                    .as_array()
                    .context("assessment packages")?;
                ensure!(packages.len() == 3);
                for (package, expected_name) in packages.iter().zip(PACKAGES) {
                    ensure!(
                        package["name"] == expected_name
                            && package["version"] == "0.1.0"
                            && package["is_new_crate"] == true
                            && package["already_published"] == false
                            && package["auth_type"] == "token"
                            && package["owners_query_status"] == "not_applicable"
                            && package["ownership_verified"] == false
                            && package["dry_run_status"] == status
                            && package["dry_run_passed"] == (exit == 0)
                    );
                }
                let failed = report["failed_checks"]
                    .as_array()
                    .context("blocking checks")?;
                ensure!(failed.len() == if exit == 0 { 0 } else { 3 });
                ensure!(report["gaps"][0]["id"] == "ownership_unverified");
                reason = action["reason"].as_str().context("next action")?.to_owned();
            } else {
                let label = if exit == 0 { "NOT PROVEN" } else { "FAILED" };
                ensure!(
                    body.contains(plan)
                        && body.contains(&format!("Finishability: {label}"))
                        && body.contains("no packages were published")
                        && body.contains(&format!("Next: {reason}"))
                        && body.contains("Ownership verified: 0")
                        && body.contains("acceptance and post-publish visibility are recorded during publish/resume")
                        && body.contains(if exit == 0 {
                            "Dry-run passed: 3"
                        } else {
                            "Dry-run passed: 0"
                        }),
                    "{body}"
                );
            }
        }
    }
    Ok(())
}
