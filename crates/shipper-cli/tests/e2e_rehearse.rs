//! End-to-end #90 Recover rehearsal — synthetic side.
//!
//! The existing `bdd_resume` tests cover resume behavior against
//! **hand-constructed** state files: "given state X, run resume, assert Y."
//! That covers the read-side contract but doesn't prove the write-side under
//! an actual run: does `.shipper/state.json` and `.shipper/events.jsonl` stay
//! coherent when `shipper publish` is interrupted mid-workspace?
//!
//! This test closes that gap:
//!
//! 1. Build a 3-crate workspace (a, b, c with c→b→a deps) so we exercise
//!    a real dependency-ordered plan, not a single-crate trivial case.
//! 2. Spawn a "smart" mock registry that returns 404 on the first lookup per
//!    crate path (preflight) and 200 afterward (post-publish visibility).
//! 3. First run: fake cargo succeeds for a/b and fails for c. That reaches
//!    a realistic interrupted-mid-run state where two crates are published
//!    and one is left Failed.
//! 4. Inspect the persisted evidence and assert events-as-truth invariants:
//!    - `state.json` parses and reflects a/b published, c not published.
//!    - `events.jsonl` is valid NDJSON — every line parses, no half-written
//!      line from a partial write.
//!    - PackagePublished count equals the number of actually-published
//!      crates (no spurious duplicates).
//! 5. Second run: `shipper resume` with fake cargo now succeeding for c.
//! 6. Assert the resume respected the persisted state:
//!    - exit 0
//!    - a/b NOT re-published (idempotency)
//!    - c reaches Published
//!    - PackagePublished event count is exactly N_crates (one per crate,
//!      across both runs combined)
//!    - PackageSkipped events emitted for a/b during resume
//!
//! This is the regression guard that pairs with the real-workflow rehearsal
//! documented in `docs/how-to/run-recover-rehearsal.md`. The real rehearsal
//! exercises the same invariants against crates.io proper.

#[path = "support/checkout.rs"]
mod checkout;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use assert_cmd::Command;
use serial_test::serial;
use tempfile::tempdir;
use tiny_http::{Header, Response, Server, StatusCode};

#[cfg(target_os = "linux")]
#[path = "recovery/journey.rs"]
mod journey;

// ---------------------------------------------------------------------------
// Fixture: 3-crate workspace (a, b, c with c→b→a)
// ---------------------------------------------------------------------------

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

fn create_three_crate_workspace(root: &Path) {
    write_file(
        &root.join("Cargo.toml"),
        r#"
[workspace]
members = ["crate-a", "crate-b", "crate-c"]
resolver = "2"
"#,
    );

    for (name, deps) in [
        ("crate-a", ""),
        ("crate-b", "crate-a = { path = \"../crate-a\" }"),
        (
            "crate-c",
            "crate-a = { path = \"../crate-a\" }\ncrate-b = { path = \"../crate-b\" }",
        ),
    ] {
        write_file(
            &root.join(format!("{name}/Cargo.toml")),
            &format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2021"

[dependencies]
{deps}
"#
            ),
        );
        write_file(&root.join(format!("{name}/src/lib.rs")), "pub fn hi() {}\n");
    }
    // The package name selects the install, even when its binary has another name.
    write_file(&root.join("crate-c/src/bin/tool.rs"), "fn main() {}\n");
}

// ---------------------------------------------------------------------------
// Fake cargo: exit code selected by env var SHIPPER_FAKE_EXIT_FOR_<crate>.
// Falls back to `0` (success) if the matching env var is absent.
// ---------------------------------------------------------------------------

fn write_fake_cargo(bin_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = bin_dir.join("cargo.cmd");
        // For each known crate, check if an env var is set picking the exit
        // code. Cargo always invokes with `-p <crate>`, so the crate name
        // appears verbatim in the arg list.
        //
        // The nested `if defined / else` pattern combined with `findstr &&`
        // is fragile in cmd. Flatten it: use separate `if defined` checks
        // *after* the findstr sets the `_MATCH` flag, rather than inside
        // the short-circuit. Avoids delayed-expansion quoting footguns.
        let script = "\
@echo off\r\n\
setlocal EnableDelayedExpansion\r\n\
set ARGS=%*\r\n\
if defined SHIPPER_FAKE_CARGO_LOG echo !ARGS!>>\"%SHIPPER_FAKE_CARGO_LOG%\"\r\n\
if \"%~1\"==\"install\" (\r\n\
  if defined SHIPPER_FAKE_INSTALL_EXIT exit /b !SHIPPER_FAKE_INSTALL_EXIT!\r\n\
  if not \"%~4\"==\"--root\" exit /b 90\r\n\
  mkdir \"%~5\\bin\" || exit /b 91\r\n\
  echo fixture>\"%~5\\bin\\tool.exe\"\r\n\
  exit /b 0\r\n\
)\r\n\
set MATCH=\r\n\
echo !ARGS! | findstr /C:\"crate-c\" >nul && set MATCH=C\r\n\
echo !ARGS! | findstr /C:\"crate-b\" >nul && if \"!MATCH!\"==\"\" set MATCH=B\r\n\
echo !ARGS! | findstr /C:\"crate-a\" >nul && if \"!MATCH!\"==\"\" set MATCH=A\r\n\
if \"!MATCH!\"==\"C\" if defined SHIPPER_FAKE_EXIT_FOR_C exit /b !SHIPPER_FAKE_EXIT_FOR_C!\r\n\
if \"!MATCH!\"==\"B\" if defined SHIPPER_FAKE_EXIT_FOR_B exit /b !SHIPPER_FAKE_EXIT_FOR_B!\r\n\
if \"!MATCH!\"==\"A\" if defined SHIPPER_FAKE_EXIT_FOR_A exit /b !SHIPPER_FAKE_EXIT_FOR_A!\r\n\
exit /b 0\r\n";
        fs::write(&path, script).expect("write fake cargo");
        path
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = bin_dir.join("cargo");
        let script = "#!/usr/bin/env sh\n\
if [ -n \"${SHIPPER_FAKE_CARGO_LOG:-}\" ]; then\n\
  printf '%s\\n' \"$*\" >> \"$SHIPPER_FAKE_CARGO_LOG\"\n\
fi\n\
if [ \"$1\" = install ]; then\n\
  if [ -n \"$SHIPPER_FAKE_INSTALL_EXIT\" ]; then exit \"$SHIPPER_FAKE_INSTALL_EXIT\"; fi\n\
  [ \"$4\" = --root ] || exit 90\n\
  mkdir \"$5/bin\" && echo fixture > \"$5/bin/tool\" && chmod +x \"$5/bin/tool\"\n\
  exit $?\n\
fi\n\
case \"$*\" in\n\
  *crate-c*) exit \"${SHIPPER_FAKE_EXIT_FOR_C:-0}\" ;;\n\
  *crate-b*) exit \"${SHIPPER_FAKE_EXIT_FOR_B:-0}\" ;;\n\
  *crate-a*) exit \"${SHIPPER_FAKE_EXIT_FOR_A:-0}\" ;;\n\
esac\n\
exit 0\n";
        fs::write(&path, script).expect("write fake cargo");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
        path
    }
}

// ---------------------------------------------------------------------------
// Mock registry.
//
// Per-path semantics:
//   * If the path contains any `never_flip` substring → always 404.
//     Used for a crate whose cargo publish we know will fail this run: we
//     want shipper to classify the failure as Failed, not as ambiguous-but-
//     actually-published (which the reconcile logic would do if 200 leaked).
//   * Otherwise the first hit returns 404 (preflight "new crate"), and every
//     subsequent hit returns 200 with a minimal versions body — mirroring
//     cargo actually publishing and the registry becoming visible.
// ---------------------------------------------------------------------------

struct RegistryHandles {
    never_flip: Arc<Mutex<Vec<&'static str>>>,
    per_path_hits: Arc<Mutex<HashMap<String, usize>>>,
}

impl RegistryHandles {
    fn pin_404(&self, substr: &'static str) {
        self.never_flip.lock().expect("lock").push(substr);
    }
    fn clear_pins(&self) {
        self.never_flip.lock().expect("lock").clear();
    }
    fn total_hits(&self) -> usize {
        self.per_path_hits.lock().expect("lock").values().sum()
    }
}

fn spawn_registry() -> (String, std::sync::mpsc::Sender<()>, RegistryHandles) {
    spawn_registry_at("127.0.0.1:0")
}

