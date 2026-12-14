//! Execute the canonical operator guide's actual Bash and jq gate.
//! CLI reports are protocol fixtures; an external marker proves whether the
//! next publication command was admitted. No registry or Cargo upload runs.

#[cfg(unix)]
#[test]
fn operator_guide_refuses_unproved_or_mismatched_preflight() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the repository root");
    let output = std::process::Command::new("python3")
        .args(["-B", "scripts/ci/test-operator-guide.py"])
        .current_dir(root)
        .output()
        .expect("execute the operator guide protocol fixtures with python3");
    assert!(
        output.status.success(),
        "operator guide protocol fixtures failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
