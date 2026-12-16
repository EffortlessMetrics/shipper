//! A real process dies between the first accepted upload and its visibility
//! response. Transfer the untouched evidence to a new checkout on this host.
//! Linux owns the positive process-identity observation used by durable status.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use shipper_core::state::rebuild::{StateRebuildOptions, rebuild_state_from_events};

#[path = "journey/fixture.rs"]
mod fixture;
#[path = "journey/preflight.rs"]
mod preflight;
#[path = "journey/refusals.rs"]
mod refusals;
use fixture::{Registry, checkout, evidence, setup};
use refusals::{check_refusal, refusal_controls};

const PACKAGES: [&str; 3] = ["z-base", "mid", "a-app"];
const FIRST: &str = "publish -p z-base --registry journey";

fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn journal(bytes: &[u8]) -> Result<Vec<Value>> {
    std::str::from_utf8(bytes)?
        .lines()
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

fn ordered_events(events: &[Value], kind: &str) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["event_type"]["type"] == kind)
        .map(|event| event["package"].as_str().expect("event package").to_owned())
        .collect()
}

fn first_contact(cli: &Registry, source: &Path) -> Result<String> {
    let doctor = cli.json(source, &["doctor"])?;
    let human = cli.text(source, &["doctor"])?;
    ensure!(
        doctor["schema_version"] == "shipper.doctor.v1"
            && doctor["reports"][0]["registry"]["api_base"] == cli.url
            && doctor["summary"]["readiness"] == "incomplete"
            && doctor["summary"]["next_action"]["kind"] == "investigate_unknowns"
            && human.contains(&cli.url)
            && human.contains("Next: shipper doctor")
            && human.contains("write access is unverified"),
        "{doctor}\n{human}"
    );

    let plan = cli.json(source, &["plan"])?;
    let id = plan["plan_id"].as_str().context("plan identity")?;
    let human = cli.text(source, &["plan"])?;
    ensure!(
        plan["schema_version"] == "shipper.plan.v1"
            && plan["registry"]["name"] == "journey"
            && plan["registry"]["api_base"] == cli.url
            && plan["outcome"]["next_action"]["kind"] == "preflight"
            && plan["publishable_count"] == 3
            && plan["publish_levels"] == 3
            && human.contains(id)
            && human.contains("Next: run preflight"),
        "{plan}\n{human}"
    );
    for (index, name) in PACKAGES.iter().enumerate() {
        ensure!(
            plan["packages"][index]["name"] == *name && plan["packages"][index]["level"] == index
        );
        ensure!(human.contains(&format!("{}. {name}@0.1.0", index + 1)));
    }

    let args = [
        "--policy",
        "fast",
        "--verify-mode",
        "none",
        "--skip-ownership-check",
        "preflight",
        "--preflight-only",
    ];
    let assessment = cli.json(source, &args)?;
    let human = cli.text(source, &args)?;
    ensure!(
        assessment["schema_version"] == "shipper.preflight.v1"
            && assessment["plan_id"] == id
            && assessment["finishability"] == "not_proven"
            && assessment["outcome"]["next_action"]["kind"] == "investigate_unknowns"
            && human.contains(id)
            && human.contains("NOT PROVEN"),
        "{assessment}\n{human}"
    );
    let packages = assessment["packages"]
        .as_array()
        .context("preflight packages")?;
    ensure!(
        packages.len() == 3
            && packages.iter().all(|p| p["dry_run_status"] == "skipped"
                && p["owners_query_status"] == "skipped"
                && p["ownership_verified"] == false
                && p["already_published"] == false)
    );
    ensure!(
        cli.uploads()?.is_empty(),
        "a read-only step tried to publish"
    );
    preflight::check(cli, source, id)?;
    Ok(id.into())
}

