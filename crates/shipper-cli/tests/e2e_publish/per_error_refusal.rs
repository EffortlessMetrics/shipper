use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

struct RegistrySpy {
    base_url: String,
    requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl RegistrySpy {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").expect("local registry");
        let base_url = format!("http://{}", server.server_addr());
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_requests = Arc::clone(&requests);
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                if let Some(request) = server
                    .recv_timeout(Duration::from_millis(20))
                    .expect("registry request")
                {
                    worker_requests.fetch_add(1, Ordering::AcqRel);
                    let _ = request.respond(Response::from_string("{}").with_status_code(404));
                }
            }
        });
        Self {
            base_url,
            requests,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for RegistrySpy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker
            .take()
            .expect("registry worker")
            .join()
            .expect("join registry");
    }
}

fn state_bytes(directory: &Path) -> Option<BTreeMap<PathBuf, Vec<u8>>> {
    directory.exists().then(|| {
        fs::read_dir(directory)
            .expect("state directory")
            .map(|entry| {
                let entry = entry.expect("state entry");
                (
                    PathBuf::from(entry.file_name()),
                    fs::read(entry.path()).expect("state bytes"),
                )
            })
            .collect()
    })
}

#[test]
#[serial_test::serial]
fn per_error_cli_refuses_class_configuration_before_effects() -> Result<()> {
    let registry = RegistrySpy::start();
    for class in ["retryable", "ambiguous", "permanent"] {
        for parallel in [false, true] {
            for retained in [false, true] {
                let directory = tempdir()?;
                create_single_crate_workspace(directory.path());
                let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(directory.path());
                let config_path = directory.path().join(".shipper.toml");
                fs::write(
                    &config_path,
                    format!("[retry.per_error.{class}]\nmax_attempts = 1\n"),
                )?;
                let state_dir = directory.path().join(".shipper");
                if retained {
                    fs::create_dir(&state_dir)?;
                    for name in [
                        "state.json",
                        "events.jsonl",
                        "receipt.json",
                        "reconciliation.json",
                        "lock",
                    ] {
                        fs::write(state_dir.join(name), format!("retained {name}\n"))?;
                    }
                }
                let before = state_bytes(&state_dir);
                let cargo_log = directory.path().join("cargo-publish.log");
                for command_name in ["publish", "resume"] {
                    let mut command = loopback_shipper_cmd();
                    command
                        .timeout(Duration::from_secs(10))
                        .current_dir(directory.path())
                        .arg("--manifest-path")
                        .arg(directory.path().join("Cargo.toml"))
                        .arg("--api-base")
                        .arg(&registry.base_url)
                        .arg("--state-dir")
                        .arg(&state_dir)
                        .args([
                            "--allow-dirty",
                            "--skip-ownership-check",
                            "--force",
                            "--force-resume",
                            "--max-attempts",
                            "9",
                        ])
                        .env("CARGO_HOME", directory.path().join("cargo-home"))
                        .env("CARGO_NET_OFFLINE", "true")
                        .env("PATH", &new_path)
                        .env("REAL_CARGO", &real_cargo)
                        .env("SHIPPER_CARGO_BIN", &fake_cargo)
                        .env("SHIPPER_FAKE_PUBLISH_LOG", &cargo_log);
                    if parallel {
                        command.arg("--parallel");
                    }
                    if command_name == "resume" {
                        command.arg("--config").arg(&config_path);
                    }
                    let output = command.arg(command_name).output()?;
                    let stderr = String::from_utf8(output.stderr)?;
                    ensure!(
                        output.status.code() == Some(1),
                        "{command_name}/{class}: {stderr}"
                    );
                    ensure!(
                        stderr.contains("retry.per_error is not supported"),
                        "{command_name}/{class}: {stderr}"
                    );
                    ensure!(stderr.contains("global [retry] policy"), "{stderr}");
                    ensure!(
                        state_bytes(&state_dir) == before,
                        "{command_name} changed state"
                    );
                    ensure!(!cargo_log.exists(), "{command_name} invoked Cargo publish");
                    ensure!(
                        registry.requests.load(Ordering::Acquire) == 0,
                        "{command_name} made a request"
                    );
                }
                let output = shipper_cmd()
                    .args(["config", "validate", "--path"])
                    .arg(&config_path)
                    .output()?;
                ensure!(!output.status.success());
                ensure!(
                    String::from_utf8(output.stderr)?.contains("retry.per_error is not supported")
                );
            }
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn invalid_jitter_never_starts_publication_or_changes_evidence() -> Result<()> {
    let registry = RegistrySpy::start();
    let directory = tempdir()?;
    let root = directory.path();
    create_single_crate_workspace(root);
    let (path, real_cargo, fake_cargo) = setup_fake_cargo(root);
    let cargo_log = root.join("cargo-publish.log");
    let state_dir = root.join(".shipper");
    let retained = root.join("retained");
    fs::create_dir(&retained)?;
    for name in ["events.jsonl", "state.json", "receipt.json"] {
        fs::write(retained.join(name), format!("retained {name}\n"))?;
    }
    let before = state_bytes(&retained);
    let config_path = root.join(".shipper.toml");
    for (toml, flag, expected) in [
        ("[retry]\njitter = nan\n", "0.0", "retry.jitter"),
        (
            "[readiness]\njitter_factor = nan\n",
            "1.0",
            "readiness.jitter_factor",
        ),
        ("", "NaN", "--retry-jitter"),
        ("", "inf", "--retry-jitter"),
        ("", "-0.1", "--retry-jitter"),
        ("", "1.1", "--retry-jitter"),
    ] {
        fs::write(&config_path, toml)?;
        if !toml.is_empty() {
            shipper_cmd()
                .current_dir(root)
                .args(["config", "validate", "--quiet"])
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicates::str::contains(expected));
        }
        for (command, evidence) in [("publish", &state_dir), ("resume", &retained)] {
            let output = loopback_shipper_cmd()
                .timeout(Duration::from_secs(10))
                .current_dir(root)
                .args([command, "--parallel", "--force", "--quiet", "--api-base"])
                .arg(&registry.base_url)
                .arg("--state-dir")
                .arg(evidence)
                .arg(format!("--retry-jitter={flag}"))
                .env("CARGO_HOME", root.join("cargo-home"))
                .env("CARGO_NET_OFFLINE", "true")
                .env("PATH", &path)
                .env("REAL_CARGO", &real_cargo)
                .env("SHIPPER_CARGO_BIN", &fake_cargo)
                .env("SHIPPER_FAKE_PUBLISH_LOG", &cargo_log)
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(
                output.status.code() == Some(1),
                "{command}/{flag}: {stderr}"
            );
            ensure!(output.stdout.is_empty());
            ensure!(
                stderr.contains(expected) && stderr.contains("between 0.0 and 1.0"),
                "{command}/{flag}: {stderr}"
            );
            ensure!(!state_dir.exists(), "{command} created state");
            ensure!(
                state_bytes(&retained) == before,
                "{command} changed evidence"
            );
            ensure!(!cargo_log.exists(), "{command} invoked Cargo publish");
            ensure!(registry.requests.load(Ordering::Acquire) == 0);
        }
    }
    Ok(())
}

#[test]
#[serial_test::serial]
fn per_error_omitted_and_empty_keep_global_cli_retry_budget() -> Result<()> {
    for suffix in ["", "[retry.per_error]\n"] {
        for parallel in [false, true] {
            let directory = tempdir()?;
            create_single_crate_workspace(directory.path());
            let (new_path, real_cargo, fake_cargo) = setup_fake_cargo(directory.path());
            fs::write(
                directory.path().join(".shipper.toml"),
                format!(
                    "[retry]\npolicy = \"custom\"\nmax_attempts = 2\nbase_delay = \"1ms\"\nmax_delay = \"1ms\"\njitter = 0.0\n{suffix}"
                ),
            )?;
            let registry = RegistrySpy::start();
            let cargo_log = directory.path().join("cargo-publish.log");
            let state_dir = directory.path().join(".shipper");
            let mut command = loopback_shipper_cmd();
            command
                .timeout(Duration::from_secs(15))
                .current_dir(directory.path())
                .arg("--manifest-path")
                .arg(directory.path().join("Cargo.toml"))
                .arg("--api-base")
                .arg(&registry.base_url)
                .arg("--state-dir")
                .arg(&state_dir)
                .args([
                    "--allow-dirty",
                    "--skip-ownership-check",
                    "--no-readiness",
                    "--verify-mode",
                    "none",
                ])
                .env("CARGO_HOME", directory.path().join("cargo-home"))
                .env("CARGO_NET_OFFLINE", "true")
                .env("PATH", &new_path)
                .env("REAL_CARGO", &real_cargo)
                .env("SHIPPER_CARGO_BIN", &fake_cargo)
                .env("SHIPPER_FAKE_PUBLISH_LOG", &cargo_log)
                .env("SHIPPER_FAKE_PUBLISH_EXIT", "1")
                .env("SHIPPER_FAKE_PUBLISH_STDERR", "connection refused");
            if parallel {
                command.arg("--parallel");
            }
            let output = command.arg("publish").output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(output.status.code() == Some(1), "{stderr}");
            ensure!(
                !stderr.contains("retry.per_error is not supported"),
                "{stderr}"
            );
            let calls = fs::read_to_string(&cargo_log)?;
            ensure!(
                calls.lines().count() == 2,
                "global two-attempt ceiling: {calls}; {stderr}"
            );
            ensure!(calls.lines().all(|line| line.starts_with("publish ")));
            ensure!(registry.requests.load(Ordering::Acquire) > 0);
            let state = shipper_core::state::execution_state::load_state(&state_dir)?
                .context("retained state")?;
            ensure!(state.packages["demo@0.1.0"].attempts == 2);
            ensure!(state.attempt_history.len() == 2);
            ensure!(
                state
                    .attempt_history
                    .iter()
                    .all(|attempt| attempt.max_attempts == 2
                        && attempt.error_class == Some(shipper_types::ErrorClass::Retryable))
            );
        }
    }
    Ok(())
}
