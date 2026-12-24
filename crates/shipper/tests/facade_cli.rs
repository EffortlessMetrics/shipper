use std::process::Command;

fn shipper_facade() -> Command {
    Command::new(env!("CARGO_BIN_EXE_shipper"))
}

fn normalize_windows_binary_suffix(raw: String) -> String {
    raw.replace("shipper.exe", "shipper")
}

/// Exercise the copyable preview on the crate page. Check the exact
/// argument lists before invoking anything from the documentation.
#[test]
#[serial_test::serial]
fn packaged_readme_preview_stops_at_a_local_plan() {
    let readme = include_str!("../README.md").replace("\r\n", "\n");
    let preview = readme
        .split("```bash\n")
        .skip(1)
        .filter_map(|block| block.split_once("\n```"))
        .map(|(code, _)| code)
        .find(|code| code.starts_with("shipper "))
        .expect("first Shipper example");
    assert_eq!(preview, "shipper --version\nshipper plan");

    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "").unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "release-preview"
version = "1.2.3"
edition = "2024"

[workspace]
"#,
    )
    .unwrap();
    for line in preview.lines() {
        let output = shipper_facade()
            .args(line.split_whitespace().skip(1))
            .current_dir(root)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .expect("run preview");
        assert!(output.status.success(), "{line}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        if line == "shipper plan" {
            assert!(stdout.contains("release-preview@1.2.3"), "{stdout}");
            assert!(stdout.contains("registry: crates-io"), "{stdout}");
        } else {
            assert_eq!(
                stdout.trim(),
                concat!("shipper ", env!("CARGO_PKG_VERSION"))
            );
        }
    }
    assert!(!root.join(".shipper").exists());
}

#[test]
fn facade_help_uses_shipper_binary_name() {
    let output = shipper_facade()
        .arg("--help")
        .output()
        .expect("run shipper --help");

    assert!(output.status.success());
    let stdout =
        normalize_windows_binary_suffix(String::from_utf8(output.stdout).expect("help is utf8"));

    assert!(stdout.contains("Usage: shipper [OPTIONS] <COMMAND>"));
    assert!(!stdout.contains("shipper-cli"));
}

#[test]
fn facade_subcommand_help_uses_shipper_binary_name() {
    let output = shipper_facade()
        .args(["doctor", "--help"])
        .output()
        .expect("run shipper doctor --help");

    assert!(output.status.success());
    let stdout =
        normalize_windows_binary_suffix(String::from_utf8(output.stdout).expect("help is utf8"));

    assert!(stdout.contains("Usage: shipper doctor [OPTIONS]"));
    assert!(stdout.contains("EXAMPLES:"));
    assert!(!stdout.contains("shipper-cli"));
}

/// Parity guard for the centralized error renderer (PR #417 regression):
/// the `shipper` facade binary must surface errors with the `Error:` prefix
/// and the multi-line `Caused by:` section — never the flattened single-line
/// `{e:#}` form. The `shipper-cli` binary is covered by the same centralized
/// `shipper_cli::report_error` plus e2e_expanded snapshots; this test proves
/// the facade reaches the same renderer. If it fails, do not relax the
/// assertion — the renderer diverged or regressed.
#[test]
fn facade_error_output_uses_multi_line_cause_chain() {
    use std::fs;
    let td = tempfile::tempdir().expect("tempdir");
    let cfg = td.path().join("bad.toml");
    // Malformed TOML so the config loader returns a two-level anyhow chain
    // (Failed to load -> Failed to parse -> TOML parse error).
    fs::write(&cfg, "this is = = not valid toml\n").expect("write");

    let output = shipper_facade()
        .args(["config", "validate", "-p"])
        .arg(&cfg)
        .output()
        .expect("run shipper config validate");

    assert!(
        !output.status.success(),
        "config validate on malformed TOML should fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stderr.starts_with("Error: "),
        "missing `Error:` prefix; got:\n{stderr}"
    );
    assert!(
        stderr.contains("\n\nCaused by:"),
        "missing blank-line + `Caused by:` section (regressed to single-line); got:\n{stderr}"
    );
    // The flattened `{e:#}` form joins with `: ` on one line — its absence is
    // the regression signal.
    let first_line = stderr.lines().next().unwrap();
    assert!(
        !(first_line.contains(": Failed to parse") || first_line.contains(": TOML parse")),
        "error chain collapsed to single line (`{{e:#}}` regression); got:\n{stderr}"
    );
}