fn durable(
    cli: &Registry,
    cwd: &Path,
    id: &str,
    status: &str,
    next: &str,
    safe: bool,
) -> Result<()> {
    let before = evidence(&cwd.join(".shipper"))?;
    let reads = cli.observations();
    let args = ["status", "--durable"];
    let report = cli.json(cwd, &args)?;
    let human = cli.text(cwd, &args)?;
    let outcome = &report["outcome"];
    ensure!(
        report["schema_version"] == "shipper.status.durable.v1"
            && outcome["plan_id"] == id
            && outcome["status"] == status
            && outcome["publication_performed"] == false
            && outcome["safe_to_resume"]["value"] == safe
            && outcome["next_action"]["kind"] == next,
        "{report}"
    );
    let answer = if safe { "yes" } else { "no" };
    ensure!(
        human.contains(&format!("Durable result: {status}"))
            && human.contains(id)
            && human.contains(&format!("Safe to resume: {answer}"))
            && human.contains(
                outcome["next_action"]["reason"]
                    .as_str()
                    .context("next step")?
            )
            && human.contains("events.jsonl")
            && human.contains("state.json"),
        "{human}"
    );
    ensure!(
        cli.observations() == reads && evidence(&cwd.join(".shipper"))? == before,
        "durable status queried the registry or changed the artifact"
    );
    Ok(())
}

fn live_checkpoint(cli: &Registry, source: &Path, id: &str) -> Result<()> {
    let state_dir = source.join(".shipper");
    let state = json_file(&state_dir.join("state.json"))?;
    let first = &state["packages"]["z-base@0.1.0"];
    ensure!(
        state["plan_id"] == id && first["state"]["state"] == "uploaded" && first["attempts"] == 1
    );
    for key in ["mid@0.1.0", "a-app@0.1.0"] {
        let pending = &state["packages"][key];
        ensure!(pending["state"]["state"] == "pending" && pending["attempts"] == 0);
    }
    let bytes = fs::read(state_dir.join("events.jsonl"))?;
    let events = journal(&bytes)?;
    let lifecycle: Vec<_> = events
        .iter()
        .filter(|ev| ev["package"] == "z-base@0.1.0")
        .map(|ev| ev["event_type"]["type"].as_str().expect("event kind"))
        .collect();
    ensure!(
        lifecycle
            == [
                "package_started",
                "package_attempted",
                "package_output",
                "package_uploaded",
                "readiness_started",
                "readiness_poll_scheduled"
            ],
        "{lifecycle:?}"
    );
    let scheduled = events.last().context("first visibility probe")?;
    ensure!(scheduled["event_type"]["attempt"] == 1);
    ensure!(ordered_events(&events, "execution_finished").is_empty());
    ensure!(!state_dir.join("receipt.json").exists() && cli.uploads()? == [FIRST]);
    durable(cli, source, id, "live", "status", false)?;

    let before = evidence(&state_dir)?;
    let reads = cli.observations();
    let refusal: Value = serde_json::from_str(&cli.refusal(source, &["publish"], true)?)?;
    ensure!(refusal["category"] == "state_conflict" && refusal["safe_to_rerun"]["value"] == false);
    let refusal = cli.refusal(source, &["resume"], true)?;
    check_refusal(
        &refusal,
        &state_dir,
        "state_conflict",
        "inspect_events",
        "publish admission was refused",
    )?;
    ensure!(cli.observations() == reads && evidence(&state_dir)? == before);
    let audit = cli.json(
        source,
        &[
            "--policy",
            "fast",
            "--verify-mode",
            "none",
            "--skip-ownership-check",
            "preflight",
            "--preflight-only",
        ],
    )?;
    ensure!(
        audit["plan_id"] == id
            && audit["finishability"] == "not_proven"
            && audit["packages"][0]["already_published"] == true
    );
    let mut after = evidence(&state_dir)?;
    for (path, content) in before {
        ensure!(
            after.remove(&path) == Some(content),
            "predecessor changed at {path:?}"
        );
    }
    ensure!(after.len() == 1);
    for (path, content) in after {
        ensure!(path.to_string_lossy().starts_with("preflight-only-"));
        let events = journal(&content)?;
        let end = &events.last().context("empty audit")?["event_type"];
        ensure!(
            end["type"] == "preflight_complete" && end["finishability"] == audit["finishability"]
        );
    }
    ensure!(cli.uploads()? == [FIRST]);
    Ok(())
}

