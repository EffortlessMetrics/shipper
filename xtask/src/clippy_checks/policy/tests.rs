use super::*;

fn sample() -> (Workspace, ClippyConfig, Ledger) {
    let manifest: CargoToml = toml::from_str(
        r#"
        [workspace.package]
        rust-version = "1.95"
        [workspace.lints.rust]
        unsafe_code = "forbid"
        unused_must_use = { level = "deny", priority = 1 }
        [workspace.lints.clippy]
        dbg-macro = "deny"
    "#,
    )
    .unwrap();
    let ledger = toml::from_str(
        r#"
        schema_version = "1.0"
        policy = "clippy-lints"
        owner = "rust/lints"
        status = "active"
        msrv = "1.95"
        [[active]]
        name = "rust::unsafe_code"
        level = "forbid"
        class = "safety"
        reason = "No unsafe code"
        since = "1.92"
        [[active]]
        name = "rust::unused_must_use"
        level = "deny"
        class = "correctness"
        reason = "Handle errors"
        since = "1.95"
        [[active]]
        name = "clippy::dbg_macro"
        level = "deny"
        class = "hygiene"
        reason = "Avoid debug output"
        since = "1.95"
        [[planned]]
        name = "clippy::future_check"
        min_msrv = "1.100"
        expected_fallout = "unknown"
        owner = "rust/lints"
        activation = "After the toolchain upgrade and audit"
    "#,
    )
    .unwrap();
    (
        manifest.workspace,
        ClippyConfig {
            msrv: "1.95".into(),
        },
        ledger,
    )
}

#[test]
fn accepts_inline_levels_hyphenated_names_and_unconfigured_plans() {
    let (ws, config, ledger) = sample();
    validate(&ws, &config, &ledger).unwrap();
}

#[test]
fn rejects_every_direction_of_lint_drift_in_one_report() {
    let (mut ws, config, mut ledger) = sample();
    ws.lints.clippy.remove("dbg-macro");
    ws.lints.clippy.insert("future_check".into(), "warn".into());
    ws.lints.rust.insert("unknown_lints".into(), "deny".into());
    ledger.active[1].level = "warn".into();
    let err = validate(&ws, &config, &ledger).unwrap_err().to_string();
    for finding in [
        "active clippy::dbg_macro is missing",
        "planned clippy::future_check is already enabled",
        "rust::unknown_lints has no active entry",
        "rust::unused_must_use level differs",
    ] {
        assert!(err.contains(finding), "{err}");
    }
}

fn rejects(expected: &str, edit: impl FnOnce(&mut Workspace, &mut ClippyConfig, &mut Ledger)) {
    let (mut ws, mut config, mut ledger) = sample();
    edit(&mut ws, &mut config, &mut ledger);
    let err = validate(&ws, &config, &ledger).unwrap_err().to_string();
    assert!(err.contains(expected), "expected {expected} in {err}");
}

#[test]
fn duplicate_names_cannot_hide_in_either_list() {
    rejects("duplicate active or planned", |_, _, ledger| {
        ledger.active[2].name = ledger.active[1].name.clone();
    });
    rejects("duplicate active or planned", |_, _, ledger| {
        ledger.planned[0].name = ledger.active[1].name.clone();
    });
}

#[test]
fn metadata_and_msrv_are_required() {
    rejects("invalid lint name", |_, _, ledger| {
        ledger.active[1].name = "rustc::unknown".into()
    });
    rejects("class, reason and since", |_, _, ledger| {
        ledger.active[2].reason = " ".into()
    });
    rejects("min_msrv, owner", |_, _, ledger| {
        ledger.planned[0].owner.clear()
    });
    rejects("invalid header", |_, _, ledger| {
        ledger.schema_version = "0.9".into()
    });
    rejects("MSRV disagreement", |_, _, ledger| {
        ledger.msrv = "1.94".into()
    });
    rejects("MSRV disagreement", |_, config, _| {
        config.msrv = "1.94".into()
    });
}

#[test]
fn agreement_does_not_authorize_disabling_rules_or_relaxing_unsafe_code() {
    rejects("invalid active level", |ws, _, ledger| {
        ledger.active[2].level = "allow".into();
        ws.lints.clippy.insert("dbg-macro".into(), "allow".into());
    });
    rejects("must remain forbidden", |ws, _, ledger| {
        ledger.active[0].level = "deny".into();
        ws.lints.rust.insert("unsafe_code".into(), "deny".into());
    });
}

#[test]
#[serial_test::serial]
fn member_must_opt_in_even_when_it_lists_local_lints() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Cargo.toml");
    for missing in [
        "",
        "[lints]\nworkspace = false",
        "[lints.rust]\nunsafe_code = 'forbid'",
    ] {
        std::fs::write(&path, missing).unwrap();
        assert!(check_inheritance(&path).is_err(), "{missing}");
    }
    std::fs::write(&path, "[lints]\nworkspace = true").unwrap();
    check_inheritance(&path).unwrap();
}

#[test]
fn repository_policy_matches_every_member() -> Result<()> {
    check_lint_policy()
}