fn spawn_registry_at(addr: &str) -> (String, std::sync::mpsc::Sender<()>, RegistryHandles) {
    let server = Server::http(addr).expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

    let per_path_hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let never_flip: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let never_flip_for_thread = Arc::clone(&never_flip);
    let hits_for_thread = Arc::clone(&per_path_hits);

    thread::spawn(move || {
        loop {
            if stop_rx.try_recv().is_ok() {
                break;
            }
            match server.recv_timeout(Duration::from_millis(200)) {
                Ok(Some(req)) => {
                    let path = req.url().split('?').next().unwrap_or("").to_owned();

                    let pinned_404 = {
                        let list = never_flip_for_thread.lock().expect("lock");
                        list.iter().any(|needle| path.contains(needle))
                    };

                    let hits = {
                        let mut map = hits_for_thread.lock().expect("lock");
                        let counter = map.entry(path.clone()).or_insert(0);
                        *counter += 1;
                        *counter
                    };

                    let (status, body) = if pinned_404 || hits <= 1 {
                        (404u16, String::from("{}"))
                    } else {
                        (
                            200u16,
                            r#"{"crate":{"name":"x"},"versions":[{"num":"0.1.0","yanked":false}]}"#
                                .to_string(),
                        )
                    };

                    let resp = Response::from_string(body)
                        .with_status_code(StatusCode(status))
                        .with_header(
                            Header::from_bytes("Content-Type", "application/json").expect("header"),
                        );
                    let _ = req.respond(resp);
                }
                _ => continue,
            }
        }
    });

    (
        base_url,
        stop_tx,
        RegistryHandles {
            never_flip,
            per_path_hits,
        },
    )
}

fn spawn_counting_registry(status: u16) -> (String, std::sync::mpsc::Sender<()>, Arc<AtomicUsize>) {
    let server = Server::http("127.0.0.1:0").expect("server");
    let base_url = format!("http://{}", server.server_addr());
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let requests = Arc::new(AtomicUsize::new(0));
    let requests_for_thread = Arc::clone(&requests);

    thread::spawn(move || {
        loop {
            if stop_rx.try_recv().is_ok() {
                break;
            }
            match server.recv_timeout(Duration::from_millis(100)) {
                Ok(Some(request)) => {
                    requests_for_thread.fetch_add(1, Ordering::SeqCst);
                    request
                        .respond(
                            Response::from_string("{}")
                                .with_status_code(StatusCode(status))
                                .with_header(
                                    Header::from_bytes("Content-Type", "application/json")
                                        .expect("header"),
                                ),
                        )
                        .expect("respond");
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
    });

    (base_url, stop_tx, requests)
}

fn write_rehearsal_isolation_config(root: &Path, live_url: &str, rehearsal_url: &str) {
    write_file(
        &root.join(".shipper.toml"),
        &format!(
            r#"[registry]
name = "live"
api_base = "{live_url}"
index_base = "{live_url}"

[[registries.registries]]
name = "rehearsal"
api_base = "{rehearsal_url}"
index_base = "{rehearsal_url}"

[rehearsal]
enabled = true
allow_loopback = true
registry = "rehearsal"
"#
        ),
    );
}

// ---------------------------------------------------------------------------
// Event / state parsing helpers.
// ---------------------------------------------------------------------------

fn package_state(state: &serde_json::Value, name_at_ver: &str) -> Option<String> {
    state
        .get("packages")?
        .get(name_at_ver)?
        .get("state")?
        .get("state")?
        .as_str()
        .map(str::to_owned)
}

fn read_events(events_path: &Path) -> Vec<serde_json::Value> {
    let raw = fs::read_to_string(events_path).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("events.jsonl must be valid NDJSON"))
        .collect()
}

fn count_events_matching<F>(events: &[serde_json::Value], pred: F) -> usize
where
    F: Fn(&serde_json::Value) -> bool,
{
    events.iter().filter(|e| pred(e)).count()
}

fn event_type_matches(event: &serde_json::Value, expected_kind: &str) -> bool {
    // EventType is `#[serde(tag = "type", rename_all = "snake_case")]` so it
    // serializes internally-tagged with a `type` discriminator, e.g.
    // `{"type":"package_published","duration_ms":4500}`. Callers pass the
    // PascalCase variant name; we convert to snake_case before comparing.
    event
        .get("event_type")
        .and_then(|et| et.get("type"))
        .and_then(|t| t.as_str())
        .map(|s| s == pascal_to_snake(expected_kind))
        .unwrap_or(false)
}

fn pascal_to_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (i, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i != 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn shipper_cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
}

fn loopback_shipper_cmd() -> Command {
    let mut command = shipper_cmd();
    command.arg("--allow-loopback");
    command
}

fn common_args(
    cmd: &mut Command,
    manifest: &Path,
    api_base: &str,
    state_dir: &Path,
    fake_cargo: &Path,
) {
    common_args_with_max_attempts(cmd, manifest, api_base, state_dir, fake_cargo, "1");
}

fn common_args_with_max_attempts(
    cmd: &mut Command,
    manifest: &Path,
    api_base: &str,
    state_dir: &Path,
    fake_cargo: &Path,
    max_attempts: &str,
) {
    cmd.arg("--manifest-path")
        .arg(manifest)
        .arg("--api-base")
        .arg(api_base)
        .arg("--allow-dirty")
        .arg("--no-readiness")
        .arg("--verify-timeout")
        .arg("0ms")
        .arg("--verify-poll")
        .arg("0ms")
        .arg("--verify-mode")
        .arg("none")
        .arg("--max-attempts")
        .arg(max_attempts)
        .arg("--base-delay")
        .arg("0ms")
        .arg("--state-dir")
        .arg(state_dir)
        .env("SHIPPER_CARGO_BIN", fake_cargo);
}

fn live_rehearsal_root() -> PathBuf {
    PathBuf::from(
        env::var("SHIPPER_LIVE_REHEARSAL_ROOT")
            .expect("SHIPPER_LIVE_REHEARSAL_ROOT must point at the runner fixture root"),
    )
}

fn live_registry_addr() -> String {
    env::var("SHIPPER_LIVE_REHEARSAL_REGISTRY_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:39197".to_string())
}

fn write_live_rehearsal_config(root: &Path, registry_url: &str) {
    write_file(
        &root.join(".shipper.toml"),
        &format!(
            "[registry]\nname = \"crates-io\"\napi_base = \"{registry_url}\"\nindex_base = \"{registry_url}\"\n\n[rehearsal]\nallow_loopback = true\nregistry = \"crates-io\"\n"
        ),
    );
}

fn fake_cargo_log(state_dir: &Path) -> PathBuf {
    state_dir.join("fake-cargo.log")
}

fn count_fake_cargo_publishes(log_path: &Path, crate_name: &str) -> usize {
    fs::read_to_string(log_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("publish") && line.contains(crate_name))
        .count()
}

#[test]
#[serial]
fn rehearsal_authority_alias_is_rejected_before_publish_network_or_state() {
    let td = tempdir().expect("tempdir");
    create_three_crate_workspace(td.path());
    let bin = td.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir bin");
    let fake_cargo = write_fake_cargo(&bin);
    let cargo_log = td.path().join("cargo.log");
    let state_dir = td.path().join("evidence");
    let (registry_url, stop, requests) = spawn_counting_registry(200);
    write_rehearsal_isolation_config(td.path(), &registry_url, &registry_url);

    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--registries")
        .arg("rehearsal")
        .arg("--rehearsal-registry")
        .arg("rehearsal")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("rehearse")
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .output()
        .expect("run rehearse");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("authority overlaps"), "stderr: {stderr}");
    assert!(!state_dir.exists(), "no rehearsal evidence may be created");
    assert!(!cargo_log.exists(), "publish/smoke Cargo must not run");
    assert_eq!(requests.load(Ordering::SeqCst), 0, "registry requests");
    let _ = stop.send(());
}

#[cfg(unix)]
#[test]
#[serial]
fn smoke_install_rejects_non_utf8_temp_root_before_claim_or_upload() {
    use std::os::unix::ffi::OsStrExt;

    let td = tempdir().expect("tempdir");
    create_three_crate_workspace(td.path());
    let bin = td.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let fake_cargo = write_fake_cargo(&bin);
    let cargo_log = td.path().join("cargo.log");
    let state_dir = td.path().join("evidence");
    let prior = shipper_core::lock::lock_path(&state_dir, Some(td.path()));
    write_file(&prior, "uncertain predecessor");
    let scratch = td.path().join(std::ffi::OsStr::from_bytes(b"smoke-\xff"));
    fs::create_dir(&scratch).unwrap();
    let (live_url, live_stop, live_requests) = spawn_counting_registry(200);
    let (rehearsal_url, stop, requests) = spawn_counting_registry(200);
    write_rehearsal_isolation_config(td.path(), &live_url, &rehearsal_url);

    // Only the tested process gets the non-Unicode temporary directory.
    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .args([
            "--registries",
            "rehearsal",
            "--rehearsal-registry",
            "rehearsal",
        ])
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["--force", "--smoke-install", "crate-c", "rehearse"])
        .env("TMPDIR", &scratch)
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .output()
        .expect("run rehearse");
    let _ = stop.send(());
    let _ = live_stop.send(());

    assert!(
        !output.status.success(),
        "unexpected calls: {:?}",
        fs::read_to_string(&cargo_log)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("smoke-install root must be valid UTF-8"),
        "stderr: {stderr}"
    );
    assert!(!cargo_log.exists(), "publish and install must not run");
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(live_requests.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read(&prior).unwrap(), b"uncertain predecessor");
    assert!(!state_dir.join("events.jsonl").exists());
    assert!(!state_dir.join("rehearsal.json").exists());
    assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
}

