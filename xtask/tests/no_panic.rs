//! Exercise the actual CLI and Git pathspec in disposable worktrees.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use serial_test::serial;
use tempfile::TempDir;

const BASELINE: &str = "policy/no-panic-baseline.json";
const REPORT: &str = "target/policy/no-panic-report.json";
const CLEAN: &str = r#"{"schema_version":"1.0","entries":[]}"#;

fn command(program: &str, root: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(root);
    // Keep both fixture writes and xtask's Git reads local. A hook can
    // redirect the index, object store or configuration independently.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(name);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1").env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    );
    cmd
}

fn fixture(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("temporary workspace");
    let root = dir.path();
    fs::create_dir(root.join("xtask")).unwrap();
    fs::create_dir(root.join("policy")).unwrap();
    fs::write(root.join(BASELINE), CLEAN).unwrap();
    for &(path, source) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    for args in [&["init", "-q"][..], &["add", "-f", "."]] {
        let out = command("git", root).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    dir
}

fn run(root: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_xtask"), root)
        .env("CARGO_MANIFEST_DIR", root.join("xtask"))
        .arg("no-panic")
        .args(args)
        .output()
        .unwrap()
}

fn report(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join(REPORT)).unwrap()).unwrap()
}

#[test]
#[serial]
fn tracked_crate_roots_and_nested_modules_reach_both_modes() {
    let repo = fixture(&[
        (
            "crates/a/src/lib.rs",
            "fn f() { some().unwrap() }\n#[cfg(test)] mod t { fn g() { todo!() } }",
        ),
        (
            "crates/a/src/main.rs",
            "fn main() { some().expect(\"main\") }",
        ),
        (
            "crates/a/src/test_server.rs",
            "fn helper() { some().expect(\"production\") }",
        ),
        (
            "crates/b/src/more/with space.rs",
            "fn f() { let v = a[0]; }",
        ),
        (
            "crates/b/src/tests/test_server.rs",
            "fn mock() { some().expect(\"fixture\") }",
        ),
        ("crates/b/src/tests.rs", "fn t() { todo!() }"),
        ("crates/b/src/unit_tests.rs", "fn t() { todo!() }"),
        ("crates/b/src/benches/b.rs", "fn b() { todo!() }"),
        ("crates/b/src/examples/e.rs", "fn e() { todo!() }"),
        ("xtask/src/main.rs", "fn main() { todo!() }"),
    ]);
    let root = repo.path();
    fs::write(root.join("crates/a/src/untracked.rs"), "fn f() { todo!() }").unwrap();

    for mode in ["advisory", "blocking"] {
        let out = run(root, &["check", "--mode", mode]);
        assert_eq!(out.status.success(), mode == "advisory", "{out:?}");
        let result = report(root);
        let sites: Vec<_> = result["new_entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["path"].as_str().unwrap(), e["family"].as_str().unwrap()))
            .collect();
        assert_eq!(
            sites,
            [
                ("crates/a/src/lib.rs", "unwrap"),
                ("crates/a/src/main.rs", "expect"),
                ("crates/a/src/test_server.rs", "expect"),
                ("crates/b/src/more/with space.rs", "index"),
            ]
        );
        assert_eq!(result["new_entries"][0]["first_line"], 1);
        assert_eq!(result["new_entries"][0]["count"], 1);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("crates/a/src/lib.rs:1"), "{stderr}");
        assert!(
            stderr.contains("crates/b/src/more/with space.rs:1"),
            "{stderr}"
        );
        assert_eq!(result["summary"]["files_scanned"], 4);
        assert_eq!(result["summary"]["production_sites"], 4);
        assert_eq!(result["summary"]["violations"], 4);
        assert_eq!(fs::read_to_string(root.join(BASELINE)).unwrap(), CLEAN);
    }
}

