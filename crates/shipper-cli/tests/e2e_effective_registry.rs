//! Effective registry planning must agree across inspection and execution.
//! All registry traffic stays on loopback. Fake Cargo creates visibility
//! markers only after a successful simulated upload, never from a probe count.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::{TempDir, tempdir};
use tiny_http::{Response, Server, StatusCode};

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, text).expect("write fixture");
}

struct Fixture {
    root: TempDir,
    fake_cargo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempdir().expect("workspace");
        write(
            &root.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"common\", \"private-only\"]\nresolver = \"2\"\n",
        );
        for (name, extra) in [
            ("common", ""),
            (
                "private-only",
                "publish = [\"private-reg\"]\n\n[dependencies]\ncommon = { path = \"../common\", version = \"0.1.0\" }\n",
            ),
        ] {
            write(
                &root.path().join(name).join("Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
                ),
            );
            write(
                &root.path().join(name).join("src/lib.rs"),
                "pub fn demo() {}\n",
            );
        }
        write(
            &root.path().join("empty.toml"),
            "schema_version = \"shipper.config.v1\"\n",
        );
        fs::create_dir(root.path().join("cargo-home")).expect("isolated Cargo home");
        let fake_cargo = write_fake_cargo(root.path());
        Self { root, fake_cargo }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn command(&self) -> Command {
        self.command_with_format("json")
    }

    fn command_with_format(&self, format: &str) -> Command {
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"));
        command
            .current_dir(self.root())
            .timeout(Duration::from_secs(20))
            .args([
                "--format",
                format,
                "--allow-dirty",
                "--skip-ownership-check",
            ])
            .env("CARGO_HOME", self.root().join("cargo-home"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("SHIPPER_CARGO_BIN", &self.fake_cargo)
            .env("SHIPPER_TEST_CARGO_LOG", self.root().join("cargo.log"))
            .env("SHIPPER_TEST_MARKERS", self.root().join("markers"))
            .env_remove("SHIPPER_ENCRYPT_KEY")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
            .env_remove("CARGO_REGISTRIES_PRIVATE_REG_TOKEN");
        command
    }

    fn config(&self, api: &str) {
        write(
            &self.root().join(".shipper.toml"),
            &format!(
                "schema_version = \"shipper.config.v1\"\n[registry]\nname = \"private-reg\"\napi_base = \"{api}\"\nindex_base = \"{api}\"\n"
            ),
        );
    }

    fn catalog(&self, public_api: &str, private_api: &str) {
        write(
            &self.root().join(".shipper.toml"),
            &format!(
                "schema_version = \"shipper.config.v1\"\n\
                 [[registries.registries]]\nname = \"crates-io\"\napi_base = \"{public_api}\"\nindex_base = \"{public_api}\"\n\
                 [[registries.registries]]\nname = \"private-reg\"\napi_base = \"{private_api}\"\nindex_base = \"{private_api}\"\n"
            ),
        );
    }

    fn assert_no_execution(&self) {
        assert!(
            !self.root().join("cargo.log").exists(),
            "no Cargo publish or dry-run"
        );
        assert!(
            !self.root().join(".shipper").exists(),
            "no command state or events"
        );
        assert!(
            !self.root().join("markers").exists(),
            "no simulated uploads"
        );
    }
}

fn json(command: &mut Command) -> Value {
    let output = command.assert().success().get_output().stdout.clone();
    serde_json::from_slice(&output).expect("one JSON document")
}

fn package_names(report: &Value) -> Vec<&str> {
    report["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|package| package["name"].as_str().expect("package name"))
        .collect()
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn unavailable_workspace_config_never_falls_back_to_the_public_registry() {
    use std::os::unix::fs::symlink;

    for destination in ["missing.toml", ".shipper.toml"] {
        let fixture = Fixture::new();
        let link = fixture.root().join(".shipper.toml");
        fixture.config("https://private.example/api");
        fs::rename(&link, fixture.root().join("settings.toml")).unwrap();
        symlink(destination, &link).unwrap();

        let server = LocalRegistry::new(&fixture, "crates-io");
        for command in ["plan", "preflight", "publish", "resume"] {
            let mut cmd = fixture.command();
            cmd.args(["--manifest-path", "private-only/Cargo.toml", "--quiet"]);
            if command != "plan" {
                cmd.args(["--allow-loopback", "--api-base", &server.api]);
            }
            cmd.arg(command)
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicates::str::contains(".shipper.toml"));
            assert_eq!(fs::read_link(&link).unwrap(), Path::new(destination));
            fixture.assert_no_execution();
            server.assert_no_requests();
        }

        let plan = json(
            fixture
                .command()
                .args(["plan", "--config", "settings.toml"]),
        );
        assert_eq!(plan["registry"]["name"], "private-reg");
        assert_eq!(package_names(&plan), ["common", "private-only"]);
        fixture.assert_no_execution();
        server.assert_no_requests();
    }
}

#[test]
#[serial_test::serial]
fn config_and_flags_plan_the_same_private_selection_and_existing_id_contract() {
    let fixture = Fixture::new();
    fixture.config("https://private.example/api");
    let configured = json(
        fixture
            .command()
            .args(["plan", "--package", "private-only"]),
    );
    assert_eq!(package_names(&configured), ["common", "private-only"]);
    assert_eq!(
        configured["packages"][1]["dependencies"],
        serde_json::json!(["common@0.1.0"])
    );
    // SHA256(API + '\n' + ordered name@version lines), the existing contract.
    assert_eq!(
        configured["plan_id"],
        "57b43f48642db4a8b672ff5971b1be891c5a4de7fdc29db63a135ca39e301ba9"
    );

    let explicit = json(fixture.command().args([
        "--config",
        "empty.toml",
        "--registry",
        "private-reg",
        "--api-base",
        "https://private.example/api",
        "plan",
        "--package",
        "private-only",
    ]));
    assert_eq!(
        configured, explicit,
        "config and flags must produce identical reports"
    );

    let member = json(
        fixture
            .command()
            .args(["--manifest-path"])
            .arg(fixture.root().join("private-only/Cargo.toml"))
            .current_dir(fixture.root().join("private-only"))
            .args(["plan", "--package", "private-only"]),
    );
    assert_eq!(
        configured, member,
        "discover config at the actual workspace root"
    );

    let config_path = fixture.root().join("explicit.toml");
    fs::rename(fixture.root().join(".shipper.toml"), &config_path).expect("move config");
    let explicit_config = json(fixture.command().arg("--config").arg(&config_path).args([
        "plan",
        "--package",
        "private-only",
    ]));
    assert_eq!(configured, explicit_config);

    let changed = json(fixture.command().arg("--config").arg(&config_path).args([
        "--api-base",
        "https://other.example/api",
        "plan",
        "--package",
        "private-only",
    ]));
    assert_eq!(package_names(&changed), package_names(&configured));
    assert_eq!(
        changed["plan_id"],
        "440e9c2bc21a4614545ba65c7a74a41dc563ea81a166295c0c7df0357c8b7508"
    );
    fixture.assert_no_execution();
}

struct LocalRegistry {
    api: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl LocalRegistry {
    fn new(fixture: &Fixture, name: &str) -> Self {
        let server = Server::http("127.0.0.1:0").expect("loopback registry");
        let api = format!("http://{}", server.server_addr());
        let markers = fixture.root().join("markers").join(name);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let requests_in_thread = Arc::clone(&requests);
        let stop_in_thread = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_mins(1);
            while !stop_in_thread.load(Ordering::Relaxed) && Instant::now() < deadline {
                let Some(request) = server
                    .recv_timeout(Duration::from_millis(50))
                    .expect("receive")
                else {
                    continue;
                };
                let path = request.url().to_string();
                assert_eq!(request.method().as_str(), "GET", "no registry mutations");
                requests_in_thread
                    .lock()
                    .expect("requests")
                    .push(path.clone());
                if path == "/sparse/co/mm/common" {
                    request
                        .respond(Response::from_string(
                            r#"{"name":"common","vers":"0.1.0","yanked":false}"#,
                        ))
                        .expect("sparse response");
                    continue;
                }
                let package = path
                    .strip_prefix("/api/v1/crates/")
                    .and_then(|tail| tail.split('/').next());
                let visible = package.is_some_and(|package| markers.join(package).exists());
                request
                    .respond(
                        Response::from_string("{}").with_status_code(StatusCode(if visible {
                            200
                        } else {
                            404
                        })),
                    )
                    .expect("respond");
            }
        });
        Self {
            api,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn assert_no_requests(&self) {
        assert!(
            self.requests.lock().expect("requests").is_empty(),
            "planning/refusal must not contact the registry"
        );
    }
}

impl Drop for LocalRegistry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .expect("registry thread")
            .join()
            .expect("join registry");
    }
}

fn write_fake_cargo(root: &Path) -> PathBuf {
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("fake-cargo");
        write(
            &path,
            r#"#!/usr/bin/env sh
printf '%s\n' "$*" >> "$SHIPPER_TEST_CARGO_LOG"
[ "$1" = publish ] || exit 0
registry=crates-io
package=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run) exit 0 ;;
    --registry) shift; registry="$1" ;;
    -p|--package) shift; package="$1" ;;
  esac
  shift
done
if [ "$package" = private-only ] && [ "${SHIPPER_TEST_FAIL_PRIVATE:-0}" = 1 ]; then
  echo 'network timeout while uploading' >&2
  exit 1
fi
[ -n "$package" ] || exit 1
mkdir -p "$SHIPPER_TEST_MARKERS/$registry"
: > "$SHIPPER_TEST_MARKERS/$registry/$package"
"#,
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("executable");
        path
    }
    #[cfg(windows)]
    {
        let path = root.join("fake-cargo.cmd");
        write(
            &path,
            r#"@echo off
setlocal EnableDelayedExpansion
echo %*>>"%SHIPPER_TEST_CARGO_LOG%"
if not "%1"=="publish" exit /b 0
set registry=crates-io
set package=
:args
if "%1"=="" goto publish
if "%1"=="--dry-run" exit /b 0
if "%1"=="--registry" (set registry=%2& shift)
if "%1"=="-p" (set package=%2& shift)
if "%1"=="--package" (set package=%2& shift)
shift
goto args
:publish
if "!package!"=="private-only" if "%SHIPPER_TEST_FAIL_PRIVATE%"=="1" (
  echo network timeout while uploading 1>&2
  exit /b 1
)
if "!package!"=="" exit /b 1
if not exist "%SHIPPER_TEST_MARKERS%\!registry!" mkdir "%SHIPPER_TEST_MARKERS%\!registry!"
type nul > "%SHIPPER_TEST_MARKERS%\!registry!\!package!"
exit /b 0
"#,
        );
        path
    }
}