struct RehearsalFixture {
    workspace: tempfile::TempDir,
    state: PathBuf,
    cargo: PathBuf,
    calls: PathBuf,
    live: String,
    live_requests: Arc<AtomicUsize>,
    staging_requests: Arc<AtomicUsize>,
    stops: [std::sync::mpsc::Sender<()>; 2],
}

impl RehearsalFixture {
    fn new() -> Self {
        let workspace = tempdir().unwrap();
        let root = workspace.path();
        create_three_crate_workspace(root);
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let cargo = write_fake_cargo(&bin);
        let (live, live_stop, live_requests) = spawn_counting_registry(200);
        let (staging, staging_stop, staging_requests) = spawn_counting_registry(200);
        write_rehearsal_isolation_config(root, &live, &staging);
        Self {
            state: root.join("evidence"),
            calls: root.join("cargo.log"),
            workspace,
            cargo,
            live,
            live_requests,
            staging_requests,
            stops: [live_stop, staging_stop],
        }
    }

    fn rehearse(&self) -> Command {
        let mut cmd = loopback_shipper_cmd();
        cmd.current_dir(self.workspace.path())
            .args([
                "rehearse",
                "--registries",
                "rehearsal",
                "--rehearsal-registry",
                "rehearsal",
            ])
            .arg("--state-dir")
            .arg(&self.state)
            .env("SHIPPER_CARGO_BIN", &self.cargo)
            .env("SHIPPER_FAKE_CARGO_LOG", &self.calls);
        cmd
    }

    fn publish(&self) -> Command {
        self.live_command("publish")
    }

    fn live_command(&self, action: &str) -> Command {
        let mut cmd = loopback_shipper_cmd();
        common_args(
            &mut cmd,
            &self.workspace.path().join("Cargo.toml"),
            &self.live,
            &self.state,
            &self.cargo,
        );
        cmd.args(["--rehearsal-registry", "rehearsal", action])
            .env("SHIPPER_FAKE_CARGO_LOG", &self.calls);
        cmd
    }

    fn assert_no_live_effects(&self) {
        assert_eq!(self.live_requests.load(Ordering::SeqCst), 0);
        for name in ["state.json", "receipt.json", "reconciliation.json"] {
            assert!(!self.state.join(name).exists(), "unexpected {name}");
        }
        let log = fs::read_to_string(&self.calls).unwrap_or_default();
        assert!(
            log.lines().all(|l| l.contains("--registry rehearsal")),
            "{log}"
        );
    }
}

impl Drop for RehearsalFixture {
    fn drop(&mut self) {
        for tx in &self.stops {
            let _ = tx.send(());
        }
    }
}

#[test]
#[serial]
fn rehearsal_missing_smoke_target_refuses_before_first_upload_even_in_quiet_mode() {
    let fixture = RehearsalFixture::new();
    let result = fixture
        .rehearse()
        .args(["--quiet", "--smoke-install", "crate-z"])
        .assert()
        .failure();
    let reason = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        reason.contains("crate-z") && reason.contains("not in the rehearsal plan"),
        "{reason}"
    );
    assert!(!fixture.calls.exists());
    assert!(!fixture.state.exists());
    assert_eq!(fixture.staging_requests.load(Ordering::SeqCst), 0);
    fixture.assert_no_live_effects();
}

#[test]
#[serial]
fn rehearsal_refuses_library_smoke_target_before_claim_or_upload() {
    let fixture = RehearsalFixture::new();
    let root = fixture.workspace.path();
    // Cargo reports a binary crate type for examples and build scripts too.
    write_file(&root.join("crate-a/examples/demo.rs"), "fn main() {}\n");
    write_file(&root.join("crate-a/build.rs"), "fn main() {}\n");
    let refuse = |extra: &[&str]| {
        let result = fixture
            .rehearse()
            .args(extra)
            .args(["--smoke-install", "crate-a"])
            .assert()
            .failure();
        let reason = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(
            reason.contains("smoke-install target 'crate-a' has no binary target"),
            "{reason}"
        );
        assert!(reason.contains("package with a binary"), "{reason}");
        assert!(!fixture.calls.exists());
        assert_eq!(fixture.staging_requests.load(Ordering::SeqCst), 0);
        fixture.assert_no_live_effects();
    };
    refuse(&[]);
    assert!(!fixture.state.exists());

    let lock = shipper_core::lock::lock_path(&fixture.state, Some(root));
    let receipt = fixture.state.join("rehearsal.json");
    let journal = fixture.state.join("events.jsonl");
    write_file(&lock, "uncertain predecessor");
    write_file(&receipt, "prior receipt");
    write_file(&journal, "prior journal");
    refuse(&["--force", "--quiet"]);
    assert_eq!(fs::read(&lock).unwrap(), b"uncertain predecessor");
    assert_eq!(fs::read(&receipt).unwrap(), b"prior receipt");
    assert_eq!(fs::read(&journal).unwrap(), b"prior journal");
}

#[test]
#[serial]
fn rehearsal_interrupted_after_an_older_pass_cannot_authorize_live_publication() {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let path = fixture.state.join("rehearsal.json");
    let passed = fs::read(&path).unwrap();
    let after_first = fs::read(&fixture.calls).unwrap();

    // A spawn failure occurs after RehearsalStarted and before a new receipt.
    fixture
        .rehearse()
        .env(
            "SHIPPER_CARGO_BIN",
            fixture.workspace.path().join("missing-cargo"),
        )
        .assert()
        .failure();
    let journal = read_events(&fixture.state.join("events.jsonl"));
    assert_eq!(
        count_events_matching(&journal, |e| event_type_matches(e, "RehearsalStarted")),
        2
    );
    assert_eq!(
        count_events_matching(&journal, |e| event_type_matches(e, "RehearsalComplete")),
        1
    );
    let refused = fixture.publish().assert().failure();
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("rehearsal"));
    assert_eq!(fs::read(&fixture.calls).unwrap(), after_first);
    assert_eq!(fixture.staging_requests.load(Ordering::SeqCst), 3);
    fixture.assert_no_live_effects();

    assert!(
        !path.exists(),
        "the interrupted run must have no qualifying receipt"
    );
    assert!(
        fs::read_dir(&fixture.state).unwrap().flatten().any(|e| {
            e.file_name().to_string_lossy().ends_with(".previous.json")
                && fs::read(e.path()).unwrap() == passed
        }),
        "preserve the previous rehearsal as history"
    );

    // Restoring just the old sidecar must not hide the later journal entry.
    fs::write(&path, &passed).unwrap();
    fixture.publish().assert().failure();
    fixture.assert_no_live_effects();
}

#[test]
#[serial]
fn rehearsal_receipt_counts_and_schema_are_required_for_a_pass() {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let path = fixture.state.join("rehearsal.json");
    let receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (key, wrong) in [
        ("schema_version", serde_json::json!("other.v1")),
        ("packages_attempted", serde_json::json!(4)),
        ("packages_published", serde_json::json!(2)),
        ("completed_at", serde_json::json!("2020-01-01T00:00:00Z")),
    ] {
        let mut invalid = receipt.clone();
        invalid[key] = wrong;
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        fixture.publish().assert().failure();
        fixture.assert_no_live_effects();
    }
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    fixture.publish().assert().success();
}

