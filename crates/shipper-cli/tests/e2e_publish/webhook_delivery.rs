//! Observe the process boundary as well as the receiver and fake Cargo ledger.

use super::*;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseMode {
    Disabled,
    DisabledInFile,
    EnabledInFile,
    Accept,
    Delayed,
    Reject,
    Unavailable,
    HoldCompletion,
    HoldAll,
}

struct Receiver {
    url: String,
    release: mpsc::Sender<()>,
    worker: thread::JoinHandle<Result<Vec<(String, Instant)>>>,
}

impl Receiver {
    fn start(mode: ResponseMode) -> Result<Self> {
        let server = Server::http("127.0.0.1:0").map_err(|e| anyhow!("{e}"))?;
        let url = format!(
            "http://{}/private-route?key=ENDPOINT_MARKER",
            server.server_addr()
        );
        let (release, gate) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut observed = Vec::new();
            let mut held = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(65);
            while Instant::now() < deadline {
                if !matches!(gate.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    break;
                }
                let Some(mut request) = server.recv_timeout(Duration::from_millis(25))? else {
                    continue;
                };
                ensure!(request.method() == &tiny_http::Method::Post);
                ensure!(
                    request
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("X-Hub-Signature-256"))
                );
                let payload: Value = serde_json::from_reader(request.as_reader())?;
                let event = payload["legacy"]["event"]
                    .as_str()
                    .context("event")?
                    .to_owned();
                ensure!(payload["legacy"]["plan_id"].is_string());
                let received = Instant::now();
                // Hold only the intended responses. Other requests may
                // arrive after completion, even when sent earlier.
                if mode == ResponseMode::HoldAll
                    || (mode == ResponseMode::HoldCompletion && event == "publish_completed")
                {
                    held.push(request);
                    observed.push((event, received));
                    continue;
                }
                if mode == ResponseMode::Delayed && event == "publish_completed" {
                    thread::sleep(Duration::from_millis(200));
                }
                let status = if mode == ResponseMode::Reject {
                    503
                } else {
                    200
                };
                observed.push((event, Instant::now()));
                request.respond(
                    Response::from_string("BODY_MARKER").with_status_code(StatusCode(status)),
                )?;
            }
            drop(held);
            Ok(observed)
        });
        Ok(Self {
            url,
            release,
            worker,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Output {
    Json,
    Text,
    Quiet,
    ClosedStderr,
}

// Redirect only diagnostics to a closed pipe. Use a file for the report so
// a slow or absent reader cannot block the publication process.
fn with_closed_stderr(mut command: std::process::Command) -> Result<std::process::Output> {
    use std::io::{Read as _, Seek as _};
    let mut report = tempfile::tempfile()?;
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let mut child = command.stderr(writer).stdout(report.try_clone()?).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("publish did not exit with a closed diagnostic stream");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut output = child.wait_with_output()?;
    report.rewind()?;
    report.read_to_end(&mut output.stdout)?;
    ensure!(
        output.status.success(),
        "closed stderr: {:?}",
        output.status
    );
    ensure!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == "Result: success"),
        "successful publication report missing"
    );
    Ok(output)
}

