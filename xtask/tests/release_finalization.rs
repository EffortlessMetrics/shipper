//! Exercise the operator verifier with isolated provider and Cargo fixtures.

#[cfg(unix)]
#[test]
fn release_finalization_requires_the_reviewed_train_and_bytes() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the repository root");
    let output = std::process::Command::new("python3")
        .args(["-IB", "scripts/ci/test-release-finalization.py"])
        .current_dir(root)
        .output()
        .expect("run the offline finalization fixtures");
    assert!(
        output.status.success(),
        "finalization fixtures failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