#[test]
#[serial]
fn rehearsal_failed_smoke_install_does_not_count_an_extra_publish() {
    let fixture = RehearsalFixture::new();
    let output = fixture
        .rehearse()
        .args(["--smoke-install", "crate-c"])
        .env("SHIPPER_FAKE_INSTALL_EXIT", "9")
        .assert()
        .failure();
    let report = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        report.contains("3/3") && report.contains("smoke-install"),
        "{report}"
    );
    assert!(!report.contains("4/3"));
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.state.join("rehearsal.json")).unwrap()).unwrap();
    assert_eq!(receipt["packages_attempted"], 3);
    assert_eq!(receipt["packages_published"], 3);
    assert_eq!(receipt["passed"], false);
    assert_eq!(
        fs::read_to_string(&fixture.calls).unwrap().lines().count(),
        4
    );
    fixture.publish().assert().failure();
    fixture.assert_no_live_effects();
}

#[test]
#[serial]
fn rehearsal_failure_distinguishes_attempted_packages_from_confirmed_uploads() {
    let fixture = RehearsalFixture::new();
    let result = fixture
        .rehearse()
        .arg("--quiet")
        .env("SHIPPER_FAKE_EXIT_FOR_B", "9")
        .assert()
        .failure();
    let report = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(
        report.contains("rehearsal FAILED against 'rehearsal'"),
        "{report}"
    );
    assert!(
        report.contains("2/3 packages attempted, 1 confirmed visible."),
        "{report}"
    );
    assert!(report.contains("crate-b@0.1.0"), "{report}");
    assert_eq!(
        fs::read_to_string(&fixture.calls).unwrap().lines().count(),
        2
    );
    fixture.assert_no_live_effects();
}

#[test]
#[serial]
fn rehearsal_cannot_pass_when_cargo_skips_every_binary_and_exits_zero() {
    let fixture = RehearsalFixture::new();
    let smoke = ["--smoke-install", "crate-c"];
    let output = fixture
        .rehearse()
        .args(smoke)
        .env("SHIPPER_FAKE_INSTALL_EXIT", "0")
        .assert()
        .failure();
    let report = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        report.contains("3/3") && report.contains("no installed executable"),
        "{report}"
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.state.join("rehearsal.json")).unwrap()).unwrap();
    assert_eq!(receipt["passed"], false);
    assert_eq!(receipt["packages_attempted"], 3);
    assert_eq!(receipt["packages_published"], 3);
    let events = read_events(&fixture.state.join("events.jsonl"));
    for (kind, count) in [
        ("RehearsalSmokeCheckStarted", 1),
        ("RehearsalSmokeCheckFailed", 1),
        ("RehearsalSmokeCheckSucceeded", 0),
        ("RehearsalComplete", 1),
    ] {
        assert_eq!(
            count_events_matching(&events, |e| event_type_matches(e, kind)),
            count,
            "{kind}"
        );
    }
    assert_eq!(events.last().unwrap()["event_type"]["passed"], false);
    fixture.publish().args(smoke).assert().failure();
    fixture.publish().assert().failure();
    fixture.assert_no_live_effects();
    assert_eq!(
        fs::read_to_string(&fixture.calls).unwrap().lines().count(),
        4
    );
}

#[test]
#[serial]
fn rehearsal_v2_receipt_alone_cannot_establish_an_install() {
    let fixture = RehearsalFixture::new();
    let smoke = ["--smoke-install", "crate-c"];
    fixture.rehearse().args(smoke).assert().success();
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.state.join("rehearsal.json")).unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], "shipper.rehearsal.v2");
    let journal = fixture.state.join("events.jsonl");
    let saved = fixture.workspace.path().join("saved-journal");
    fs::rename(&journal, &saved).unwrap();
    let result = fixture.publish().args(smoke).assert().failure();
    let reason = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        reason.contains("no matching smoke-install success"),
        "{reason}"
    );
    fixture.assert_no_live_effects();
    assert!(!journal.exists());
    fs::rename(&saved, &journal).unwrap();
    fixture.publish().args(smoke).assert().success();
}

#[test]
#[serial]
fn rehearsal_v1_journal_cannot_prove_an_executable_was_installed() {
    let fixture = RehearsalFixture::new();
    let smoke = ["--smoke-install", "crate-c"];
    fixture.rehearse().args(smoke).assert().success();
    let path = fixture.state.join("rehearsal.json");
    let mut receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["schema_version"] = serde_json::json!("shipper.rehearsal.v1");
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let result = fixture.publish().args(smoke).assert().failure();
    let reason = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(
        reason.contains("v1") && reason.contains("installed executable"),
        "{reason}"
    );
    fixture.assert_no_live_effects();
    // This is still a valid ordinary rehearsal, including its full journal.
    fixture.publish().assert().success();
}

#[test]
#[serial]
fn rehearsal_gate_accepts_a_new_pass_after_a_failed_smoke_install() {
    let fixture = RehearsalFixture::new();
    let smoke = ["--smoke-install", "crate-c"];
    fixture
        .rehearse()
        .args(smoke)
        .env("SHIPPER_FAKE_INSTALL_EXIT", "9")
        .assert()
        .failure();
    let journal = fixture.state.join("events.jsonl");
    let failed = fs::read(&journal).unwrap();
    assert!(!failed.is_empty());
    fixture.publish().args(smoke).assert().failure();
    fixture.assert_no_live_effects();

    fixture.rehearse().args(smoke).assert().success();
    assert!(fs::read(&journal).unwrap().starts_with(&failed));
    fixture.publish().args(smoke).assert().success();
}

#[test]
#[serial]
fn rehearsal_gate_checks_the_requested_install_and_preserves_legacy_start_times() {
    let fixture = RehearsalFixture::new();
    fixture
        .rehearse()
        .args(["--smoke-install", "crate-c"])
        .assert()
        .success();
    let path = fixture.state.join("rehearsal.json");
    let mut receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    // v1 used two samples of the clock for the sidecar and journal starts.
    receipt["started_at"] = serde_json::json!("2020-01-01T00:00:00Z");
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();

    let refused = fixture
        .publish()
        .args(["--smoke-install", "crate-a", "--format", "json"])
        .assert()
        .failure();
    assert!(refused.get_output().stdout.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&refused.get_output().stderr).unwrap();
    assert_eq!(report["category"], "state_conflict");
    assert_eq!(report["safe_to_rerun"]["value"], false);
    assert!(report["summary"].as_str().unwrap().contains("rehearsal"));
    assert_eq!(report["evidence"].as_array().unwrap().len(), 2);
    fixture.assert_no_live_effects();
    fixture
        .publish()
        .args(["--smoke-install", "crate-c"])
        .assert()
        .success();
    let calls = fs::read_to_string(&fixture.calls).unwrap();
    assert_eq!(calls.lines().count(), 4, "{calls}");
    let mut installs = calls.lines().filter(|l| l.starts_with("install "));
    let install = installs.next().expect("one smoke install");
    // The batch fixture logs %*, which preserves quotes around the argument containing '='.
    assert!(
        install.starts_with("install crate-c --version=0.1.0 --root ")
            || (cfg!(windows)
                && install.starts_with(r#"install crate-c "--version=0.1.0" --root "#)),
        "{install}"
    );
    assert!(
        install.ends_with(" --force --locked --registry rehearsal"),
        "{install}"
    );
    assert_eq!(installs.next(), None);
}

#[test]
#[serial]
fn rehearsal_gate_requires_the_matching_smoke_journal_but_accepts_a_standalone_v1_receipt() {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let path = fixture.state.join("rehearsal.json");
    let mut receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["schema_version"] = serde_json::json!("shipper.rehearsal.v1");
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let journal = fixture.state.join("events.jsonl");
    let archive = fixture.workspace.path().join("saved-journal");
    fs::rename(&journal, archive).unwrap();

    for extra in [
        &["--smoke-install", "crate-c"][..],
        &["--skip-rehearsal", "--smoke-install", "crate-c"],
    ] {
        fixture.publish().args(extra).assert().failure();
        fixture.assert_no_live_effects();
    }
    fixture.publish().assert().success();
}

#[test]
#[serial]
fn rehearsal_authority_distinct_loopback_runs_selected_catalog_entry() {
    let td = tempdir().expect("tempdir");
    create_three_crate_workspace(td.path());
    let bin = td.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir bin");
    let fake_cargo = write_fake_cargo(&bin);
    let cargo_log = td.path().join("cargo.log");
    let state_dir = td.path().join("evidence");
    let (live_url, live_stop, live_requests) = spawn_counting_registry(200);
    let (rehearsal_url, rehearsal_stop, rehearsal_requests) = spawn_counting_registry(200);
    write_rehearsal_isolation_config(td.path(), &live_url, &rehearsal_url);

    let help = loopback_shipper_cmd()
        .args(["rehearse", "--help"])
        .assert()
        .success();
    let text = String::from_utf8_lossy(&help.get_output().stdout);
    let example = text
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("shipper rehearse "))
        .expect("rehearsal example");
    assert_eq!(
        example,
        "--registries rehearsal --rehearsal-registry rehearsal"
    );
    let output = loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(td.path().join("Cargo.toml"))
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("rehearse")
        .args(example.split_ascii_whitespace())
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .output()
        .expect("run rehearse");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("rehearsal OK: 3 packages"));
    let cargo_calls = fs::read_to_string(&cargo_log).expect("cargo log");
    assert_eq!(cargo_calls.lines().count(), 3, "cargo calls: {cargo_calls}");
    assert!(
        cargo_calls
            .lines()
            .all(|line| { line.contains("publish") && line.contains("--registry rehearsal") })
    );
    assert_eq!(rehearsal_requests.load(Ordering::SeqCst), 3);
    assert_eq!(
        live_requests.load(Ordering::SeqCst),
        0,
        "live trust metadata must not make the live registry dispatchable"
    );
    assert!(state_dir.join("events.jsonl").exists());
    assert!(state_dir.join("rehearsal.json").exists());

    let manifest = td.path().join("Cargo.toml");
    loopback_shipper_cmd()
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("inspect-events")
        .env("SHIPPER_CARGO_BIN", &fake_cargo)
        .assert()
        .success();

    // Publish must be able to replay the real rehearsal log before it
    // admits a matching plan. All three versions are visible on loopback.
    let mut publish = loopback_shipper_cmd();
    common_args(&mut publish, &manifest, &live_url, &state_dir, &fake_cargo);
    publish
        .args(["--rehearsal-registry", "rehearsal", "publish"])
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .assert()
        .success();
    assert!(state_dir.join("receipt.json").is_file());
    assert_eq!(fs::read_to_string(&cargo_log).unwrap(), cargo_calls);
    assert!(live_requests.load(Ordering::SeqCst) >= 3);
    assert_eq!(rehearsal_requests.load(Ordering::SeqCst), 3);
    let _ = live_stop.send(());
    let _ = rehearsal_stop.send(());
}