#[test]
#[serial_test::serial]
fn one_catalog_target_agrees_with_flags_status_and_preflight() {
    let fixture = Fixture::new();
    let registry = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog("https://crates.io", &registry.api);
    let planned =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "private-reg", "plan"]),
        );
    let explicit = json(fixture.command().args([
        "--allow-loopback",
        "--registry",
        "private-reg",
        "--api-base",
        &registry.api,
        "plan",
    ]));
    assert_eq!(planned, explicit);
    assert_eq!(package_names(&planned), ["common", "private-only"]);
    registry.assert_no_requests();
    fixture.assert_no_execution();

    let status =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "private-reg", "status"]),
        );
    assert_eq!(status["plan_id"], planned["plan_id"]);
    assert_eq!(
        package_names(&status["registries"][0]),
        package_names(&planned)
    );

    let preflight = json(fixture.command().args([
        "--allow-loopback",
        "--registries",
        "private-reg",
        "--verify-mode",
        "package",
        "preflight",
    ]));
    assert_eq!(preflight["plan_id"], planned["plan_id"]);
    assert_eq!(package_names(&preflight), package_names(&planned));
    let log = fs::read_to_string(fixture.root().join("cargo.log")).expect("dry-run log");
    assert_eq!(
        log.lines().count(),
        2,
        "one verification for each eligible package"
    );
    assert!(
        log.lines()
            .all(|line| line.contains("--dry-run") && line.contains("--registry private-reg")),
        "{log}"
    );
    assert!(
        !fixture.root().join("markers").exists(),
        "preflight never uploads"
    );
}