fn verify_recovery(
    cli: &Registry,
    dest: &Path,
    plan: &str,
    commit: &str,
    prefix: &[u8],
    json: bool,
) -> Result<()> {
    let before = cli.observations().len();
    let receipt = if json {
        let report = cli.json(dest, &["resume"])?;
        ensure!(
            report["schema_version"] == "shipper.resume.v1"
                && report["plan_id"] == plan
                && report["published"] == 3
                && report["outcome"]["status"] == "success"
                && report["outcome"]["safe_to_resume"]["value"] == true
                && report["outcome"]["next_action"]["kind"] == "none_complete",
            "{report}"
        );
        let packages = report["packages"].as_array().context("resume packages")?;
        ensure!(packages.len() == PACKAGES.len());
        for (package, expected) in packages.iter().zip(PACKAGES) {
            ensure!(
                package["name"] == expected
                    && package["version"] == "0.1.0"
                    && package["state"] == "published"
                    && package["attempts"] == 1,
                "{package}"
            );
        }
        for kind in ["state", "events", "receipt"] {
            ensure!(
                report["artifacts"][kind]["exists"] == true,
                "missing {kind}"
            );
        }
        let receipt = json_file(&dest.join(".shipper/receipt.json"))?;
        ensure!(receipt == report["receipt"]);
        receipt
    } else {
        let text = cli.text(dest, &["resume"])?;
        ensure!(
            text.contains("Result: success")
                && text.contains(plan)
                && text.contains(&cli.url)
                && PACKAGES
                    .iter()
                    .all(|name| text.contains(&format!("{name}@0.1.0: Published (attempts=1,")))
                && text.contains("Safe to resume: yes")
                && text.contains("Next: resume completed the publish run")
                && text.contains("Evidence:")
                && text.contains("state.json")
                && text.contains("events.jsonl")
                && text.contains("receipt.json"),
            "{text}"
        );
        json_file(&dest.join(".shipper/receipt.json"))?
    };
    let records = cli.observations();
    let expected: Vec<_> = [
        ("z-base", 200),
        ("mid", 404),
        ("mid", 200),
        ("a-app", 404),
        ("a-app", 200),
    ]
    .map(|(name, status)| (format!("/api/v1/crates/{name}/0.1.0"), status))
    .into();
    ensure!(
        records[before..] == expected,
        "resume observations: {:?}",
        &records[before..]
    );
    let dir = dest.join(".shipper");
    let state = json_file(&dir.join("state.json"))?;
    ensure!(
        receipt["git_context"]["commit"] == commit
            && receipt["execution_result"] == "success"
            && receipt["plan_id"] == plan
            && state["plan_id"] == plan
            && receipt["registry"] == state["registry"]
            && receipt["registry"]["api_base"] == cli.url
    );
    let events = fs::read(dir.join("events.jsonl"))?;
    ensure!(
        events.starts_with(prefix),
        "resume replaced the predecessor journal"
    );
    let history = journal(&events)?;
    let expected_keys = PACKAGES.map(|name| format!("{name}@0.1.0"));
    for kind in ["package_attempted", "package_uploaded", "package_published"] {
        ensure!(
            ordered_events(&history, kind) == expected_keys,
            "{kind} diverged"
        );
    }
    ensure!(
        ordered_events(&history, "execution_started").len() == 2
            && ordered_events(&history, "execution_finished") == ["all"]
    );
    let registry = serde_json::from_value(receipt["registry"].clone())?;
    let rebuilt = rebuild_state_from_events(
        &dir.join("events.jsonl"),
        StateRebuildOptions::new(registry),
    )?;
    ensure!(rebuilt.plan_id == plan);
    let projection = serde_json::to_value(rebuilt)?;
    for document in [&state, &projection] {
        ensure!(
            document["packages"]
                .as_object()
                .context("projected packages")?
                .len()
                == 3
        );
        ensure!(
            document["attempt_history"]
                .as_array()
                .context("attempts")?
                .len()
                == 3
        );
    }
    ensure!(
        receipt["packages"]
            .as_array()
            .context("receipt packages")?
            .len()
            == 3
    );
    let status = cli.json(dest, &["status"])?;
    ensure!(status["plan_id"] == plan && status["outcome"]["status"] == "all_published");
    for (index, key) in expected_keys.iter().enumerate() {
        let name = PACKAGES[index];
        let evidence = &receipt["packages"][index];
        let live = &status["registries"][0]["packages"][index];
        ensure!(live["name"] == name && live["version"] == "0.1.0" && live["exists"] == true);
        ensure!(
            evidence["name"] == name
                && evidence["version"] == "0.1.0"
                && evidence["state"]["state"] == "published"
                && evidence["attempts"] == 1
        );
        for actual in [&state, &projection] {
            let attempt = &actual["attempt_history"][index];
            ensure!(
                attempt["package"] == name
                    && attempt["version"] == "0.1.0"
                    && attempt["attempt"] == 1
            );
            let package = &actual["packages"][key];
            ensure!(
                package["state"]["state"] == "published" && package["attempts"] == 1,
                "inconsistent projection for {key}: {package}"
            );
        }
    }
    let status_reads = cli.observations();
    let expected = PACKAGES.map(|name| (format!("/api/v1/crates/{name}/0.1.0"), 200));
    ensure!(
        status_reads[records.len()..] == expected,
        "final version lookups: {status_reads:?}"
    );
    durable(cli, dest, plan, "terminal", "none_complete", false)?;
    let summary = cli.text(dest, &["inspect-receipt"])?;
    ensure!(
        summary.contains(plan)
            && summary.contains("Execution result: success")
            && summary.contains(&cli.url)
            && PACKAGES.iter().all(|name| summary.contains(name)),
        "{summary}"
    );
    let archived = cli.inspect(dest, "inspect-receipt")?;
    ensure!(serde_json::from_slice::<Value>(&archived)? == receipt);
    ensure!(journal(&cli.inspect(dest, "inspect-events")?)?.starts_with(&history));
    ensure!(
        cli.observations() == status_reads,
        "inspection contacted the registry"
    );
    ensure!(
        cli.uploads()? == PACKAGES.map(|name| format!("publish -p {name} --registry journey")),
        "unexpected uploads: {:?}",
        cli.uploads()?
    );
    Ok(())
}