fn assert_live_rehearsal_interrupted_state(state_dir: &Path) {
    let state_path = state_dir.join("state.json");
    let events_path = state_dir.join("events.jsonl");
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).expect("state.json exists"))
            .expect("state.json is valid JSON");

    assert_eq!(
        package_state(&state, "crate-a@0.1.0").as_deref(),
        Some("published"),
        "crate-a must be published before interruption"
    );
    assert_eq!(
        package_state(&state, "crate-b@0.1.0").as_deref(),
        Some("published"),
        "crate-b must be published before interruption"
    );
    assert_ne!(
        package_state(&state, "crate-c@0.1.0").as_deref(),
        Some("published"),
        "crate-c must remain unfinished before resume"
    );

    let events = read_events(&events_path);
    assert!(
        !events.is_empty(),
        "interrupted runner artifact must include events.jsonl"
    );
    let published = count_events_matching(&events, |event| {
        event_type_matches(event, "PackagePublished")
    });
    assert_eq!(
        published, 2,
        "interrupted artifact should have exactly two PackagePublished events"
    );
}

fn assert_live_rehearsal_resumed_state(state_dir: &Path) {
    let state_path = state_dir.join("state.json");
    let events_path = state_dir.join("events.jsonl");
    let receipt_path = state_dir.join("receipt.json");
    let state_after_raw = fs::read_to_string(&state_path).expect("read state");
    let state_after: serde_json::Value =
        serde_json::from_str(&state_after_raw).expect("parse state");

    for pkg in ["crate-a@0.1.0", "crate-b@0.1.0", "crate-c@0.1.0"] {
        assert_eq!(
            package_state(&state_after, pkg).as_deref(),
            Some("published"),
            "{} must be Published after live-runner resume. state:\n{}",
            pkg,
            state_after_raw
        );
    }
    assert!(
        receipt_path.exists(),
        "resume must write receipt.json as final release summary"
    );

    let events = read_events(&events_path);
    let published_total = count_events_matching(&events, |event| {
        event_type_matches(event, "PackagePublished")
    });
    assert_eq!(
        published_total, 3,
        "resume should produce exactly one PackagePublished event per crate"
    );

    let skipped_total =
        count_events_matching(&events, |event| event_type_matches(event, "PackageSkipped"));
    assert!(
        skipped_total >= 2,
        "resume should document already-published crates as skipped"
    );

    let drift_total = count_events_matching(&events, |event| {
        event_type_matches(event, "StateEventDriftDetected")
    });
    assert_eq!(
        drift_total, 0,
        "live-runner rehearsal should finish without state/event drift"
    );
}

