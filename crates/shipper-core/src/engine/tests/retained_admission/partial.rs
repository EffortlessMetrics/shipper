use super::*;
use sha2::{Digest, Sha256};

mod attempt_order;
mod counts;
mod overrides;

fn two_levels(parallel: bool) -> Fixture {
    let mut fixture = Fixture::new(parallel, true);
    fixture
        .ws
        .plan
        .dependencies
        .insert("later-sibling".into(), vec!["demo".into()]);
    fixture
}

fn recover(fixture: &Fixture, hits: usize) -> Result<()> {
    let mut opts = fixture.opts.clone();
    opts.max_attempts = 2;
    fixture.registry.respond_with(&vec![200; 4 - hits]);
    let receipt = fixture.with_cargo("71", || {
        run_resume(&fixture.ws, &opts, &mut CollectingReporter::default())
    })?;
    ensure!(receipt.execution_result == ExecutionResult::Success);
    ensure!(fixture.cargo_calls() == 1 && fixture.registry.hits() == 4);
    ensure!(fixture.retained()?.attempt_history.len() == 1);
    Ok(())
}

#[test]
#[serial]
fn scope_edge_controlled_before_suffix() -> Result<()> {
    for parallel in [false, true] {
        let fixture = two_levels(parallel);
        let mut supplied = fixture.seed_stop()?;
        let retained = fixture.snapshot()?;
        let mut opts = fixture.opts.clone();
        opts.max_attempts = 2;
        opts.resume_from = Some("later-sibling".into());
        for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
            for force in [false, true] {
                opts.force = force;
                opts.force_resume = force;
                let error = invoke(&fixture, entry, &opts, &mut supplied)
                    .expect_err("a suffix would orphan the controlled retry");
                ensure!(is_publish_admission_error(&error), "{error:#}");
                ensure!(format!("{error:#}").contains("remove --resume-from"));
                ensure!(fixture.snapshot()? == retained);
                ensure!(fixture.cargo_calls() == 1 && fixture.registry.hits() == 2);
            }
        }
        recover(&fixture, 2)?;
    }
    Ok(())
}

fn seed_partial(fixture: &Fixture) -> Result<(Vec<u8>, PathBuf)> {
    fixture.registry.respond_with(&[200]);
    let mut opts = fixture.opts.clone();
    opts.resume_from = Some("later-sibling".into());
    let partial = fixture.with_cargo("71", || {
        run_publish(&fixture.ws, &opts, &mut CollectingReporter::default())
    })?;
    ensure!(partial.execution_result == ExecutionResult::PartialFailure);
    ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
    let bytes = fs::read(state::receipt_path(&fixture.state_dir))?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let archive = fixture
        .state_dir
        .join(format!("receipt.prior.{digest}.json"));
    Ok((bytes, archive))
}

