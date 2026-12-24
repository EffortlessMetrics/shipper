use super::*;

#[test]
#[serial_test::serial]
fn retained_admission_reports_refusal_without_consuming_the_checkpoint() -> Result<()> {
    for parallel in [false, true] {
        let workspace = tempdir()?;
        create_single_crate_workspace(workspace.path());
        let (path, real_cargo, fake_cargo) = setup_fake_cargo(workspace.path());
        let state_dir = workspace.path().join(".shipper");
        let cargo_log = workspace.path().join("publish.log");
        let registry = spawn_bounded_registry(vec![404], 2);
        let api_base = registry.base_url.clone();
        let local_command = |ceiling: &str| {
            let mut command = loopback_shipper_cmd();
            command
                .current_dir(workspace.path())
                .timeout(Duration::from_secs(20))
                .arg("--manifest-path")
                .arg(workspace.path().join("Cargo.toml"))
                .arg("--state-dir")
                .arg(&state_dir)
                .args([
                    "--allow-dirty",
                    "--skip-ownership-check",
                    "--verify-mode",
                    "none",
                    "--readiness-timeout",
                    "0ms",
                    "--readiness-poll",
                    "0ms",
                    "--verify-timeout",
                    "0ms",
                    "--verify-poll",
                    "0ms",
                    "--base-delay",
                    "0ms",
                    "--max-attempts",
                    ceiling,
                    "--format",
                    "json",
                ])
                .env("PATH", &path)
                .env("REAL_CARGO", &real_cargo)
                .env("SHIPPER_CARGO_BIN", &fake_cargo)
                .env("SHIPPER_FAKE_PUBLISH_LOG", &cargo_log)
                .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
                .env("SHIPPER_FAKE_PUBLISH_STDERR", "ambiguous transport close")
                .env("CARGO_REGISTRY_TOKEN", "EARLY_ERROR_SECRET");
            if parallel {
                command.arg("--parallel");
            }
            command
        };
        let command = |ceiling: &str| {
            let mut command = local_command(ceiling);
            command.arg("--api-base").arg(&api_base);
            command
        };
        let initial = command("1").arg("publish").output()?;
        ensure!(initial.status.code() == Some(1));
        registry.finish(Duration::from_secs(2))?;
        let report: serde_json::Value = serde_json::from_slice(&initial.stderr)?;
        ensure!(report["category"] == "recoverable_stop", "{report}");
        ensure!(read_publish_log(&cargo_log).len() == 1);
        let event_path = state_dir.join("events.jsonl");
        let stopped_events = fs::read_to_string(&event_path)?;
        let mut lines: Vec<_> = stopped_events.lines().collect();
        ensure!(
            lines
                .pop()
                .context("stop marker")?
                .contains("execution_stopped")
        );
        fs::write(&event_path, format!("{}\n", lines.join("\n")))?;
        let artifacts = [
            "state.json",
            "events.jsonl",
            "receipt.json",
            "reconciliation.json",
        ];
        let snapshot = || -> Result<Vec<Option<Vec<u8>>>> {
            artifacts
                .iter()
                .map(|name| {
                    let path = state_dir.join(name);
                    if path.exists() {
                        Ok(Some(fs::read(path)?))
                    } else {
                        Ok(None)
                    }
                })
                .collect()
        };
        let retained = snapshot()?;
        for entry in ["publish", "resume"] {
            let refused = command("2").args(["--force", entry]).output()?;
            ensure!(refused.status.code() == Some(1) && refused.stdout.is_empty());
            if entry == "publish" {
                let report: serde_json::Value = serde_json::from_slice(&refused.stderr)?;
                ensure!(report["schema_version"] == "shipper.publish.error.v1");
                ensure!(report["command"] == "publish" && report["status"] == "failed");
                ensure!(report["category"] == "state_conflict");
                ensure!(report["safe_to_rerun"]["value"] == false);
                ensure!(report["next_action"]["kind"] == "inspect_events");
            } else {
                let report: serde_json::Value = serde_json::from_slice(&refused.stderr)?;
                ensure!(report["schema_version"] == "shipper.resume.error.v1");
                ensure!(report["category"] == "state_conflict");
                ensure!(report["safe_to_resume"]["value"] == false);
                ensure!(report["next_action"]["kind"] == "inspect_events");
                ensure!(report["next_action"].get("command").is_none());
                let detail = report["detail"].as_str().unwrap_or_default();
                ensure!(detail.contains("resume was refused before changing retained evidence"));
                ensure!(detail.contains("lacks the current controlled-stop marker"));
            }
            assert_secret_absent_from_output_and_state(&refused, &state_dir);
            ensure!(snapshot()? == retained);
            ensure!(read_publish_log(&cargo_log).len() == 1);
        }
        fs::write(&event_path, stopped_events)?;
        let coherent = snapshot()?;
        let ceiling = command("1").arg("resume").output()?;
        ensure!(ceiling.status.code() == Some(1) && ceiling.stdout.is_empty());
        let report: serde_json::Value = serde_json::from_slice(&ceiling.stderr)?;
        ensure!(report["schema_version"] == "shipper.resume.error.v1");
        ensure!(report["category"] == "retry_budget_exhausted");
        ensure!(report["current_attempts"] == 1 && report["minimum_max_attempts"] == 2);
        ensure!(report["safe_to_resume"]["value"] == true);
        ensure!(snapshot()? == coherent && read_publish_log(&cargo_log).len() == 1);

        // A later busy child must not turn an uncertain stop into resume advice.
        check_refused_clean(&state_dir, || command("1"), || local_command("1"))?;
        ensure!(snapshot()? == coherent && read_publish_log(&cargo_log).len() == 1);
    }
    Ok(())
}

fn check_refused_clean(
    state_dir: &Path,
    command: impl Fn() -> Command,
    local_command: impl Fn() -> Command,
) -> Result<()> {
    let output = command().arg("plan").output()?;
    ensure!(output.status.success());
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let root = Path::new(plan["workspace_root"].as_str().context("workspace root")?);
    let selected = shipper_core::lock::lock_path(state_dir, Some(root));
    let other = shipper_core::lock::lock_path(state_dir, Some(&root.join("other")));
    ensure!(selected != other);
    ensure!(selected.with_extension("guard").is_file());

    let child = state_dir.join("other");
    fs::create_dir(&child)?;
    let held = fs::File::create_new(child.join("lock.guard"))?;
    held.try_lock()?;
    let status = || -> Result<serde_json::Value> {
        let output = command().args(["status", "--durable"]).output()?;
        ensure!(output.status.success());
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    ensure!(status()?["outcome"]["next_action"]["kind"] == "resume");
    for path in [selected, other] {
        ensure!(!path.exists());
        let predecessor = b"uncertain predecessor";
        fs::write(&path, predecessor)?;
        let before = status()?;
        ensure!(before["outcome"]["next_action"]["kind"] == "inspect_events");
        let refused = local_command().args(["--force", "clean"]).output()?;
        ensure!(refused.status.code() == Some(1));
        ensure!(String::from_utf8_lossy(&refused.stderr).contains("OS ownership is active"));
        let preserved =
            fs::read(&path).with_context(|| format!("refused clean removed {}", path.display()))?;
        ensure!(preserved == predecessor, "changed {}", path.display());
        ensure!(status()? == before, "durable status changed after refusal");
        fs::remove_file(path)?;
    }
    Ok(())
}