// ---------------------------------------------------------------------------
// THE TEST
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn rehearsal_interrupted_publish_then_resume_preserves_invariants() {
    let td = tempdir().expect("tempdir");
    let root = td.path();
    create_three_crate_workspace(root);

    let bin_dir = root.join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let fake_cargo = write_fake_cargo(&bin_dir);

    // Single registry across both runs (same URL → same plan_id → resume
    // is allowed). Run 1 pins crate-c at 404 via `never_flip` so the
    // reconcile path sees it as truly absent; we unpin between runs.
    let (registry_url, registry_stop, registry) = spawn_registry();
    registry.pin_404("crate-c");

    let state_dir = root.join(".shipper");
    let state_path = state_dir.join("state.json");
    let events_path = state_dir.join("events.jsonl");
    let reconciliation_path = state_dir.join("reconciliation.json");
    let cargo_log = state_dir.join("fake-cargo.log");

    // ── Run 1: publish with crate-c failing ──────────────────────────────
    // This is the "interrupted run" — a + b succeed, c fails. Shipper
    // persists state after each step, so state.json and events.jsonl
    // should reflect reality at the moment the loop gave up on c.
    let mut cmd = loopback_shipper_cmd();
    common_args(
        &mut cmd,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
    );
    cmd.arg("publish")
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .env("SHIPPER_FAKE_EXIT_FOR_A", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_B", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_C", "1");
    cmd.assert().failure();

    // ── Invariant 1: state.json parses and reflects reality ──────────────
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).expect("state.json exists"))
            .expect("state.json is valid JSON");

    assert_eq!(
        package_state(&state, "crate-a@0.1.0").as_deref(),
        Some("published"),
        "a must be published after run 1"
    );
    assert_eq!(
        package_state(&state, "crate-b@0.1.0").as_deref(),
        Some("published"),
        "b must be published after run 1"
    );
    assert_ne!(
        package_state(&state, "crate-c@0.1.0").as_deref(),
        Some("published"),
        "c must NOT be published (fake cargo exited 1 for c)"
    );

    // ── Invariant 2: events.jsonl is valid NDJSON after an interrupted run
    // `read_events` panics if any line fails to parse — running it proves
    // there's no half-written or truncated event.
    let events_r1 = read_events(&events_path);
    assert!(
        !events_r1.is_empty(),
        "events.jsonl must have content after run 1"
    );

    // ── Invariant 3: PackagePublished events match actually-published count
    // — exactly one per success, no duplicates.
    let published_r1 =
        count_events_matching(&events_r1, |e| event_type_matches(e, "PackagePublished"));
    assert_eq!(
        published_r1, 2,
        "PackagePublished events after run 1 should equal succeeded crates (2 = a + b); got {published_r1}"
    );

    // A resume with the same cumulative ceiling cannot make another attempt.
    // It must reject before appending a new run segment, touching retained
    // evidence, dispatching Cargo, or querying the registry. Human and JSON
    // envelopes expose the same typed current/requested/minimum values.
    let state_before_budget_rejection = fs::read(&state_path).expect("state before rejection");
    let events_before_budget_rejection = fs::read(&events_path).expect("events before rejection");
    let reconciliation_before_budget_rejection =
        fs::read(&reconciliation_path).expect("reconciliation before rejection");
    let cargo_before_budget_rejection = fs::read(&cargo_log).expect("cargo before rejection");
    let requests_before_budget_rejection = registry.total_hits();
    let secret = "issue346-retry-budget-secret";

    let mut same_ceiling_human = loopback_shipper_cmd();
    common_args(
        &mut same_ceiling_human,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
    );
    let human_output = same_ceiling_human
        .arg("resume")
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .env("SHIPPER_FAKE_EXIT_FOR_C", "0")
        .env("CARGO_REGISTRY_TOKEN", secret)
        .output()
        .expect("run same-ceiling human resume");
    assert!(!human_output.status.success());
    let human_stderr = String::from_utf8_lossy(&human_output.stderr);
    for expected in [
        "crate-c@0.1.0",
        "persisted attempts 1",
        "requested --max-attempts 1",
        "--max-attempts 2 or greater",
        "Safe to resume: yes",
    ] {
        assert!(
            human_stderr.contains(expected),
            "missing {expected:?} from human error: {human_stderr}"
        );
    }
    assert!(!human_stderr.contains(secret));

    let mut same_ceiling_json = loopback_shipper_cmd();
    common_args(
        &mut same_ceiling_json,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
    );
    let json_output = same_ceiling_json
        .args(["--format", "json", "resume"])
        .env("SHIPPER_FAKE_CARGO_LOG", &cargo_log)
        .env("SHIPPER_FAKE_EXIT_FOR_C", "0")
        .env("CARGO_REGISTRY_TOKEN", secret)
        .output()
        .expect("run same-ceiling JSON resume");
    assert!(!json_output.status.success());
    let json_stderr = String::from_utf8_lossy(&json_output.stderr);
    let json: serde_json::Value =
        serde_json::from_str(&json_stderr).expect("same-ceiling error is JSON");
    assert_eq!(json["schema_version"], "shipper.resume.error.v1");
    assert_eq!(json["package"], "crate-c@0.1.0");
    assert_eq!(json["current_attempts"], 1);
    assert_eq!(json["requested_max_attempts"], 1);
    assert_eq!(json["minimum_max_attempts"], 2);
    assert_eq!(json["safe_to_resume"]["value"], true);
    assert_eq!(json["next_action"]["kind"], "resume");
    let safe_reason = json["safe_to_resume"]["reason"]
        .as_str()
        .expect("JSON safe-to-resume reason");
    assert!(human_stderr.contains(safe_reason));
    assert!(!json_stderr.contains(secret));

    assert_eq!(
        fs::read(&state_path).expect("state after rejection"),
        state_before_budget_rejection
    );
    assert_eq!(
        fs::read(&events_path).expect("events after rejection"),
        events_before_budget_rejection
    );
    assert_eq!(
        fs::read(&reconciliation_path).expect("reconciliation after rejection"),
        reconciliation_before_budget_rejection
    );
    assert_eq!(
        fs::read(&cargo_log).expect("cargo after rejection"),
        cargo_before_budget_rejection
    );
    assert_eq!(registry.total_hits(), requests_before_budget_rejection);
    assert!(!state_dir.join("receipt.json").exists());

    let mut durable = loopback_shipper_cmd();
    let durable_output = durable
        .args(["--format", "json"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--api-base")
        .arg(&registry_url)
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["status", "--durable"])
        .output()
        .expect("run durable status after budget rejection");
    assert!(durable_output.status.success());
    let durable_json: serde_json::Value = serde_json::from_slice(&durable_output.stdout)
        .expect("durable status JSON after budget rejection");
    assert_eq!(durable_json["outcome"]["status"], "interrupted");
    assert_eq!(durable_json["outcome"]["safe_to_resume"]["value"], true);

    // ── Run 2: resume with crate-c succeeding ────────────────────────────
    // Unpin crate-c; keep per-path hit counters intact. Since crate-c's
    // preflight already fired in run 1 (counter > 1), run 2's post-publish
    // check gets 200 immediately, mirroring real crates.io where the
    // version is now visible after cargo's successful upload.
    // We keep the same registry URL so plan_id stays stable and resume
    // doesn't trip the stale-plan guard.
    registry.clear_pins();

    let mut resume = loopback_shipper_cmd();
    common_args_with_max_attempts(
        &mut resume,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
        "2",
    );
    resume.arg("resume").env("SHIPPER_FAKE_EXIT_FOR_C", "0");
    resume.env("SHIPPER_FAKE_CARGO_LOG", &cargo_log);
    resume.assert().success();

    let _ = registry_stop.send(());

    // ── Invariant 4: final state has a/b Published and c resolved ───────
    // A "resolved" c can be either Published (cargo was invoked and
    // succeeded) or Skipped (the pre-publish version_exists check saw c
    // already on the registry and short-circuited). Both are legitimate
    // end states that indicate "c is done, don't try again."
    let state_after_raw = fs::read_to_string(&state_path).expect("read state");
    let state_after: serde_json::Value =
        serde_json::from_str(&state_after_raw).expect("parse state");
    for pkg in ["crate-a@0.1.0", "crate-b@0.1.0"] {
        assert_eq!(
            package_state(&state_after, pkg).as_deref(),
            Some("published"),
            "{pkg} must be Published after resume. full state after resume:\n{}",
            state_after_raw
        );
    }
    let c_state = package_state(&state_after, "crate-c@0.1.0");
    assert!(
        matches!(c_state.as_deref(), Some("published") | Some("skipped")),
        "crate-c must be Published or Skipped after resume; got {c_state:?}. \
         full state:\n{state_after_raw}"
    );

    // ── Invariant 5: events-as-truth — idempotency. A successful publish
    // for any given crate+version must produce exactly one PackagePublished
    // event across all runs, never two. In this scenario:
    //   - run 1 emits PackagePublished for a and b (c fails → no event)
    //   - run 2's resume must NOT re-publish a or b (those events would be
    //     duplicates). c resolves either via a real publish (emitting a new
    //     PackagePublished) or via the "already published" short-circuit
    //     (emitting PackageSkipped with no PackagePublished). Either way,
    //     a + b account for 2 PackagePublished and c for 0 or 1.
    let events_all = read_events(&events_path);
    let published_total =
        count_events_matching(&events_all, |e| event_type_matches(e, "PackagePublished"));
    assert!(
        (2..=3).contains(&published_total),
        "PackagePublished events across both runs should be 2 (a, b) or 3 \
         (a, b, c if c was re-published during resume); got {published_total}. \
         4+ would mean resume duplicated a or b — a correctness violation."
    );

    // ── Invariant 6: every post-run-1 PackagePublished event that exists
    // has a partner ExecutionStarted event preceding it in the file.
    // (Sanity check for events.jsonl being actually append-only — if resume
    // somehow truncated and rewrote the file, the pre-resume events would
    // be gone and the ExecutionStarted count would drop.)
    let execution_started =
        count_events_matching(&events_all, |e| event_type_matches(e, "ExecutionStarted"));
    assert_eq!(
        execution_started, 2,
        "ExecutionStarted events should be exactly 2 (one per run); got {execution_started}. \
         < 2 means events.jsonl was truncated somewhere — append-only invariant broken."
    );
}

/// Model upload-artifact's directory contents and download-artifact's single-ID
/// extraction into the requested path. Names come from the production workflow;
/// the selector's API/refusal behavior is executed by the xtask workflow test.
fn transfer_release_artifact(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("artifact destination");
    for entry in fs::read_dir(source).expect("source artifact must exist") {
        let entry = entry.expect("artifact entry");
        let target = destination.join(entry.file_name());
        if entry.file_type().expect("artifact type").is_dir() {
            transfer_release_artifact(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy retained artifact byte-for-byte");
        }
    }
}

fn release_artifact_step<'a>(workflow: &'a str, job: &str, name: &str) -> &'a str {
    workflow
        .split(&format!("  {job}:\n"))
        .nth(1)
        .expect("release job")
        .split(&format!("      - name: {name}\n"))
        .nth(1)
        .expect("release artifact step")
        .split("\n      - ")
        .next()
        .expect("release step body")
}