#[test]
#[serial_test::serial]
fn recover_after_process_loss_at_first_uploaded_checkpoint() -> Result<()> {
    recover(true)
}

// Each format gets its own checkout, registry, checkpoint and independent
// Cargo ledger. Replaying a completed run would miss the real resume path.
#[test]
#[serial_test::serial]
fn human_recovery_after_process_loss_at_first_uploaded_checkpoint() -> Result<()> {
    recover(false)
}

fn recover(json: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let source = root.join("source");
    let commit = setup(root)?;
    let mut cli = Registry::new(root)?;
    let id = first_contact(&cli, &source)?;
    cli.interrupt(&source, || live_checkpoint(&cli, &source, &id))?;
    durable(&cli, &source, &id, "interrupted", "resume", true)?;
    let retained = evidence(&source.join(".shipper"))?;
    let prefix = &retained[Path::new("events.jsonl")];
    if json {
        // The refusal controls already exercise both formats.
        refusal_controls(&cli, root, &commit)?;
    }
    let dest = checkout(root, "recovery", &commit)?;
    ensure!(evidence(&dest.join(".shipper"))? == retained);
    ensure!(cli.json(&dest, &["plan"])?["plan_id"] == id);
    let requests = cli.observations();
    let events = cli.text(&dest, &["inspect-events"])?;
    ensure!(
        events.contains("Event log:")
            && events.contains("package_uploaded")
            && events.contains("z-base@0.1.0")
    );
    ensure!(journal(&cli.inspect(&dest, "inspect-events")?)?.starts_with(&journal(prefix)?));
    for structured in [true, false] {
        let missing = cli.refusal(&dest, &["inspect-receipt"], structured)?;
        ensure!(
            missing.contains("no receipt at")
                && missing.contains("shipper inspect-events")
                && missing.contains("shipper status --durable")
        );
    }
    ensure!(cli.observations() == requests && evidence(&dest.join(".shipper"))? == retained);
    durable(&cli, &dest, &id, "interrupted", "resume", true)?;
    verify_recovery(&cli, &dest, &id, &commit, prefix, json)?;
    cli.finish()?;
    ensure!(evidence(&source.join(".shipper"))? == retained);
    Ok(())
}