fn execution_command(fixture: &Fixture, command: &str, attempts: &str) -> Command {
    execution_command_with_format(fixture, command, attempts, "json")
}

fn execution_command_with_format(
    fixture: &Fixture,
    command: &str,
    attempts: &str,
    format: &str,
) -> Command {
    let mut invocation = fixture.command_with_format(format);
    invocation.args([
        "--allow-loopback",
        "--registries",
        "crates-io,private-reg",
        "--verify-mode",
        "none",
        "--no-readiness",
        "--verify-timeout",
        "0ms",
        "--verify-poll",
        "0ms",
        "--base-delay",
        "0ms",
        "--max-attempts",
        attempts,
        command,
    ]);
    invocation
}

#[test]
#[serial_test::serial]
fn repeating_the_same_api_preserves_the_configured_index_before_upload() {
    let fixture = Fixture::new();
    let server = LocalRegistry::new(&fixture, "private-reg");
    let api = &server.api;
    write(
        &fixture.root().join(".shipper.toml"),
        &format!(
            "[registry]\nname = \"private-reg\"\napi_base = \"{api}\"\nindex_base = \"{api}/sparse/\"\n"
        ),
    );
    let plan = json(fixture.command().args(["--allow-loopback", "plan"]));
    let repeated = json(fixture.command().args([
        "--allow-loopback",
        "--registry",
        "private-reg",
        "--api-base",
        api,
        "plan",
    ]));
    assert_eq!(plan, repeated);
    assert_eq!(repeated["registry"]["index_base"], format!("{api}/sparse/"));
    let slashed = json(fixture.command().args([
        "--allow-loopback",
        "--api-base",
        &format!("{api}/"),
        "plan",
    ]));
    assert_eq!(slashed["registry"]["index_base"], format!("{api}/sparse/"));

    fixture
        .command()
        .args([
            "--allow-loopback",
            "--api-base",
            api,
            "--package",
            "common",
            "--readiness-method",
            "both",
            "--verify-mode",
            "none",
            "--readiness-timeout",
            "0ms",
            "--max-attempts",
            "1",
            "publish",
        ])
        .assert()
        .success();
    assert_eq!(
        *server.requests.lock().unwrap(),
        ["/api/v1/crates/common/0.1.0", "/sparse/co/mm/common"],
    );
    assert!(!fixture.root().join("cargo.log").exists());
    assert!(fixture.root().join(".shipper/receipt.json").is_file());
}

#[test]
#[serial_test::serial]
fn explicit_crates_io_api_keeps_its_implicit_index_and_changed_targets_do_not_inherit() {
    let fixture = Fixture::new();
    let default = json(fixture.command().arg("plan"));
    let explicit = json(
        fixture
            .command()
            .args(["--api-base", "https://crates.io", "plan"]),
    );
    assert_eq!(default, explicit);
    for api in ["https://crates.io/", "https://CRATES.IO:443"] {
        let plan = json(fixture.command().args(["--api-base", api, "plan"]));
        assert_eq!(
            plan["registry"]["index_base"],
            default["registry"]["index_base"]
        );
    }

    fixture.config("https://private.example/api");
    let equivalent =
        json(
            fixture
                .command()
                .args(["--api-base", "https://PRIVATE.example:443/api/", "plan"]),
        );
    assert_eq!(
        equivalent["registry"]["index_base"],
        "https://private.example/api"
    );
    let changed_path =
        json(
            fixture
                .command()
                .args(["--api-base", "https://private.example/API", "plan"]),
        );
    assert_eq!(
        changed_path["registry"]["index_base"],
        "https://private.example/API"
    );
    let changed = json(
        fixture
            .command()
            .args(["--api-base", "https://other.example", "plan"]),
    );
    assert_eq!(changed["registry"]["index_base"], "https://other.example");
    fixture.assert_no_execution();
}

#[test]
#[serial_test::serial]
fn equivalent_loopback_api_uses_the_named_configuration_policy() {
    let fixture = Fixture::new();
    write(
        &fixture.root().join(".shipper.toml"),
        r#"[registry]
name = "private-reg"
api_base = "http://localhost:8123"
index_base = "http://localhost:8123/sparse/"

[rehearsal]
registry = "private-reg"
allow_loopback = true
"#,
    );
    let repeated = json(
        fixture
            .command()
            .args(["--api-base", "http://LOCALHOST:8123", "plan"]),
    );
    assert_eq!(
        repeated["registry"]["index_base"],
        "http://localhost:8123/sparse/"
    );
    fixture.assert_no_execution();
}

#[test]
#[serial_test::serial]
fn split_package_selection_preserves_the_whole_plan_and_rejects_ineligible_targets() {
    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    let plan = |args: &[&str]| {
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "private-reg"])
                .args(args),
        )
    };
    let expected = plan(&["plan", "--package", "private-only", "--package", "common"]);
    assert_eq!(package_names(&expected), ["common", "private-only"]);
    for args in [
        ["--package=private-only", "plan", "--package", "common"],
        ["--package", "private-only", "plan", "--package=common"],
        // common alone does not pull in private-only as a dependency.
        ["--package", "common", "plan", "--package=private-only"],
    ] {
        assert_eq!(plan(&args), expected);
    }

    // The private-only selection must not disappear on the public target.
    for command in ["preflight", "publish", "resume"] {
        fixture
            .command()
            .args([
                "--allow-loopback",
                "--registries",
                "crates-io",
                "--package",
                "private-only",
                command,
                "--package=common",
            ])
            .assert()
            .code(1)
            .stdout(predicates::str::is_empty());
    }
    fixture.assert_no_execution();
    public.assert_no_requests();
    private.assert_no_requests();

    for (command, first, last) in [
        ("publish", "--package=common", "private-only"),
        ("resume", "--package=private-only", "common"),
    ] {
        let result = json(fixture.command().args([
            "--allow-loopback",
            "--registries",
            "private-reg",
            "--verify-mode",
            "none",
            first,
            command,
            "--package",
            last,
        ]));
        assert_eq!(result["plan_id"], expected["plan_id"]);
        assert_eq!(package_names(&result), ["common", "private-only"]);
    }
    public.assert_no_requests();
    let uploads = fs::read_to_string(fixture.root().join("cargo.log")).expect("publish log");
    assert_eq!(
        uploads.lines().count(),
        2,
        "resume must not re-upload: {uploads}"
    );
    for name in ["common", "private-only"] {
        assert!(
            fixture
                .root()
                .join("markers/private-reg")
                .join(name)
                .is_file()
        );
    }
}