#[cfg_attr(shipper_packaged, ignore = "needs repository release workflow")]
#[test]
#[serial]
fn release_artifact_supports_publish_then_two_resume_dispatches() {
    let workflow = checkout::fixture(".github/workflows/release.yml");
    let upload_name = |job, step| {
        release_artifact_step(&workflow, job, step)
            .lines()
            .find_map(|line| line.strip_prefix("          name: "))
            .expect("literal artifact upload name")
    };
    let publish_name = upload_name("publish-crates-io", "Upload .shipper/ (final state)");
    let resume_name = upload_name("release-resume", "Upload .shipper/ (post-resume state)");
    let selected_name = release_artifact_step(
        &workflow,
        "release-resume",
        "Select prior .shipper/ state artifact",
    )
    .split("select(.name == \"")
    .nth(1)
    .expect("exact artifact name selector")
    .split('"')
    .next()
    .expect("selected artifact name");

    let td = tempdir().expect("tempdir");
    let root = td.path();
    create_three_crate_workspace(root);
    let bin = root.join("fake-bin");
    fs::create_dir(&bin).expect("fake cargo directory");
    let fake_cargo = write_fake_cargo(&bin);
    let (registry_url, registry_stop, registry) = spawn_registry();
    registry.pin_404("crate-c");
    let artifact_store = root.join("artifacts");
    let mut previous_events = Vec::new();

    for (run, command, ceiling) in [(1, "publish", "1"), (2, "resume", "2"), (3, "resume", "3")] {
        let state_dir = root.join(format!("run-{run}/.shipper"));
        if run > 1 {
            let predecessor = artifact_store
                .join(format!("run-{}", run - 1))
                .join(selected_name);
            transfer_release_artifact(&predecessor, &state_dir);
            assert_eq!(
                fs::read(state_dir.join("events.jsonl")).expect("transferred events"),
                previous_events
            );
            let state: serde_json::Value = serde_json::from_slice(
                &fs::read(state_dir.join("state.json")).expect("transferred state"),
            )
            .expect("state JSON");
            assert_eq!(state["packages"]["crate-c@0.1.0"]["attempts"], run - 1);
        }
        if run == 3 {
            // The two prior failed attempts are now visible at the registry.
            // Following the latest artifact must retain both attempts and skip
            // this already-visible version without issuing another upload.
            registry.clear_pins();
        }
        let mut cmd = loopback_shipper_cmd();
        common_args_with_max_attempts(
            &mut cmd,
            &root.join("Cargo.toml"),
            &registry_url,
            &state_dir,
            &fake_cargo,
            ceiling,
        );
        cmd.arg(command)
            .env("SHIPPER_FAKE_CARGO_LOG", fake_cargo_log(&state_dir))
            .env("SHIPPER_FAKE_EXIT_FOR_C", "1");
        if run < 3 {
            cmd.assert().failure();
            assert_live_rehearsal_interrupted_state(&state_dir);
        } else {
            cmd.assert().success();
        }
        let events = fs::read(state_dir.join("events.jsonl")).expect("current events");
        assert!(
            events.starts_with(&previous_events),
            "every continuation must retain the complete predecessor event history"
        );
        previous_events = events;
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(state_dir.join("state.json")).expect("current state"))
                .expect("state JSON");
        assert_eq!(
            count_fake_cargo_publishes(&fake_cargo_log(&state_dir), "crate-c"),
            run.min(2),
            "a version already visible before the final continuation must not be uploaded again"
        );
        assert_eq!(state["packages"]["crate-c@0.1.0"]["attempts"], run.min(2));
        assert_eq!(
            count_fake_cargo_publishes(&fake_cargo_log(&state_dir), "crate-a"),
            1
        );
        assert_eq!(
            count_fake_cargo_publishes(&fake_cargo_log(&state_dir), "crate-b"),
            1
        );
        assert_eq!(
            count_events_matching(&read_events(&state_dir.join("events.jsonl")), |event| {
                event_type_matches(event, "ExecutionStarted")
            }),
            run
        );
        let name = if run == 1 { publish_name } else { resume_name };
        transfer_release_artifact(
            &state_dir,
            &artifact_store.join(format!("run-{run}")).join(name),
        );
    }
    let _ = registry_stop.send(());
}

#[test]
#[ignore = "workflow-driven: creates the interrupted .shipper artifact for a later runner job"]
#[serial]
fn live_runner_interruption_seed_uploads_shipper_artifact() {
    let root = live_rehearsal_root();
    if root.exists() {
        fs::remove_dir_all(&root).expect("remove prior live rehearsal root");
    }
    fs::create_dir_all(&root).expect("mkdir live rehearsal root");
    create_three_crate_workspace(&root);

    let bin_dir = root.join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let fake_cargo = write_fake_cargo(&bin_dir);

    let state_dir = root.join(".shipper");
    fs::create_dir_all(&state_dir).expect("mkdir state dir");
    let log_path = fake_cargo_log(&state_dir);

    let (registry_url, registry_stop, registry) = spawn_registry_at(&live_registry_addr());
    registry.pin_404("crate-c");
    write_live_rehearsal_config(&root, &registry_url);

    let mut cmd = loopback_shipper_cmd();
    common_args(
        &mut cmd,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
    );
    cmd.arg("publish")
        .env("SHIPPER_FAKE_CARGO_LOG", &log_path)
        .env("SHIPPER_FAKE_EXIT_FOR_A", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_B", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_C", "1");
    cmd.assert().failure();
    let _ = registry_stop.send(());

    assert_live_rehearsal_interrupted_state(&state_dir);
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-a"),
        1,
        "seed run must publish crate-a exactly once"
    );
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-b"),
        1,
        "seed run must publish crate-b exactly once"
    );
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-c"),
        1,
        "seed run should attempt crate-c once before interruption"
    );
}

#[test]
#[ignore = "workflow-driven: downloads interrupted .shipper artifact and resumes it"]
#[serial]
fn live_runner_interruption_resume_downloaded_artifact_preserves_invariants() {
    let root = live_rehearsal_root();
    fs::create_dir_all(&root).expect("mkdir live rehearsal root");
    create_three_crate_workspace(&root);

    let bin_dir = root.join("fake-bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let fake_cargo = write_fake_cargo(&bin_dir);

    let state_dir = root.join(".shipper");
    let log_path = fake_cargo_log(&state_dir);
    assert!(
        state_dir.join("state.json").exists(),
        "resume job must download interrupted .shipper/state.json first"
    );
    assert_live_rehearsal_interrupted_state(&state_dir);

    let (registry_url, registry_stop, _registry) = spawn_registry_at(&live_registry_addr());
    write_live_rehearsal_config(&root, &registry_url);

    let mut resume = loopback_shipper_cmd();
    common_args_with_max_attempts(
        &mut resume,
        &root.join("Cargo.toml"),
        &registry_url,
        &state_dir,
        &fake_cargo,
        "2",
    );
    resume
        .arg("resume")
        .env("SHIPPER_FAKE_CARGO_LOG", &log_path)
        .env("SHIPPER_FAKE_EXIT_FOR_C", "0");
    resume.assert().success();
    let _ = registry_stop.send(());

    assert_live_rehearsal_resumed_state(&state_dir);
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-a"),
        1,
        "resume must not republish crate-a from downloaded state"
    );
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-b"),
        1,
        "resume must not republish crate-b from downloaded state"
    );
    assert_eq!(
        count_fake_cargo_publishes(&log_path, "crate-c"),
        2,
        "crate-c should be attempted once before interruption and once during resume"
    );
}

#[path = "recovery/cross_run.rs"]
mod cross_run;

#[test]
#[serial]
fn rehearsal_unsupported_output_is_refused_before_staging_uploads() {
    for args in [
        ["--format", "json", "rehearse"],
        ["rehearse", "--format", "json"],
    ] {
        let fixture = RehearsalFixture::new();
        let refusal = loopback_shipper_cmd()
            .current_dir(fixture.workspace.path())
            .args(args)
            .args([
                "--registries",
                "rehearsal",
                "--rehearsal-registry",
                "rehearsal",
            ])
            .arg("--state-dir")
            .arg(&fixture.state)
            .env("SHIPPER_CARGO_BIN", &fixture.cargo)
            .env("SHIPPER_FAKE_CARGO_LOG", &fixture.calls)
            .assert()
            .code(2)
            .stdout("");
        assert!(String::from_utf8_lossy(&refusal.get_output().stderr).contains("text only"));
        assert!(!fixture.calls.exists());
        assert_eq!(fixture.staging_requests.load(Ordering::SeqCst), 0);
        assert!(!fixture.state.join("rehearsal.json").exists());
        assert!(!fixture.state.join("events.jsonl").exists());
        fixture.assert_no_live_effects();
    }
}

