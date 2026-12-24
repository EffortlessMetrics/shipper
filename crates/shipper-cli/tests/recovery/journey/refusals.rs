//! Refusals on copies of the retained checkpoint.
use super::*;
use std::sync::atomic::Ordering;

// Parse all of stderr. A human error containing the right words must
// fail this check, as must a JSON fragment mixed with progress messages.
pub(super) fn check_refusal(
    stderr: &str,
    dir: &Path,
    category: &str,
    kind: &str,
    cause: &str,
) -> Result<Value> {
    let report: Value =
        serde_json::from_str(stderr).context("expected a single resume error document")?;
    ensure!(
        report["schema_version"] == "shipper.resume.error.v1"
            && report["command"] == "resume"
            && report["status"] == "failed"
            && report["category"] == category
            && report["safe_to_resume"]["value"] == false
            && report["next_action"]["kind"] == kind
            && report["next_action"].get("command").is_none()
            && report.get("receipt").is_none()
            && report["detail"]
                .as_str()
                .context("reason for refusal")?
                .contains(cause),
        "{report}"
    );
    let expected = ["state.json", "events.jsonl"].map(|file| dir.join(file).display().to_string());
    ensure!(
        report["evidence"] == serde_json::json!(expected),
        "{report}"
    );
    Ok(report)
}

fn check_human_refusal(text: &str, error: &Value, cause: &str) -> Result<()> {
    let next = error["next_action"]["reason"]
        .as_str()
        .context("next action")?;
    ensure!(
        text.contains(cause)
            && text.contains("Safe to resume: no")
            && text.contains(&format!("Next: {next}"))
            && text.contains("state.json")
            && text.contains("events.jsonl"),
        "{text}"
    );
    Ok(())
}

// Refusal controls use disposable copies. A broken continuation cannot
// consume the source evidence needed for the eventual successful recovery.
pub(super) fn refusal_controls(cli: &Registry, root: &Path, commit: &str) -> Result<()> {
    let reads = cli.observations();
    for (name, args, expected) in [
        (
            "wrong-plan",
            &["--package", "z-base", "resume"][..],
            "does not match current plan_id",
        ),
        ("bad-counter", &["resume"][..], "attempt count drift"),
    ] {
        let broken = checkout(root, name, commit)?;
        if name == "bad-counter" {
            let state = broken.join(".shipper/state.json");
            let mut corrupt = json_file(&state)?;
            ensure!(corrupt["packages"]["mid@0.1.0"]["attempts"] == 0);
            corrupt["packages"]["mid@0.1.0"]["attempts"] = 8.into();
            fs::write(&state, serde_json::to_vec(&corrupt)?)?;
        }
        let before = evidence(&broken.join(".shipper"))?;
        let failure = cli.refusal(&broken, args, true)?;
        let refusal = check_refusal(
            &failure,
            &broken.join(".shipper"),
            "state_conflict",
            "inspect_events",
            expected,
        )?;
        check_human_refusal(&cli.refusal(&broken, args, false)?, &refusal, expected)?;
        // Taking the OS guard in a new checkout can create an empty, keyed
        // sidecar. It must not change any predecessor bytes or claim ownership.
        let mut after = evidence(&broken.join(".shipper"))?;
        for (path, bytes) in before {
            ensure!(
                after.remove(&path) == Some(bytes),
                "refusal changed {path:?}"
            );
        }
        ensure!(after.len() <= 1 && cli.observations() == reads);
        for (path, bytes) in after {
            let key = path
                .to_str()
                .and_then(|name| name.strip_prefix("lock_"))
                .and_then(|name| name.strip_suffix(".guard"))
                .context("unexpected new evidence")?;
            ensure!(
                bytes.is_empty() && key.len() == 16 && key.bytes().all(|ch| ch.is_ascii_hexdigit())
            );
        }
        ensure!(cli.uploads()? == [FIRST]);
    }

    // An acknowledged upload can have a new verification attempt without
    // another Cargo call. Compare equivalent copies, never a mutated retry.
    let mut refusal = None;
    for (name, json) in [("registry-down", true), ("registry-down-text", false)] {
        let unavailable = checkout(root, name, commit)?;
        let dir = unavailable.join(".shipper");
        let before = cli.observations().len();
        cli.offline.store(true, Ordering::SeqCst);
        let failure = cli.refusal(&unavailable, &["resume"], json)?;
        cli.offline.store(false, Ordering::SeqCst);
        ensure!(
            failure.contains("visibility") && failure.contains("shipper status --durable"),
            "{failure}"
        );
        if json {
            refusal = Some(check_refusal(
                &failure,
                &dir,
                "resume_failed",
                "stop_and_investigate",
                "503",
            )?);
        } else {
            check_human_refusal(
                &failure,
                refusal.as_ref().context("missing JSON control")?,
                "503",
            )?;
        }
        ensure!(cli.observations()[before..] == [("/api/v1/crates/z-base/0.1.0".into(), 503)]);
        let state = json_file(&dir.join("state.json"))?;
        let package = &state["packages"]["z-base@0.1.0"];
        ensure!(package["state"]["state"] == "uploaded" && package["attempts"] == 1);
        ensure!(
            state["attempt_history"]
                .as_array()
                .context("attempts")?
                .len()
                == 1
        );
        ensure!(cli.uploads()? == [FIRST] && !dir.join("receipt.json").exists());
        evidence(&dir)?;
    }
    Ok(())
}