#[test]
#[serial_test::serial]
fn repeated_global_inputs_fail_before_workspace_discovery() {
    let fixture = Fixture::new();
    let server = LocalRegistry::new(&fixture, "private-reg");
    fixture.config(&server.api);
    for (flag, first, last) in [
        ("--manifest-path", "missing.toml", "Cargo.toml"),
        ("--config", "missing.toml", "empty.toml"),
        ("--state-dir", "first", "last"),
        ("--resume-from", "private-only", "common"),
        ("--max-attempts", "1", "2"),
        ("--policy", "safe", "fast"),
        ("--verify-mode", "workspace", "none"),
    ] {
        for command in ["plan", "publish", "resume"] {
            fixture
                .command()
                .arg("--allow-loopback")
                .args([flag, first, command])
                .arg(format!("{flag}={last}"))
                .assert()
                .code(2)
                .stdout(predicates::str::is_empty())
                .stderr(predicates::str::contains(flag));
        }
    }
    assert!(!fixture.root().join("Cargo.lock").exists());
    fixture.assert_no_execution();
    server.assert_no_requests();
}

#[test]
#[serial_test::serial]
fn repeated_global_destinations_are_rejected_across_subcommands() {
    let fixture = Fixture::new();
    for (flag, first, second) in [
        ("--registries", "private-reg", "crates-io"),
        ("--registry", "private-reg", "crates-io"),
        ("--api-base", "https://one.example", "https://two.example"),
        ("--rehearsal-registry", "staging", "other"),
    ] {
        for command in ["plan", "publish", "resume"] {
            for (a, b) in [(first, second), (second, first)] {
                fixture
                    .command()
                    .args([
                        "--manifest-path",
                        "missing/Cargo.toml",
                        flag,
                        a,
                        command,
                        flag,
                        b,
                    ])
                    .assert()
                    .code(2)
                    .stderr(predicates::str::contains(flag));
                fixture
                    .command()
                    .args(["--manifest-path", "missing/Cargo.toml"])
                    .arg(format!("{flag}={a}"))
                    .arg(command)
                    .arg(format!("{flag}={b}"))
                    .assert()
                    .code(2)
                    .stderr(predicates::str::contains(flag));
            }
        }
    }
    let plan = json(fixture.command().args([
        "--registry=private-reg",
        "plan",
        "--api-base=https://private.example",
    ]));
    assert_eq!(plan["registry"]["name"], "private-reg");
    fixture.assert_no_execution();
}

#[test]
#[serial_test::serial]
fn malformed_registry_lists_never_fall_back_to_the_default_target() {
    let fixture = Fixture::new();
    let server = LocalRegistry::new(&fixture, "private-reg");
    fixture.config(&server.api);
    for value in [
        "",
        "  ",
        ", ,",
        "private-reg,",
        ",private-reg",
        "private-reg, private-reg",
    ] {
        for command in ["plan", "publish", "resume"] {
            fixture
                .command()
                .args(["--allow-loopback", "--registries", value, command])
                .assert()
                .code(2)
                .stderr(predicates::str::contains("--registries"));
        }
    }
    // Global flags may appear on either side of the subcommand. Even a
    // missing manifest must not reach Cargo metadata on a conflicting list.
    for selector in ["--registry", "--registries"] {
        for args in [
            [selector, "private-reg", "--all-registries", "plan"],
            [selector, "private-reg", "publish", "--all-registries"],
            ["--all-registries", "publish", selector, "private-reg"],
            ["resume", "--all-registries", selector, "private-reg"],
        ] {
            fixture
                .command()
                .args(["--manifest-path", "missing/Cargo.toml"])
                .args(args)
                .assert()
                .code(2)
                .stderr(predicates::str::contains("--all-registries"));
        }
    }
    for command in ["plan", "preflight", "status", "doctor", "publish", "resume"] {
        for selector in [
            ["--registry", "private-reg"],
            ["--api-base", server.api.as_str()],
        ] {
            fixture
                .command()
                .args(selector)
                .args([command, "--registries", "crates-io"])
                .assert()
                .code(2)
                .stderr(predicates::str::contains("--registries"));
        }
    }
    fixture
        .command()
        .args(["--all-registries", "publish", "--api-base", &server.api])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--all-registries"));
    fixture.assert_no_execution();
    server.assert_no_requests();
}