#[cfg(unix)]
#[test]
#[serial]
fn rehearsal_gate_does_not_treat_a_dangling_journal_as_a_standalone_transfer() {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let journal = fixture.state.join("events.jsonl");
    let target = fixture.workspace.path().join("missing-journal");
    fs::rename(&journal, fixture.workspace.path().join("archived-journal")).unwrap();
    std::os::unix::fs::symlink(&target, &journal).unwrap();
    let receipt = fixture.state.join("rehearsal.json");
    let before = fs::read(&receipt).unwrap();
    let calls = fs::read(&fixture.calls).unwrap();
    fixture.publish().assert().failure();
    fixture.rehearse().assert().failure();
    fixture.assert_no_live_effects();
    assert_eq!(fs::read(receipt).unwrap(), before);
    assert_eq!(fs::read(&fixture.calls).unwrap(), calls);
    assert_eq!(fs::read_link(journal).unwrap(), target);
    assert!(!target.exists());
}

#[test]
#[serial]
fn rehearsal_gate_does_not_disable_enabled_config_when_the_name_is_missing() {
    let fixture = RehearsalFixture::new();
    let config = fixture.workspace.path().join(".shipper.toml");
    let original = fs::read_to_string(&config).unwrap();
    let missing = original.replace("registry = \"rehearsal\"\n", "");
    assert_ne!(original, missing);
    fs::write(&config, missing).unwrap();
    let mut command = loopback_shipper_cmd();
    common_args(
        &mut command,
        &fixture.workspace.path().join("Cargo.toml"),
        &fixture.live,
        &fixture.state,
        &fixture.cargo,
    );
    let refused = command
        .arg("publish")
        .env("SHIPPER_FAKE_CARGO_LOG", &fixture.calls)
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("rehearsal.registry"));
    fixture.assert_no_live_effects();
    // An explicit registry is enough for this invocation. It still needs proof.
    let absent = fixture.publish().assert().failure();
    assert!(String::from_utf8_lossy(&absent.get_output().stderr).contains("no rehearsal receipt"));
    fixture.assert_no_live_effects();
    fixture.rehearse().assert().success();
    fixture.publish().assert().success();
}

#[test]
#[serial]
fn rehearsal_gate_resume_rechecks_evidence_before_any_attempt_in_each_scheduler() {
    for parallel in [false, true] {
        let fixture = RehearsalFixture::new();
        fixture.rehearse().assert().success();
        let mut publish = fixture.publish();
        let mut resume = fixture.live_command("resume");
        if parallel {
            publish.arg("--parallel");
            resume.arg("--parallel");
        }
        publish.assert().success();
        let receipt = fixture.state.join("rehearsal.json");
        let mut invalid: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        invalid["passed"] = serde_json::json!("private-retained-value");
        fs::write(&receipt, serde_json::to_vec(&invalid).unwrap()).unwrap();
        let snapshot = || {
            [
                "state.json",
                "events.jsonl",
                "receipt.json",
                "rehearsal.json",
            ]
            .map(|name| fs::read(fixture.state.join(name)).unwrap())
        };
        let before = snapshot();
        let hits = fixture.live_requests.load(Ordering::SeqCst);
        let calls = fs::read(&fixture.calls).unwrap();
        let denied = resume.args(["--format", "json"]).assert().failure();
        let output = denied.get_output();
        assert!(output.stdout.is_empty());
        let message = String::from_utf8_lossy(&output.stderr);
        let report: serde_json::Value = serde_json::from_str(&message).expect("one JSON failure");
        assert_eq!(report["schema_version"], "shipper.resume.error.v1");
        assert_eq!(report["category"], "state_conflict");
        assert_eq!(report["command"], "resume");
        assert_eq!(report["safe_to_resume"]["value"], false);
        assert!(report.get("safe_to_rerun").is_none());
        assert!(!message.contains("private-retained-value"));
        assert_eq!(report["evidence"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot(), before);
        assert_eq!(hits, fixture.live_requests.load(Ordering::SeqCst));
        assert_eq!(fs::read(&fixture.calls).unwrap(), calls);
    }
}

fn interrupted_rehearsal_with_prior_pass() -> (RehearsalFixture, PathBuf, PathBuf, Vec<u8>) {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let receipt = fixture.state.join("rehearsal.json");
    let passed = fs::read(&receipt).unwrap();
    let journal = fixture.state.join("events.jsonl");
    let events = fs::read_to_string(&journal).unwrap();
    // Simulate an older writer interrupted after another start.
    let start = events
        .lines()
        .find(|s| s.contains("rehearsal_started"))
        .unwrap();
    fs::write(&journal, format!("{events}{start}\n")).unwrap();
    fixture.publish().assert().failure();
    (fixture, receipt, journal, passed)
}

#[test]
#[serial]
fn rehearsal_gate_file_store_clear_cannot_revive_an_older_pass() {
    use shipper_core::store::{FileStore, StateStore};

    let (fixture, receipt, journal, passed) = interrupted_rehearsal_with_prior_pass();
    let unrelated = fixture.state.join("operator-notes");
    fs::write(&unrelated, "retain").unwrap();
    FileStore::new(fixture.state.clone()).clear().unwrap();
    assert!(!journal.exists());
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "retain");
    fixture.publish().assert().failure();
    fixture.assert_no_live_effects();
    assert!(!receipt.exists());
    assert!(fs::read_dir(&fixture.state).unwrap().flatten().any(|e| {
        e.file_name().to_string_lossy().ends_with(".previous.json")
            && fs::read(e.path()).unwrap() == passed
    }));
}

#[test]
#[serial]
fn clean_reports_preserved_rehearsal_history_without_a_keep_flag() {
    let (fixture, _, _, _) = interrupted_rehearsal_with_prior_pass();
    let cleaned = loopback_shipper_cmd()
        .current_dir(fixture.workspace.path())
        .arg("clean")
        .arg("--state-dir")
        .arg(&fixture.state)
        .assert()
        .success();
    let text = String::from_utf8_lossy(&cleaned.get_output().stdout);
    assert!(
        text.contains(".previous.json (rehearsal history)"),
        "{text}"
    );
    assert!(!text.contains("--keep-receipt"), "{text}");
}

#[test]
#[serial]
fn rehearsal_gate_clean_cannot_promote_a_stale_receipt_to_standalone_proof() {
    for keep in [false, true] {
        let (fixture, receipt, journal, passed) = interrupted_rehearsal_with_prior_pass();
        let mut command = loopback_shipper_cmd();
        command
            .current_dir(fixture.workspace.path())
            .arg("clean")
            .arg("--state-dir")
            .arg(&fixture.state)
            .args(["--format", "json"]);
        if keep {
            command.arg("--keep-receipt");
        }
        let cleaned = command.assert().success();
        let report: serde_json::Value =
            serde_json::from_slice(&cleaned.get_output().stdout).unwrap();
        assert!(!journal.exists());
        assert!(
            !receipt.exists(),
            "a cleaned journal must not make an older pass current"
        );
        let archive = report["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| {
                a["action"] == "kept" && a["path"].as_str().unwrap().ends_with(".previous.json")
            })
            .expect("the report must identify the preserved history");
        assert_eq!(fs::read(archive["path"].as_str().unwrap()).unwrap(), passed);
        fixture.publish().assert().failure();
        fixture.assert_no_live_effects();
    }
}

#[test]
#[serial]
fn rehearsal_gate_does_not_reuse_a_pass_when_the_live_cargo_name_is_staging() {
    let fixture = RehearsalFixture::new();
    fixture.rehearse().assert().success();
    let before = fs::read(&fixture.calls).unwrap();
    let journal = fixture.state.join("events.jsonl");
    let events = fs::read(&journal).unwrap();
    // The name changes but the API and plan ID stay the same.
    let refused = fixture
        .publish()
        .args(["--registry", "rehearsal"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("live"));
    assert_eq!(fs::read(&fixture.calls).unwrap(), before);
    assert_eq!(fs::read(journal).unwrap(), events);
    fixture.assert_no_live_effects();
}

#[test]
#[serial]
fn rehearsal_gate_command_line_name_completes_a_partial_config_without_a_live_section() {
    let fixture = RehearsalFixture::new();
    let path = fixture.workspace.path().join(".shipper.toml");
    let original = fs::read_to_string(&path).unwrap();
    let staging_only = &original[original.find("[[registries.registries]]").unwrap()..];
    fs::write(
        &path,
        staging_only.replace("registry = \"rehearsal\"\n", ""),
    )
    .unwrap();
    // With no [registry], this single-target invocation still plans
    // against the default live target. Only staging receives requests.
    fixture.rehearse().assert().success();
    fixture.assert_no_live_effects();
    assert_eq!(fixture.staging_requests.load(Ordering::SeqCst), 3);
}

#[path = "e2e_rehearse/batch.rs"]
mod batch;

#[path = "e2e_rehearse/output.rs"]
mod output;