#[test]
#[serial]
fn active_partial_receipt_count_drift_refuses_before_history_or_workers() -> Result<()> {
    for parallel in [false, true] {
        let fixture = two_levels(parallel);
        let (bytes, _) = seed_partial(&fixture)?;
        let mut receipt: Receipt = serde_json::from_slice(&bytes)?;
        let later = receipt
            .packages
            .iter_mut()
            .find(|p| p.name == "later-sibling")
            .context("later-sibling")?;
        ensure!(later.attempts == 0);
        later.attempts = 8;
        let forged = serde_json::to_vec(&receipt)?;
        fs::write(state::receipt_path(&fixture.state_dir), &forged)?;
        let archive = fixture.state_dir.join(format!(
            "receipt.prior.{}.json",
            hex::encode(Sha256::digest(&forged))
        ));
        let original = fixture.snapshot()?;
        let mut supplied = fixture.retained()?;
        for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
            let result = invoke(&fixture, entry, &fixture.opts, &mut supplied);
            ensure!(
                fixture.snapshot()? == original && !archive.exists(),
                "{entry:?} replaced contradictory receipt"
            );
            ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
            let error = result.expect_err("a partial receipt cannot contradict retained attempts");
            ensure!(
                format!("{error:#}").contains("attempt count drift"),
                "{error:#}"
            );
        }
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_controlled_after_suffix() -> Result<()> {
    for parallel in [false, true] {
        let fixture = two_levels(parallel);
        let (bytes, archive) = seed_partial(&fixture)?;
        let error = fixture
            .with_cargo("1", || {
                run_resume(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })
            .expect_err("a controlled stop after the prior partial receipt");
        ensure!(
            matches!(
                classify_publish_stop(&error),
                Some(PublishStopClassification::RecoverableNotPublished {
                    evidence_consistent: true
                })
            ),
            "{error:#}"
        );
        ensure!(!state::receipt_path(&fixture.state_dir).exists());
        ensure!(fs::read(&archive)? == bytes);
        ensure!(fixture.cargo_calls() == 1 && fixture.registry.hits() == 3);
        recover(&fixture, 3)?;
        ensure!(fs::read(&archive)? == bytes);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_history_collision_refuses_without_effects() -> Result<()> {
    let fixture = two_levels(false);
    let (_, archive) = seed_partial(&fixture)?;
    fs::write(&archive, b"existing history")?;
    let mut supplied = fixture.retained()?;
    let before = fixture.snapshot()?;
    for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
        let error = invoke(&fixture, entry, &fixture.opts, &mut supplied)
            .expect_err("history already exists");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(format!("{error:#}").contains("history path"));
        ensure!(fs::read(&archive)? == b"existing history");
        ensure!(fixture.snapshot()? == before);
        ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_partial_with_an_equivalent_registry_index_or_forced_plan() -> Result<()> {
    for new_plan in [false, true] {
        let mut fixture = two_levels(false);
        let retained = init_state(&fixture.ws, &fixture.state_dir)?;
        state::save_state(&fixture.state_dir, &retained)?;
        if new_plan {
            fixture.opts.force_resume = true;
            fixture.ws.plan.plan_id = "plan-next".to_owned();
        } else {
            fixture.ws.plan.registry.index_base =
                Some(format!("sparse+{}/", fixture.ws.plan.registry.api_base));
        }
        let (bytes, archive) = seed_partial(&fixture)?;
        fixture.ws.plan.registry = retained.registry;
        fixture.registry.respond_with(&[200]);
        let receipt = fixture.with_cargo("71", || {
            run_resume(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(receipt.execution_result == ExecutionResult::Success);
        ensure!(fs::read(archive)? == bytes);
        ensure!(fixture.registry.hits() == 2 && fixture.cargo_calls() == 0);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_foreign_partial_never_authorizes_or_replaces_retained_evidence() -> Result<()> {
    for field in ["plan", "index", "api", "name", "schema", "malformed"] {
        let fixture = two_levels(false);
        let (bytes, _) = seed_partial(&fixture)?;
        let mut value: serde_json::Value = serde_json::from_slice(&bytes)?;
        match field {
            "plan" => value["plan_id"] = "another-plan".into(),
            "index" => {
                value["registry"]["index_base"] = format!("{}/other", fixture.registry.url).into()
            }
            "api" => value["registry"]["api_base"] = "https://other.invalid".into(),
            "name" => value["registry"]["name"] = "different".into(),
            "schema" => value["receipt_version"] = "shipper.receipt.v0".into(),
            _ => value["execution_result"] = "PRIVATE_SENTINEL".into(),
        }
        fs::write(
            state::receipt_path(&fixture.state_dir),
            serde_json::to_vec(&value)?,
        )?;
        let before = fixture.snapshot()?;
        let mut supplied = fixture.retained()?;
        let mut opts = fixture.opts.clone();
        opts.force_resume = true;
        opts.force = true;
        let error = invoke(&fixture, Entry::Resume, &opts, &mut supplied)
            .expect_err("refuse unrelated prior evidence");
        ensure!(is_publish_admission_error(&error), "{error:#}");
        ensure!(!format!("{error:#}").contains("PRIVATE_SENTINEL"));
        ensure!(before == fixture.snapshot()?);
        ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
    }
    Ok(())
}

#[test]
#[serial]
fn scope_edge_changed_history_or_receipt_after_reservation_is_preserved() -> Result<()> {
    struct ChangeFile(PathBuf);
    impl Reporter for ChangeFile {
        fn info(&mut self, message: &str) {
            if message.starts_with("state dir:") {
                fs::write(&self.0, b"concurrent update").unwrap();
            }
        }
        fn warn(&mut self, _: &str) {}
        fn error(&mut self, _: &str) {}
    }

    for replay in [false, true] {
        let fixture = Fixture::new(false, false);
        if replay {
            fixture.registry.respond_with(&[200]);
            fixture.with_cargo("71", || {
                run_publish(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })?;
        }
        let journal = events::events_path(&fixture.state_dir);
        let before = fs::read(&journal).ok();
        let path = state::receipt_path(&fixture.state_dir);
        let hits = fixture.registry.hits();
        fixture
            .with_cargo("71", || {
                run_publish(&fixture.ws, &fixture.opts, &mut ChangeFile(path.clone()))
            })
            .expect_err("receipt appeared or changed after inspection");
        ensure!(fs::read(path)? == b"concurrent update");
        ensure!(fs::read(journal).ok() == before);
        ensure!(fixture.registry.hits() == hits && fixture.cargo_calls() == 0);
    }

    for change_active in [false, true] {
        let fixture = two_levels(false);
        let (original, archive) = seed_partial(&fixture)?;
        let active = state::receipt_path(&fixture.state_dir);
        let changed = if change_active { &active } else { &archive };
        let events = fs::read(events::events_path(&fixture.state_dir))?;
        let mut reporter = ChangeFile(changed.clone());
        fixture
            .with_cargo("71", || {
                run_resume(&fixture.ws, &fixture.opts, &mut reporter)
            })
            .expect_err("the retained files changed during preparation");
        ensure!(fs::read(changed)? == b"concurrent update");
        if change_active {
            ensure!(!archive.exists());
        } else {
            ensure!(fs::read(active)? == original);
        }
        ensure!(fs::read(events::events_path(&fixture.state_dir))? == events);
        ensure!(fixture.registry.hits() == 1 && fixture.cargo_calls() == 0);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn scope_edge_legacy_receipt_admission_never_executes_version_probes() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = two_levels(false);
    let (original, _) = seed_partial(&fixture)?;
    let marker = fixture.state_dir.join("probe-observed");
    let bin = fixture.state_dir.join("version-tools");
    fs::create_dir(&bin)?;
    for name in ["cargo", "rustc"] {
        let tool = bin.join(name);
        fs::write(
            &tool,
            r#"#!/bin/sh
echo called >> "$PROBE_MARKER"
"#,
        )?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
    }
    let path = state::receipt_path(&fixture.state_dir);
    let mut legacy: serde_json::Value = serde_json::from_slice(&original)?;
    let fields = legacy.as_object_mut().unwrap();
    fields.remove("environment");
    fields.remove("git_context");
    fields.remove("receipt_version");
    let bytes = serde_json::to_vec(&legacy)?;
    for (payload, valid) in [(b"{}".to_vec(), false), (bytes, true)] {
        fs::write(&path, &payload)?;
        let result = temp_env::with_vars(
            [
                ("PATH", Some(bin.as_os_str())),
                ("PROBE_MARKER", Some(marker.as_os_str())),
            ],
            || {
                publish::admission::reserve_and_admit(
                    &fixture.ws,
                    &fixture.opts,
                    &fixture.state_dir,
                    true,
                    &mut CollectingReporter::default(),
                )
            },
        );
        ensure!(!marker.exists());
        if valid {
            let (_lock, retained, _) = result?;
            ensure!(retained.is_some());
            ensure!(fs::read(&path)? == payload);
        } else {
            ensure!(result.is_err());
            ensure!(fs::read(&path)? == payload);
        }
    }
    let prior = fs::read(&path)?;
    let digest = hex::encode(Sha256::digest(&prior));
    let archive = fixture
        .state_dir
        .join(format!("receipt.prior.{digest}.json"));
    fixture.registry.respond_with(&[200]);
    fixture.with_cargo("71", || {
        run_resume(
            &fixture.ws,
            &fixture.opts,
            &mut CollectingReporter::default(),
        )
    })?;
    ensure!(fs::read(archive)? == prior);
    ensure!(fixture.cargo_calls() == 0);
    Ok(())
}