#[test]
#[serial]
fn production_statements_and_mixed_cfg_remain_visible() {
    let repo = fixture(&[(
        "crates/a/src/nested/code.rs",
        r#"
        #[cfg(any(test, feature = "enabled"))]
        fn shared() { std::panic!("shared"); }
        #[cfg(any(feature = "enabled", test))]
        fn other() { std::panic::panic_any("called"); }
        #[cfg(not(test))]
        fn production() { todo!() }
        #[cfg(all(feature = "enabled", test))]
        fn only_tests() { unreachable!() }
        #[test] fn t() { unimplemented!(); }
    "#,
    )]);
    let root = repo.path();
    let out = run(root, &["check"]);
    assert!(!out.status.success());
    let result = report(root);
    let mut names: Vec<_> = result["new_entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["selector_callee"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["panic", "panic_any", "todo"]);
    assert_eq!(result["summary"]["production_sites"], 3);
}

#[test]
#[serial]
fn incomplete_scans_cannot_report_success_or_replace_the_baseline() {
    let file = "crates/a/src/nested/lib.rs";
    for state in ["empty", "missing", "invalid UTF-8", "syntax"] {
        let repo = if state == "empty" {
            fixture(&[])
        } else {
            fixture(&[(file, "fn good() {}")])
        };
        let root = repo.path();
        match state {
            "missing" => fs::remove_file(root.join(file)).unwrap(),
            "invalid UTF-8" => fs::write(root.join(file), [0xff]).unwrap(),
            "syntax" => fs::write(root.join(file), "fn incomplete(").unwrap(),
            _ => {}
        }
        for args in [
            &["check"][..],
            &["check", "--mode", "advisory"],
            &["baseline"],
        ] {
            let out = run(root, args);
            let message = String::from_utf8_lossy(&out.stderr).replace('\\', "/");
            assert!(!out.status.success(), "{state} {args:?} {out:?}");
            assert!(
                message.contains(if state == "empty" { "no tracked" } else { file }),
                "{message}"
            );
            assert!(!root.join(REPORT).exists());
            assert_eq!(fs::read_to_string(root.join(BASELINE)).unwrap(), CLEAN);
        }
    }
}

#[test]
#[serial]
fn regeneration_cannot_authorize_new_sites_or_higher_counts() {
    let file = "crates/a/src/nested/code.rs";
    let line = "let _ = example().unwrap();";
    let repo = fixture(&[(file, &format!("fn f() {{\n{line}\n{line}\n}}"))]);
    let root = repo.path();
    let existing = serde_json::json!({
        "schema_version": "1.0",
        "entries": [{"path":file,"family":"unwrap","selector_kind":"method_call",
                     "selector_callee":"unwrap","snippet":line,"count":1}]
    });
    for baseline in [CLEAN.to_owned(), existing.to_string()] {
        fs::write(root.join(BASELINE), &baseline).unwrap();
        let out = run(root, &["baseline"]);
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(root.join(BASELINE)).unwrap(), baseline);
        let result = report(root);
        assert_eq!(result["summary"]["violations"], 1);
        assert_eq!(result["summary"]["production_sites"], 2);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("crates/a/src/nested/code.rs:2"), "{stderr}");
        if baseline == CLEAN {
            assert_eq!(result["new_entries"][0]["count"], 2);
            assert_eq!(result["new_entries"][0]["first_line"], 2);
        } else {
            let change = &result["count_increases"][0];
            assert_eq!(change["selector_kind"], "method_call");
            assert_eq!(change["baseline"], 1);
            assert_eq!(change["current"], 2);
            assert_eq!(change["first_line"], 2);
        }
    }

    // Git supplies the tracked names. Both commands inspect current contents.
    fs::write(root.join(file), format!("fn f() {{\n\n{line}\n}}")).unwrap();
    assert!(run(root, &["check"]).status.success());
    let mut larger = existing;
    larger["entries"][0]["count"] = 3.into();
    larger["entries"][0]["first_line"] = 1.into();
    fs::write(root.join(BASELINE), larger.to_string()).unwrap();
    assert!(run(root, &["check"]).status.success());
    let change = &report(root)["count_decreases"][0];
    assert_eq!(change["first_line"], 3);
    assert_eq!(change["current"], 1);
    fs::write(root.join(file), "fn f() {}").unwrap();
    let out = run(root, &["baseline"]);
    assert!(out.status.success(), "{out:?}");
    let updated: Value = serde_json::from_slice(&fs::read(root.join(BASELINE)).unwrap()).unwrap();
    assert_eq!(updated["entries"], serde_json::json!([]));
    assert_eq!(report(root)["resolved_entries"][0]["path"], file);
    assert!(run(root, &["check"]).status.success());
}

#[test]
#[serial]
fn unsupported_or_incomplete_baselines_are_never_rewritten() {
    let repo = fixture(&[("crates/a/src/lib.rs", "fn good() {}")]);
    let root = repo.path();
    let entry = serde_json::json!({
        "path":"crates/a/src/lib.rs", "family":"unwrap", "selector_kind":"method_call",
        "selector_callee":"unwrap", "snippet":"f().unwrap()", "count":1
    });
    let mut zero = entry.clone();
    zero["count"] = 0.into();
    let duplicate = serde_json::json!({"schema_version":"1.0","entries":[entry,entry]});
    let invalid_count = serde_json::json!({"schema_version":"1.0","entries":[zero]});
    for baseline in [
        r#"{"schema_version":"2.0","entries":[]}"#,
        r#"{"schema_version":"1.0"}"#,
        &duplicate.to_string(),
        &invalid_count.to_string(),
    ] {
        fs::write(root.join(BASELINE), baseline).unwrap();
        for cmd in ["check", "baseline"] {
            let out = run(root, &[cmd]);
            assert!(!out.status.success(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("no-panic-baseline.json"));
            assert_eq!(fs::read_to_string(root.join(BASELINE)).unwrap(), baseline);
        }
    }
}

#[test]
#[serial]
fn fixtures_leave_the_callers_object_store_untouched() {
    // Run an existing fixture in a child so no other test inherits the override.
    let caller = tempfile::tempdir().unwrap();
    let case = "tracked_crate_roots_and_nested_modules_reach_both_modes";
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case])
        .env("GIT_OBJECT_DIRECTORY", caller.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(case),
        "{out:?}"
    );
    assert!(
        fs::read_dir(caller.path()).unwrap().next().is_none(),
        "fixture wrote to the caller's object store"
    );
}