#[test]
#[serial_test::serial]
fn catalog_selection_requires_configured_targets_except_for_the_builtin() {
    let fixture = Fixture::new();
    let server = LocalRegistry::new(&fixture, "private-reg");
    fixture.config(&server.api);
    fixture
        .command()
        .args(["--allow-loopback", "--all-registries", "plan"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--all-registries"));
    fixture.catalog(&server.api, &server.api);
    fixture
        .command()
        .args([
            "--allow-loopback",
            "--registries",
            "private-reg,missing_reg",
            "publish",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("missing_reg"));
    let trimmed =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", " private-reg ", "plan"]),
        );
    assert_eq!(trimmed["registry"]["name"], "private-reg");
    let builtin = json(fixture.command().args([
        "--config",
        "empty.toml",
        "--registries",
        "crates-io",
        "plan",
    ]));
    assert_eq!(builtin["registry"]["api_base"], "https://crates.io");
    fixture.assert_no_execution();
    server.assert_no_requests();
}

#[test]
#[serial_test::serial]
fn an_empty_registry_cannot_authorize_a_fresh_multi_registry_run() {
    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    fixture
        .command()
        .args([
            "--allow-loopback",
            "--registries",
            "private-reg",
            "--state-dir",
            "release/private-reg",
            "--verify-mode",
            "none",
            "--no-readiness",
            "publish",
        ])
        .assert()
        .success();
    let ledger = fs::read(fixture.root().join("cargo.log")).unwrap();
    for targets in ["crates-io,private-reg", "private-reg,crates-io"] {
        let refused = fixture
            .command()
            .args([
                "--allow-loopback",
                "--registries",
                targets,
                "--state-dir",
                "release",
                "--verify-mode",
                "none",
                "--no-readiness",
                "resume",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        let error = String::from_utf8(refused.stderr).unwrap();
        assert!(error.contains("crates-io"), "{error}");
        assert!(error.contains("status --durable"), "{error}");
        assert!(error.contains("--config"), "{error}");
        assert!(!error.contains("shipper publish"), "{error}");
        assert!(!error.contains("shipper plan"), "{error}");
        assert_eq!(refused.stdout.is_empty(), targets.starts_with("crates-io"));
        assert_eq!(fs::read(fixture.root().join("cargo.log")).unwrap(), ledger);
    }
    public.assert_no_requests();

    // Follow the documented per-target inspection, without relying on
    // the exit code alone. A catalog by itself does not select the API.
    fixture.config(&private.api);
    fs::rename(
        fixture.root().join(".shipper.toml"),
        fixture.root().join("private-reg.toml"),
    )
    .unwrap();
    fixture.catalog(&public.api, &private.api);
    let status = json(fixture.command().args([
        "--allow-loopback",
        "status",
        "--durable",
        "--config",
        "private-reg.toml",
        "--registry",
        "private-reg",
        "--state-dir",
        "release/private-reg",
    ]));
    assert_eq!(status["outcome"]["status"], "terminal", "{status}");
    assert_eq!(status["outcome"]["next_action"]["kind"], "none_complete");
    assert_eq!(fs::read(fixture.root().join("cargo.log")).unwrap(), ledger);
}

#[test]
#[serial_test::serial]
fn later_registry_hold_keeps_resume_json_streams_separate() {
    for quiet in [false, true] {
        assert_later_hold(quiet, false);
        assert_later_hold(quiet, true);
    }
}

fn assert_later_hold(quiet: bool, during_first_target: bool) {
    use shipper_core::state::events::{EventLog, events_path};
    use shipper_core::types::{EventType, PublishEvent};

    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    execution_command(&fixture, "publish", "1")
        .assert()
        .success();

    let earlier = fixture.root().join(".shipper/crates-io");
    let journal = events_path(&earlier);
    let receipt = earlier.join("receipt.json");
    let events_before = fs::read(&journal).unwrap();
    let receipt_before = fs::read(&receipt).unwrap();
    let path = events_path(&fixture.root().join(".shipper/private-reg"));
    let ledger = fs::read(fixture.root().join("cargo.log")).expect("first publish log");
    let write_hold = move || {
        let mut log = EventLog::new();
        log.record(PublishEvent {
            timestamp: shipper_types::Timestamp::now(),
            package: "private-only@0.1.0".into(),
            event_type: EventType::PackageCleanupIncomplete {
                message: "cleanup unconfirmed".into(),
            },
        });
        log.write_to_file(&path).expect("record hold");
        let events = fs::read(&path).expect("retained journal");
        (path, events)
    };
    let mut command = execution_command(&fixture, "resume", "2");
    if quiet {
        command.args(["--quiet", "--parallel"]);
    }

    let (refused, (path, events)) = if during_first_target {
        // The first target is already admitted. Record the second target's
        // hold before acknowledging the first callback. Delivery failure
        // must not prefix the typed refusal or prevent the locked recheck.
        let server = Server::http("127.0.0.1:0").unwrap();
        command.args(["--webhook-url", &format!("http://{}", server.server_addr())]);
        let writer = thread::spawn(move || {
            let request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .expect("first notification");
            assert_eq!(request.method().as_str(), "POST");
            let snapshot = write_hold();
            request.respond(Response::empty(400)).unwrap();
            snapshot
        });
        let result = command.assert().failure().get_output().clone();
        (result, writer.join().unwrap())
    } else {
        let snapshot = write_hold();
        (command.assert().failure().get_output().clone(), snapshot)
    };
    if during_first_target {
        let completed: Value =
            serde_json::from_slice(&refused.stdout).expect("only the earlier receipt");
        assert_eq!(completed["schema_version"], "shipper.resume.v1");
        assert_eq!(package_names(&completed["receipt"]), ["common"]);
        assert!(fs::read(journal).unwrap().len() > events_before.len());
    } else {
        assert!(
            refused.stdout.is_empty(),
            "a known hold must block the entire batch"
        );
        assert_eq!(fs::read(journal).unwrap(), events_before);
        assert_eq!(fs::read(receipt).unwrap(), receipt_before);
    }
    let failure: Value = serde_json::from_slice(&refused.stderr)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&refused.stderr)));
    assert_eq!(failure["schema_version"], "shipper.resume.error.v1");
    assert_eq!(failure["category"], "cleanup_incomplete");
    assert_eq!(failure["safe_to_resume"]["value"], false);
    assert_eq!(fs::read(fixture.root().join("cargo.log")).unwrap(), ledger);
    assert_eq!(fs::read(&path).unwrap(), events);
}

#[test]
#[serial_test::serial]
fn batch_publish_remembers_the_later_targets_retained_state() {
    for parallel in [false, true] {
        let fixture = Fixture::new();
        let public = LocalRegistry::new(&fixture, "crates-io");
        let private = LocalRegistry::new(&fixture, "private-reg");
        fixture.catalog(&public.api, &private.api);
        execution_command(&fixture, "publish", "1")
            .assert()
            .success();
        let later = fixture.root().join(".shipper/private-reg");
        let retained = fixture.root().join("retained");
        let receipt = fs::read(later.join("receipt.json")).unwrap();
        let ledger = fs::read(fixture.root().join("cargo.log")).unwrap();
        public.requests.lock().unwrap().clear();
        private.requests.lock().unwrap().clear();

        // Keep a valid alias in place during the initial batch check. Rotate
        // the later target only when the first has begun sending notifications.
        #[cfg(unix)]
        {
            fs::rename(&later, &retained).unwrap();
            std::os::unix::fs::symlink(&retained, &later).unwrap();
        }
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut command = execution_command(&fixture, "publish", "2");
        if parallel {
            command.arg("--parallel");
        }
        command.args(["--webhook-url", &format!("http://{}", server.server_addr())]);
        let writer = thread::spawn(move || {
            let request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .expect("first target notification");
            assert_eq!(request.method().as_str(), "POST");
            #[cfg(unix)]
            fs::remove_file(&later).unwrap();
            #[cfg(not(unix))]
            fs::rename(&later, &retained).unwrap();
            fs::create_dir(&later).unwrap();
            request.respond(Response::empty(400)).unwrap();
            (later, retained)
        });
        let result = command.output().unwrap();
        let (later, retained) = writer.join().unwrap();
        assert!(
            !result.status.success(),
            "a retained target became a fresh run"
        );
        let failure: Value = serde_json::from_slice(&result.stderr).expect("one publish error");
        assert_eq!(failure["schema_version"], "shipper.publish.error.v1");
        assert_eq!(failure["category"], "state_conflict");
        assert_eq!(failure["safe_to_rerun"]["value"], false);
        let first: Value = serde_json::from_slice(&result.stdout).expect("first receipt only");
        assert_eq!(package_names(&first["receipt"]), ["common"]);
        assert_eq!(fs::read_dir(&later).unwrap().count(), 0);
        assert_eq!(fs::read(retained.join("receipt.json")).unwrap(), receipt);
        public.assert_no_requests();
        private.assert_no_requests();
        assert_eq!(fs::read(fixture.root().join("cargo.log")).unwrap(), ledger);

        fs::remove_dir(&later).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&retained, &later).unwrap();
        #[cfg(not(unix))]
        fs::rename(&retained, &later).unwrap();
        let mut restored = execution_command(&fixture, "publish", "2");
        if parallel {
            restored.arg("--parallel");
        }
        let result = restored
            .assert()
            .success()
            .stderr(predicates::str::is_empty());
        let reports = serde_json::Deserializer::from_slice(&result.get_output().stdout)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>()
            .expect("restored publish stream");
        let [earlier, later] = reports.as_slice() else {
            panic!("expected receipts for both restored targets");
        };
        let original: Value = serde_json::from_slice(&receipt).expect("retained receipt");
        assert!(original["plan_id"].is_string());
        assert_eq!(earlier["plan_id"], first["plan_id"]);
        assert_eq!(later["plan_id"], original["plan_id"]);
        assert_eq!(package_names(&earlier["receipt"]), ["common"]);
        assert_eq!(package_names(&later["receipt"]), ["common", "private-only"]);
        public.assert_no_requests();
        private.assert_no_requests();
        assert_eq!(fs::read(fixture.root().join("cargo.log")).unwrap(), ledger);
    }
}