fn exercise(mode: ResponseMode, parallel: bool, stop: bool, format: Output) -> Result<()> {
    let workspace = tempdir()?;
    let root = workspace.path();
    create_single_crate_workspace(root);
    let (path, real, cargo) = setup_fake_cargo(root);
    let calls = root.join("calls");
    let evidence = root.join(".shipper");
    let registry = spawn_bounded_registry(if stop { vec![404] } else { vec![404, 200] }, 2);
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"));
    command
        .arg("--allow-loopback")
        .current_dir(root)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry.base_url)
        .args([
            "--allow-dirty",
            "--skip-ownership-check",
            "--verify-mode",
            "none",
            "--no-readiness",
            "--max-attempts",
            "1",
            "--base-delay",
            "0ms",
        ])
        .env("PATH", path)
        .env("REAL_CARGO", real)
        .env("SHIPPER_CARGO_BIN", cargo)
        .env("SHIPPER_FAKE_PUBLISH_LOG", &calls)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", if stop { "1" } else { "0" })
        .env(
            "SHIPPER_FAKE_PUBLISH_STDERR",
            if stop {
                "ambiguous transport close"
            } else {
                ""
            },
        )
        .env("CARGO_REGISTRY_TOKEN", "REGISTRY_MARKER");
    match format {
        Output::Json => {
            command.args(["--format", "json"]);
        }
        Output::Quiet => {
            command.arg("--quiet");
        }
        Output::Text | Output::ClosedStderr => {}
    }
    if parallel {
        command.arg("--parallel");
    }
    let receiver = match mode {
        ResponseMode::Disabled => None,
        ResponseMode::DisabledInFile | ResponseMode::EnabledInFile => {
            let receiver = Receiver::start(mode)?;
            let opt_out = if mode == ResponseMode::DisabledInFile {
                "enabled = false\n"
            } else {
                ""
            };
            fs::write(
                root.join(".shipper.toml"),
                format!(
                    "[webhook]\n{opt_out}url = \"{}\"\nsecret = \"SIGNING_MARKER\"\n",
                    receiver.url
                ),
            )?;
            Some(receiver)
        }
        ResponseMode::Unavailable => {
            // A released ephemeral port can be claimed by another test.
            // Connecting to reserved port zero never selects a listener.
            command.args(["--webhook-url", "http://127.0.0.1:0/ENDPOINT_MARKER"]);
            None
        }
        _ => {
            let receiver = Receiver::start(mode)?;
            command
                .arg("--webhook-url")
                .arg(&receiver.url)
                .args(["--webhook-secret", "SIGNING_MARKER"]);
            Some(receiver)
        }
    };
    command.arg("publish");
    let output = if format == Output::ClosedStderr {
        with_closed_stderr(command)?
    } else {
        Command::from_std(command)
            .timeout(Duration::from_secs(20))
            .output()?
    };
    let exited = Instant::now();
    let observed = if let Some(receiver) = receiver {
        let _ = receiver.release.send(());
        receiver.worker.join().expect("notification observer")?
    } else {
        Vec::new()
    };
    registry.finish(Duration::from_secs(3))?;
    ensure!(
        read_publish_log(&calls).len() == 1,
        "{mode:?} changed Cargo attempts"
    );
    let state: Value = serde_json::from_slice(&fs::read(evidence.join("state.json"))?)?;
    ensure!(state["packages"]["demo@0.1.0"]["attempts"] == 1);
    if stop {
        ensure!(output.status.code() == Some(1) && output.stdout.is_empty());
        let failed: Value = serde_json::from_slice(&output.stderr)?;
        ensure!(failed["category"] == "recoverable_stop", "{failed}");
        ensure!(fs::read_to_string(evidence.join("events.jsonl"))?.contains("execution_stopped"));
    } else {
        ensure!(
            output.status.success(),
            "{mode:?} status {:?}",
            output.status
        );
        if format == Output::Text {
            let warnings = String::from_utf8_lossy(&output.stderr);
            ensure!(
                warnings.matches("[warn] webhook delivery:").count() == 1,
                "{warnings}"
            );
            ensure!(warnings.contains("3 failed, 0 dropped, 0 unknown"));
        } else {
            ensure!(output.stderr.is_empty(), "{mode:?} unexpected diagnostics");
        }
        if format == Output::Json {
            let _: Value = serde_json::from_slice(&output.stdout)?;
        }
        ensure!(state["packages"]["demo@0.1.0"]["state"]["state"] == "published");
        let receipt: Value = serde_json::from_slice(&fs::read(evidence.join("receipt.json"))?)?;
        ensure!(receipt["packages"][0]["state"]["state"] == "published");
    }
    let mut summaries = Vec::new();
    for entry in fs::read_dir(&evidence)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let bytes = fs::read(entry.path())?;
        for sentinel in [
            "SIGNING_MARKER",
            "REGISTRY_MARKER",
            "ENDPOINT_MARKER",
            "BODY_MARKER",
        ] {
            for data in [&bytes, &output.stdout, &output.stderr] {
                ensure!(
                    !String::from_utf8_lossy(data).contains(sentinel),
                    "unexpected sensitive field"
                );
            }
        }
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(".delivery.json")
        {
            summaries.push(serde_json::from_slice::<Value>(&bytes)?);
        }
    }
    if matches!(mode, ResponseMode::Disabled | ResponseMode::DisabledInFile) {
        ensure!(
            observed.is_empty(),
            "disabled webhook received {observed:?}"
        );
        ensure!(summaries.is_empty());
        return Ok(());
    }
    ensure!(
        summaries.len() == 1,
        "{mode:?} expected one run delivery summary at process exit"
    );
    let summary = &summaries[0];
    ensure!(summary["schema_version"] == "shipper.webhook-delivery.v1");
    ensure!(summary["plan_id"] == state["plan_id"]);
    let totals = &summary["total"];
    let offered = totals["offered"].as_u64().context("offered")?;
    ensure!(
        totals["accepted"] == offered && totals["dropped"] == 0,
        "{summary}"
    );
    if stop {
        ensure!(offered > 0 && summary["by_event"]["publish_completed"]["offered"] == 0);
    } else {
        ensure!(offered == 3, "{summary}");
        ensure!(summary["by_event"]["publish_completed"]["offered"] == 1);
    }
    if mode != ResponseMode::Unavailable {
        ensure!(observed.len() as u64 == offered, "{mode:?} {observed:?}");
        for (event, _) in &observed {
            ensure!(
                summary["by_event"][event]["offered"] == 1,
                "{event}: {summary}"
            );
        }
    }
    match mode {
        ResponseMode::Unavailable | ResponseMode::Reject => {
            ensure!(totals["failed"] == offered, "{summary}")
        }
        ResponseMode::HoldAll => {
            ensure!(summary["deadline_expired"] == true);
            ensure!(totals["unknown"] == offered && totals["acknowledged"] == 0);
            ensure!(
                observed
                    .iter()
                    .all(|(_, arrival)| exited.duration_since(*arrival) < Duration::from_secs(6))
            );
        }
        ResponseMode::HoldCompletion => {
            ensure!(summary["deadline_expired"] == true);
            let (_, arrived) = observed
                .iter()
                .find(|(e, _)| e == "publish_completed")
                .context("held completion")?;
            let elapsed = exited.duration_since(*arrived);
            ensure!(
                elapsed < Duration::from_secs(6),
                "{elapsed:?} shutdown exceeded margin"
            );
            ensure!(
                totals["unknown"] == 1 && totals["acknowledged"] == offered - 1,
                "{summary}"
            );
            ensure!(summary["by_event"]["publish_completed"]["unknown"] == 1);
        }
        _ => {
            ensure!(totals["acknowledged"] == offered, "{summary}");
            ensure!(observed.iter().all(|(_, ack)| *ack <= exited));
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn older_webhook_opt_out_suppresses_requests_and_delivery_reports() -> Result<()> {
    for parallel in [false, true] {
        exercise(ResponseMode::DisabledInFile, parallel, false, Output::Json)?;
        exercise(ResponseMode::EnabledInFile, parallel, false, Output::Json)?;
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn delivery_does_not_change_publication_truth_or_structured_streams() -> Result<()> {
    for parallel in [false, true] {
        for mode in [
            ResponseMode::Disabled,
            ResponseMode::Accept,
            ResponseMode::Delayed,
            ResponseMode::Reject,
            ResponseMode::Unavailable,
            ResponseMode::HoldCompletion,
        ] {
            exercise(mode, parallel, false, Output::Json)
                .with_context(|| format!("webhook receiver {mode:?}, parallel={parallel}"))?;
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn delivery_drains_on_controlled_stop_without_changing_retry_evidence() -> Result<()> {
    for parallel in [false, true] {
        for mode in [
            ResponseMode::Disabled,
            ResponseMode::Accept,
            ResponseMode::Reject,
            ResponseMode::HoldAll,
        ] {
            exercise(mode, parallel, true, Output::Json)?;
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn rejected_notification_with_closed_stderr_preserves_publication() -> Result<()> {
    exercise(ResponseMode::Reject, false, false, Output::ClosedStderr)
}

#[test]
#[serial_test::serial]
fn human_warning_respects_quiet_and_keeps_transport_details_private() -> Result<()> {
    exercise(ResponseMode::Reject, false, false, Output::Text)?;
    exercise(ResponseMode::Reject, true, false, Output::Quiet)
}

#[test]
#[serial_test::serial]
fn stalled_receiver_drops_overflow_without_losing_any_publication() -> Result<()> {
    const PACKAGES: usize = 38;
    let workspace = tempdir()?;
    let root = workspace.path();
    write_file(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"libs/*\"]\nresolver = \"2\"\n",
    );
    for index in 0..PACKAGES {
        let member = root.join(format!("libs/demo{index}"));
        write_file(
            &member.join("Cargo.toml"),
            &format!(
                "[package]\nname = \"demo{index}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
            ),
        );
        write_file(&member.join("src/lib.rs"), "pub fn demo() {}\n");
    }
    let (path, real, cargo) = setup_fake_cargo(root);
    let calls = root.join("calls");
    let registry = spawn_bounded_registry([404, 200].repeat(PACKAGES), 2 * PACKAGES);
    let receiver = Receiver::start(ResponseMode::HoldAll)?;
    write_file(
        &root.join(".shipper.toml"),
        &format!(
            "[webhook]\nurl = \"{}\"\nsecret = \"SIGNING_MARKER\"\ntimeout_secs = 60\n",
            receiver.url
        ),
    );
    let output = loopback_shipper_cmd()
        .current_dir(root)
        .timeout(Duration::from_secs(50))
        .arg("--api-base")
        .arg(&registry.base_url)
        .args([
            "--allow-dirty",
            "--skip-ownership-check",
            "--verify-mode",
            "none",
            "--no-readiness",
            "--max-attempts",
            "1",
            "--format",
            "json",
            "publish",
        ])
        .env("PATH", path)
        .env("REAL_CARGO", real)
        .env("SHIPPER_CARGO_BIN", cargo)
        .env("SHIPPER_FAKE_PUBLISH_LOG", &calls)
        .env("SHIPPER_FAKE_PUBLISH_EXIT", "0")
        .output()?;
    let _ = receiver.release.send(());
    let observed = receiver.worker.join().expect("held notifications")?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    let _: Value = serde_json::from_slice(&output.stdout)?;
    registry.finish(Duration::from_secs(3))?;
    ensure!(read_publish_log(&calls).len() == PACKAGES);
    let dir = root.join(".shipper");
    let receipt: Value = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
    let packages = receipt["packages"].as_array().context("receipt packages")?;
    ensure!(packages.len() == PACKAGES);
    ensure!(packages.iter().all(|p| p["state"]["state"] == "published"));
    let path = fs::read_dir(dir)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|e| e.file_name().to_string_lossy().ends_with(".delivery.json"))
        .context("missing delivery summary")?
        .path();
    let summary: Value = serde_json::from_slice(&fs::read(path)?)?;
    let total = &summary["total"];
    ensure!(summary["workers"] == 2 && summary["queue_capacity"] == 32);
    ensure!(summary["deadline_expired"] == true);
    ensure!(observed.len() == 2 && total["unknown"] == 2, "{summary}");
    ensure!(total["offered"] == PACKAGES + 2 && total["attempted"] == 2);
    ensure!(total["accepted"] == 34 && total["dropped"] == PACKAGES);
    ensure!(summary["by_event"]["publish_completed"]["accepted"] == 0);
    Ok(())
}
