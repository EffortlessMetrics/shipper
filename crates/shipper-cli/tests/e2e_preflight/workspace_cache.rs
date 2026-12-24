//! Exercise real Cargo against a private, empty sparse registry. A fake
//! successful dry run cannot detect reuse of an older sibling's sources.
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

use tempfile::tempdir;
use tiny_http::{Method, Response, Server};

use super::{loopback_shipper_cmd, write_file};

#[test]
fn same_version_sibling_edits_change_the_workspace_verdict() {
    let td = tempdir().expect("fixture");
    let root = td.path();
    let workspace = root.join("workspace");
    write_file(
        &workspace.join("Cargo.toml"),
        "[workspace]\nmembers = ['base', 'consumer']\nresolver = '3'\n",
    );
    for (member, deps) in [
        ("base", ""),
        (
            "consumer",
            "[dependencies]\nbase = { path = '../base', version = '0.1.0', registry = 'localtest' }",
        ),
    ] {
        write_file(
            &workspace.join(member).join("Cargo.toml"),
            &format!("[package]\nname = '{member}'\nversion = '0.1.0'\nedition = '2024'\n{deps}\n"),
        );
    }
    write_file(
        &workspace.join("consumer/src/lib.rs"),
        "pub fn call() { base::original(); }\n",
    );
    // Share both Cargo directories across assessments. Cargo 1.95 locates
    // its temporary registry under the build directory when set separately.
    with_empty_registry(|url| {
        for (label, function, passes) in [
            ("initial", "original", true),
            ("broken", "renamed", false),
            ("repaired", "original", true),
        ] {
            write_file(
                &workspace.join("base/src/lib.rs"),
                &format!("pub fn {function}() {{}}\n"),
            );
            verify(root, url, label, passes);
        }
    });
    assert!(!root.join("build/package").exists());
    assert!(!root.join("target/package").exists());
}

fn verify(root: &Path, url: &str, label: &str, passes: bool) {
    let workspace = root.join("workspace");
    let scratch = root.join("temporary builds");
    fs::create_dir_all(&scratch).expect("scratch root");
    let state = root.join(label);
    let result = loopback_shipper_cmd()
        .current_dir(&workspace)
        .env_remove("SHIPPER_CARGO_BIN")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env_remove("CARGO_REGISTRIES_LOCALTEST_TOKEN")
        .env("CARGO_HOME", root.join("cargo"))
        .env("TMPDIR", &scratch)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CARGO_BUILD_BUILD_DIR", root.join("build"))
        .env("CARGO_NET_OFFLINE", "false")
        .env("CARGO_NET_RETRY", "0")
        .env("CARGO_REGISTRIES_LOCALTEST_INDEX", format!("sparse+{url}/"))
        .env("NO_PROXY", "127.0.0.1")
        .args(["--registry", "localtest", "--api-base", url])
        .args(["--allow-dirty", "--state-dir"])
        .arg(&state)
        .args([
            "preflight",
            "--preflight-only",
            "--skip-ownership-check",
            "--format",
            "json",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success();
    let report: serde_json::Value =
        serde_json::from_slice(&result.get_output().stdout).expect("report");
    let packages = report["packages"].as_array().expect("packages");
    assert_eq!(packages.len(), 2);
    let evidence = fs::read_to_string(state.join("preflight_workspace_verify.txt"))
        .expect("workspace evidence");
    for package in packages {
        assert_eq!(package["dry_run_passed"], passes, "{label}: {evidence}");
    }
    if !passes {
        assert_eq!(report["finishability"], "failed");
        assert!(
            evidence.contains("E0425") && evidence.contains("original"),
            "{evidence}"
        );
    }
    for entry in fs::read_dir(&scratch).expect("scratch contents") {
        let path = entry.expect("entry").file_name();
        assert!(!path.to_string_lossy().starts_with("shipper-preflight-"));
    }
}

fn with_empty_registry(check: impl FnOnce(&str) + Send) {
    let server = Server::http("127.0.0.1:0").expect("local registry");
    let url = format!("http://{}", server.server_addr());
    let config = serde_json::json!({"api": url, "dl": format!("{url}/dl")}).to_string();

    thread::scope(|scope| {
        let checks = scope.spawn(|| check(&url));
        while !checks.is_finished() {
            if let Some(req) = server
                .recv_timeout(Duration::from_millis(50))
                .expect("registry")
            {
                assert_eq!(req.method(), &Method::Get);
                let response = if req.url() == "/config.json" {
                    Response::from_string(&config)
                } else {
                    Response::from_string("{}").with_status_code(404)
                };
                req.respond(response).expect("registry response");
            }
        }
    });
}