#[test]
#[serial_test::serial]
fn publish_and_resume_use_each_targets_graph_and_id() {
    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    let public_plan =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "crates-io", "plan"]),
        );
    let private_plan =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "private-reg", "plan"]),
        );
    assert_eq!(package_names(&public_plan), ["common"]);
    assert_eq!(package_names(&private_plan), ["common", "private-only"]);
    assert_ne!(public_plan["plan_id"], private_plan["plan_id"]);
    public.assert_no_requests();
    private.assert_no_requests();

    let first = execution_command(&fixture, "publish", "1")
        .env("SHIPPER_TEST_FAIL_PRIVATE", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let receipts: Vec<Value> = serde_json::Deserializer::from_slice(&first.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .expect("publish JSON stream");
    assert_eq!(
        receipts.len(),
        1,
        "only the completed public target has a finalized receipt"
    );
    assert_eq!(receipts[0]["plan_id"], public_plan["plan_id"]);
    assert_eq!(package_names(&receipts[0]["receipt"]), ["common"]);
    let failure: Value = serde_json::from_slice(&first.stderr).expect("publish error envelope");
    assert_eq!(failure["schema_version"], "shipper.publish.error.v1");
    assert_eq!(failure["category"], "publish_failed");

    // A failed target retains its own plan and package state, without claiming
    // a completed receipt. This fixture exercises an ordinary retryable failure,
    // not the separate NotPublished reconciliation/controlled-stop protocol.
    let private_state: Value = serde_json::from_slice(
        &fs::read(fixture.root().join(".shipper/private-reg/state.json")).expect("private state"),
    )
    .expect("parse private state");
    assert_eq!(private_state["plan_id"], private_plan["plan_id"]);
    assert_eq!(private_state["registry"], private_plan["registry"]);
    assert_eq!(
        private_state["packages"]
            .as_object()
            .expect("state packages")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["common@0.1.0", "private-only@0.1.0"]
    );
    assert_eq!(
        private_state["packages"]["common@0.1.0"]["state"]["state"],
        "published"
    );
    assert_eq!(
        private_state["packages"]["private-only@0.1.0"]["state"]["state"],
        "failed"
    );
    assert_eq!(
        private_state["packages"]["private-only@0.1.0"]["state"]["class"],
        "retryable"
    );
    let events = fs::read_to_string(fixture.root().join(".shipper/private-reg/events.jsonl"))
        .expect("private events");
    assert!(
        events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
            .any(|event| {
                event["event_type"]["type"] == "plan_created"
                    && event["event_type"]["plan_id"] == private_plan["plan_id"]
                    && event["event_type"]["package_count"] == 2
            })
    );
    assert!(
        !fixture
            .root()
            .join(".shipper/private-reg/receipt.json")
            .exists()
    );
    assert!(
        !fixture
            .root()
            .join("markers/crates-io/private-only")
            .exists()
    );
    assert!(
        !fixture
            .root()
            .join("markers/private-reg/private-only")
            .exists()
    );

    let resumed = execution_command(&fixture, "resume", "2")
        .assert()
        .success()
        .stderr(predicates::str::is_empty())
        .get_output()
        .stdout
        .clone();
    let receipts: Vec<Value> = serde_json::Deserializer::from_slice(&resumed)
        .into_iter()
        .collect::<Result<_, _>>()
        .expect("resume JSON stream");
    assert_eq!(receipts.len(), 2);
    for (index, expected) in [&public_plan, &private_plan].into_iter().enumerate() {
        assert_eq!(receipts[index]["plan_id"], expected["plan_id"]);
    }
    assert!(
        fixture
            .root()
            .join("markers/private-reg/private-only")
            .exists()
    );
    assert!(
        !fixture
            .root()
            .join("markers/crates-io/private-only")
            .exists()
    );
    let log = fs::read_to_string(fixture.root().join("cargo.log")).expect("publish log");
    assert_eq!(
        log.lines().count(),
        4,
        "successful packages must not be uploaded again: {log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("private-only"))
            .count(),
        2
    );
    assert!(
        log.lines()
            .filter(|line| line.contains("private-only"))
            .all(|line| line.contains("--registry private-reg"))
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("-p common") && line.contains("--registry crates-io"))
            .count(),
        1
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("-p common") && line.contains("--registry private-reg"))
            .count(),
        1
    );
}

#[test]
#[serial_test::serial]
fn multiple_plan_or_preflight_targets_refuse_before_effects() {
    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    for command in ["plan", "preflight"] {
        for selector in [
            vec!["--registries", "crates-io,private-reg"],
            vec!["--all-registries"],
        ] {
            let output = fixture
                .command()
                .arg("--allow-loopback")
                .args(selector)
                .arg(command)
                .assert()
                .failure()
                .get_output()
                .clone();
            assert!(output.stdout.is_empty(), "no misleading single-target JSON");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("supports one registry at a time"),
                "{stderr}"
            );
            assert!(stderr.contains("--registries crates-io"), "{stderr}");
        }
    }
    fixture.assert_no_execution();
    public.assert_no_requests();
    private.assert_no_requests();
}

#[test]
#[serial_test::serial]
fn invalid_later_target_and_unsafe_config_refuse_before_effects() {
    let fixture = Fixture::new();
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    let output = fixture
        .command()
        .args([
            "--allow-loopback",
            "--registries",
            "private-reg,crates-io",
            "--package",
            "private-only",
            "publish",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).expect("planning error envelope");
    assert_eq!(error["schema_version"], "shipper.publish.error.v1");
    assert_eq!(
        error["category"], "publish_failed",
        "target context must not reclassify a selection failure as registry connectivity"
    );
    assert_eq!(error["evidence"], serde_json::json!([]));
    fixture.assert_no_execution();
    public.assert_no_requests();
    private.assert_no_requests();

    let output = fixture
        .command_with_format("text")
        .args([
            "--allow-loopback",
            "--registries",
            "private-reg,crates-io",
            "--package",
            "private-only",
            "publish",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to build plan for registry 'crates-io'"),
        "{stderr}"
    );
    fixture.assert_no_execution();
    public.assert_no_requests();
    private.assert_no_requests();

    fixture.config(&private.api);
    let output = fixture
        .command()
        .args(["--package", "private-only", "publish"])
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Configuration validation failed"),
        "{stderr}"
    );
    fixture.assert_no_execution();
    private.assert_no_requests();
}

fn restrict_common_to_public(fixture: &Fixture) {
    write(
        &fixture.root().join("common/Cargo.toml"),
        "[package]\nname = \"common\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = [\"crates-io\"]\n",
    );
}

fn make_disjoint_registry_plans(fixture: &Fixture) {
    restrict_common_to_public(fixture);
    write(
        &fixture.root().join("private-only/Cargo.toml"),
        "[package]\nname = \"private-only\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = [\"private-reg\"]\n",
    );
}

#[test]
#[serial_test::serial]
fn resume_target_missing_from_later_registry_refuses_before_any_execution() {
    let fixture = Fixture::new();
    make_disjoint_registry_plans(&fixture);
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);

    for command in ["publish", "resume"] {
        for format in ["json", "text"] {
            for parallel in [false, true] {
                let mut invocation = execution_command_with_format(&fixture, command, "1", format);
                invocation.args(["--resume-from", "common"]);
                if parallel {
                    invocation.arg("--parallel");
                }
                let output = invocation.assert().failure().get_output().clone();
                assert!(output.stdout.is_empty(), "no earlier target may finish");
                if command == "publish" && format == "json" {
                    let error: Value = serde_json::from_slice(&output.stderr)
                        .expect("publish admission error envelope");
                    assert_eq!(error["schema_version"], "shipper.publish.error.v1");
                    assert_eq!(error["category"], "publish_failed");
                    assert_eq!(error["evidence"], serde_json::json!([]));
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    assert!(
                        stderr.contains("invalid resume selection for registry 'private-reg'"),
                        "{stderr}"
                    );
                    assert!(
                        stderr.contains("resume-from package 'common' not found in publish plan"),
                        "{stderr}"
                    );
                }
                fixture.assert_no_execution();
                public.assert_no_requests();
                private.assert_no_requests();
            }
        }
    }
}

#[test]
#[serial_test::serial]
fn invalid_later_resume_target_preserves_existing_first_target_evidence() {
    let fixture = Fixture::new();
    make_disjoint_registry_plans(&fixture);
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);

    // A real first-target receipt makes a premature resume observable: even a
    // terminal skip would append events and replace that receipt before failing
    // at the invalid later target. The rejected invocation must change neither.
    let published = json(fixture.command().args([
        "--allow-loopback",
        "--registries",
        "crates-io",
        "--state-dir",
        ".shipper/crates-io",
        "--policy",
        "fast",
        "--verify-mode",
        "none",
        "--no-readiness",
        "publish",
    ]));
    assert_eq!(published["receipt"]["execution_result"], "success");
    let before: Vec<_> = ["state.json", "receipt.json", "events.jsonl"]
        .into_iter()
        .map(|name| {
            let path = fixture.root().join(".shipper/crates-io").join(name);
            let contents = fs::read(&path).expect("existing first-target evidence");
            (path, contents)
        })
        .collect();
    let cargo_before = fs::read(fixture.root().join("cargo.log")).expect("initial upload");
    let requests_before = public.requests.lock().expect("requests").clone();
    private.assert_no_requests();

    for parallel in [false, true] {
        let mut invocation = execution_command(&fixture, "resume", "1");
        invocation.args(["--resume-from", "common"]);
        if parallel {
            invocation.arg("--parallel");
        }
        let output = invocation.assert().failure().get_output().clone();
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("invalid resume selection for registry 'private-reg'"),
            "{stderr}"
        );
        for (path, contents) in &before {
            assert_eq!(&fs::read(path).expect("retained evidence"), contents);
        }
        assert_eq!(
            fs::read(fixture.root().join("cargo.log")).expect("unchanged Cargo log"),
            cargo_before
        );
        assert_eq!(*public.requests.lock().expect("requests"), requests_before);
        private.assert_no_requests();
        assert!(!fixture.root().join(".shipper/private-reg").exists());
        assert!(!fixture.root().join("markers/private-reg").exists());
    }
}

fn doctor_command(fixture: &Fixture, targets: &str, format: &str) -> Command {
    let mut command = fixture.command_with_format(format);
    command
        .args(["--allow-loopback", "--registries", targets, "doctor"])
        .env("CARGO_REGISTRY_TOKEN", "fixture-token")
        .env("CARGO_REGISTRIES_PRIVATE_REG_TOKEN", "fixture-token");
    command
}

#[test]
#[serial_test::serial]
fn doctor_attributes_mixed_target_graph_failure_without_losing_workspace() {
    let fixture = Fixture::new();
    // Public common is valid; private-only still depends on common, which the
    // private registry cannot publish. Metadata succeeds for both graphs.
    restrict_common_to_public(&fixture);
    let public = LocalRegistry::new(&fixture, "crates-io");
    let private = LocalRegistry::new(&fixture, "private-reg");
    fixture.catalog(&public.api, &private.api);
    let public_plan =
        json(
            fixture
                .command()
                .args(["--allow-loopback", "--registries", "crates-io", "plan"]),
        );
    assert_eq!(package_names(&public_plan), ["common"]);

    for targets in ["crates-io,private-reg", "private-reg,crates-io"] {
        let report = json(&mut doctor_command(&fixture, targets, "json"));
        assert!(report.get("workspace_unavailable").is_none());
        assert!(report.get("workspace_findings").is_none());
        assert_eq!(report["summary"]["readiness"], "blocked");
        assert_eq!(report["summary"]["blocker_count"], 1);
        let reports = report["reports"].as_array().expect("registry reports");
        assert_eq!(reports.len(), 2);
        let mut names: Vec<_> = reports
            .iter()
            .map(|target| target["registry"]["name"].as_str().expect("registry name"))
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["crates-io", "private-reg"]);
        for target in reports {
            if target["registry"]["name"] == "private-reg" {
                assert!(
                    target["plan_unavailable"]
                        .as_str()
                        .expect("target graph failure")
                        .contains("depends on non-publishable workspace member 'common'")
                );
                assert_eq!(target["summary"]["readiness"], "blocked");
                assert_eq!(target["summary"]["blocker_count"], 1);
                assert!(
                    target["findings"]
                        .as_array()
                        .expect("findings")
                        .iter()
                        .any(|finding| finding["id"] == "registry-plan-unavailable"
                            && finding["evidence"]
                                .as_str()
                                .expect("evidence")
                                .contains("private-reg"))
                );
            } else {
                assert_eq!(target["registry"]["name"], "crates-io");
                assert!(target.get("plan_unavailable").is_none());
                assert_eq!(target["summary"]["blocker_count"], 0);
                assert!(
                    !target["findings"]
                        .as_array()
                        .expect("findings")
                        .iter()
                        .any(|finding| finding["id"] == "registry-plan-unavailable")
                );
            }
        }

        let output = doctor_command(&fixture, targets, "text")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let text = String::from_utf8(output).expect("doctor text");
        assert!(
            !text.contains("no release command will work here"),
            "{text}"
        );
        assert!(!text.contains("workspace-plan-unavailable"), "{text}");
        let blocks: Vec<_> = text
            .split("🩺 Diagnostics for registry: ")
            .skip(1)
            .collect();
        assert_eq!(blocks.len(), 2, "{text}");
        for block in blocks {
            if block.starts_with("private-reg ") {
                assert!(block.contains("registry-plan-unavailable"), "{block}");
                assert!(block.contains("Registry doctor: blocked"), "{block}");
            } else {
                assert!(block.starts_with("crates-io "), "{block}");
                assert!(block.contains("registry_plan: available"), "{block}");
                assert!(!block.contains("registry-plan-unavailable"), "{block}");
                assert!(!block.contains("Registry doctor: blocked"), "{block}");
            }
        }
    }

    // A single failed target retains the existing envelope contract.
    let single = json(&mut doctor_command(&fixture, "private-reg", "json"));
    assert!(single["workspace_unavailable"].is_string());
    assert_eq!(
        single["workspace_findings"][0]["id"],
        "workspace-plan-unavailable"
    );
    assert!(single["reports"][0].get("plan_unavailable").is_none());

    // Metadata failure is still one global blocker, never a claimed per-target
    // graph check. The remaining diagnostics continue for both registries.
    write(&fixture.root().join("Cargo.toml"), "[workspace\n");
    let unavailable = json(&mut doctor_command(
        &fixture,
        "crates-io,private-reg",
        "json",
    ));
    assert!(unavailable["workspace_unavailable"].is_string());
    assert_eq!(
        unavailable["workspace_findings"]
            .as_array()
            .expect("global findings")
            .len(),
        1
    );
    assert_eq!(unavailable["summary"]["blocker_count"], 1);
    for target in unavailable["reports"].as_array().expect("registry reports") {
        assert!(target.get("plan_unavailable").is_none());
        assert_eq!(target["summary"]["blocker_count"], 0);
    }
    fixture.assert_no_execution();
}
