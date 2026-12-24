//! Exercise the workspace policy in Cargo, including warn/deny levels.
//! Each pair gets its own line and module so a diagnostic from another case
//! cannot satisfy it. Only Clippy reads the specimens. They are never executed.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

// (qualified policy name, rejected example, clean control)
const CASES: &[(&str, &str, &str)] = &[
    (
        "rust::unsafe_code",
        "pub unsafe fn operation() {}",
        "pub fn operation() {}",
    ),
    (
        "rust::unsafe_op_in_unsafe_fn",
        "pub unsafe fn read(p: *const u8) -> u8 { *p }",
        "pub fn read(p: &u8) -> u8 { *p }",
    ),
    (
        "rust::unused_must_use",
        "pub fn check() { std::fs::metadata(\".\"); }",
        "pub fn check() -> std::io::Result<std::fs::Metadata> { std::fs::metadata(\".\") }",
    ),
    (
        "rust::unexpected_cfgs",
        "#[cfg(tset)] pub fn check() {}",
        "#[cfg(test)] pub fn check() {}",
    ),
    (
        "rust::const_item_mutation",
        "pub fn change() { const X: [u8; 1] = [1]; X[0] = 2; }",
        "pub fn change() -> [u8; 1] { let mut x = [1]; x[0] = 2; x }",
    ),
    (
        "rust::unknown_lints",
        "#[warn(invented_lint)] pub fn check() {}",
        "#[warn(unused_variables)] pub fn check() {}",
    ),
    (
        "rust::renamed_and_removed_lints",
        "#[warn(bare_trait_object)] pub fn check() {}",
        "#[warn(bare_trait_objects)] pub fn check() {}",
    ),
    (
        "rust::unfulfilled_lint_expectations",
        "#[expect(unused_variables, reason = \"example\")] pub fn check() {}",
        "#[expect(unused_variables, reason = \"example\")] pub fn check() { let x = 1; }",
    ),
    (
        "rust::function_casts_as_integer",
        "pub fn ptr() -> usize { ptr as usize }",
        "pub fn ptr() -> usize { ptr as *const () as usize }",
    ),
    (
        "rust::unused_visibilities",
        "pub const _: () = ();",
        "const _: () = ();",
    ),
    (
        "clippy::dbg_macro",
        "pub fn value(x: u8) -> u8 { dbg!(x) }",
        "pub fn value(x: u8) -> u8 { x }",
    ),
    (
        "clippy::todo",
        "pub fn work() { todo!() }",
        "pub fn work() {}",
    ),
    (
        "clippy::unimplemented",
        "pub fn work() { unimplemented!() }",
        "pub fn work() {}",
    ),
    (
        "clippy::same_length_and_capacity",
        "pub fn keep(v: Vec<u8>) -> Vec<u8> { let (p, n, _) = v.into_raw_parts(); unsafe { Vec::from_raw_parts(p, n, n) } }",
        "pub fn keep(v: Vec<u8>) -> Vec<u8> { v }",
    ),
    (
        "clippy::manual_ilog2",
        "pub fn log(x: u32) -> u32 { x.ilog(2) }",
        "pub fn log(x: u32) -> u32 { x.ilog2() }",
    ),
    (
        "clippy::decimal_bitwise_operands",
        "pub fn mask(n: u32) -> u32 { n & 14 }",
        "pub fn mask(n: u32) -> u32 { n & 0b1110 }",
    ),
    (
        "clippy::needless_type_cast",
        "pub fn sum() -> u32 { let x: u8 = 42; x as u32 + x as u32 }",
        "pub fn sum() -> u32 { let x: u32 = 42; x + x }",
    ),
    (
        "clippy::manual_checked_ops",
        "pub fn div(n: u32, d: u32) -> Option<u32> { if d != 0 { Some(n / d) } else { None } }",
        "pub fn div(n: u32, d: u32) -> Option<u32> { n.checked_div(d) }",
    ),
    (
        "clippy::manual_take",
        "pub fn take(mut x: bool) -> (bool, bool) { let was = if x { x = false; true } else { false }; (x, was) }",
        "pub fn take(mut x: bool) -> (bool, bool) { let was = std::mem::take(&mut x); (x, was) }",
    ),
    (
        "clippy::unnecessary_trailing_comma",
        r#"pub fn text(n: u8) -> String { format!("n={}", n,) }"#,
        r#"pub fn text(n: u8) -> String { format!("n={n}") }"#,
    ),
    (
        "clippy::disallowed_fields",
        "pub fn bound(r: std::ops::Range<u8>) -> u8 { r.start }",
        "pub fn bound(r: std::ops::Range<u8>) -> u8 { r.end }",
    ),
    (
        "clippy::duration_suboptimal_units",
        "pub fn day() -> std::time::Duration { std::time::Duration::from_secs(86_400) }",
        "pub fn day() -> std::time::Duration { std::time::Duration::from_hours(24) }",
    ),
    (
        "clippy::too_many_arguments",
        "pub fn args(_:u8,_:u8,_:u8,_:u8,_:u8,_:u8,_:u8,_:u8,_:u8) {}",
        "pub fn args(_:u8,_:u8,_:u8,_:u8,_:u8,_:u8,_:u8,_:u8) {}",
    ),
    (
        "clippy::type_complexity",
        // The reference adds one point to the score of 300.
        "pub fn nesting(_: (Vec<Option<u8>>, Vec<Option<u8>>, Vec<Option<u8>>, &u8)) {}",
        "pub fn nesting(_: (Vec<Option<u8>>, Vec<Option<u8>>, Vec<Option<u8>>, u8)) {}",
    ),
    (
        "clippy::ignore_without_reason",
        "#[test] #[ignore] fn integration() {}",
        "#[test] #[ignore = \"requires a native host\"] fn integration() {}",
    ),
    (
        "clippy::fallible_impl_from",
        "pub struct Id(u8); impl From<&str> for Id { fn from(s: &str) -> Self { Self(s.parse().unwrap()) } }",
        "pub struct Id(pub u8); impl TryFrom<&str> for Id { type Error = std::num::ParseIntError; fn try_from(s: &str) -> Result<Self, Self::Error> { s.parse().map(Self) } }",
    ),
    (
        "clippy::unchecked_time_subtraction",
        "use std::time::*; pub fn earlier(t: Instant, d: Duration) -> Instant { t - d }",
        "use std::time::*; pub fn earlier(t: Instant, d: Duration) -> Option<Instant> { t.checked_sub(d) }",
    ),
    (
        "clippy::path_buf_push_overwrite",
        r#"pub fn append(p: &mut std::path::PathBuf) { p.push("/tmp"); }"#,
        r#"pub fn append(p: &mut std::path::PathBuf) { p.push("tmp"); }"#,
    ),
    (
        "clippy::debug_assert_with_mut_call",
        "pub fn check(v: &mut Vec<u8>) { debug_assert!(v.pop().is_some()); }",
        "pub fn check(v: &mut Vec<u8>) { let last = v.pop(); debug_assert!(last.is_some()); }",
    ),
    (
        "clippy::unused_result_ok",
        "pub fn discard(v: Result<(), ()>) { v.ok(); }",
        "pub fn discard(v: Result<(), ()>) { let _ = v; }",
    ),
    (
        "clippy::read_zero_byte_vec",
        "pub fn read(mut f: impl std::io::Read) -> std::io::Result<usize> { let mut buf = Vec::with_capacity(64); f.read(&mut buf) }",
        "pub fn read(mut f: impl std::io::Read) -> std::io::Result<usize> { f.read(&mut [0; 64]) }",
    ),
    (
        "clippy::manual_midpoint",
        "pub fn mid(a: u32, b: u32) -> u32 { (a + b) / 2 }",
        "pub fn mid(a: u32, b: u32) -> u32 { a.midpoint(b) }",
    ),
    (
        "clippy::manual_instant_elapsed",
        "use std::time::*; pub fn elapsed(t: Instant) -> Duration { Instant::now() - t }",
        "use std::time::*; pub fn elapsed(t: Instant) -> Duration { t.elapsed() }",
    ),
    (
        "clippy::suspicious_xor_used_as_pow",
        "pub fn power() -> u32 { 2 ^ 8 }",
        "pub fn power() -> u32 { 2u32.pow(8) }",
    ),
];

#[test]
#[serial_test::serial]
fn workspace_rules_fire_at_the_configured_level_and_accept_clean_controls() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let manifest: toml::Table = fs::read_to_string(root.join("Cargo.toml"))?.parse()?;
    let workspace = &manifest["workspace"];
    let ledger: toml::Table = fs::read_to_string(root.join("policy/clippy-lints.toml"))?.parse()?;
    let mut levels: BTreeMap<_, _> = ledger["active"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| {
            (
                rule["name"].as_str().unwrap(),
                rule["level"].as_str().unwrap(),
            )
        })
        .collect();

    let mut bad = String::new();
    let mut good = String::new();
    let mut expected = BTreeMap::new();
    for (index, &(name, rejected, clean)) in CASES.iter().enumerate() {
        let level = levels
            .remove(name)
            .with_context(|| format!("duplicate or unconfigured case {name}"))?;
        let severity = if level == "warn" { "warning" } else { "error" };
        // rustc reports this particular lint under its ordinary error code.
        let code = match name {
            "rust::unsafe_op_in_unsafe_fn" => "E0133",
            _ => name.strip_prefix("rust::").unwrap_or(name),
        };
        ensure!(!rejected.contains('\n'), "{name} must fit on one line");
        expected.insert((index as u64 + 1, code.to_owned()), severity);
        writeln!(bad, "pub mod case_{index} {{ {rejected} }}")?;
        writeln!(good, "pub mod case_{index} {{ {clean} }}")?;
    }
    ensure!(
        levels.is_empty(),
        "active lints missing compiler cases: {levels:?}"
    );

    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let mut probe = toml::toml! {
        [package]
        name = "shipper-lint-probe"
        version = "0.0.0"
        [workspace]
        [lints]
        workspace = true
    };
    for field in ["edition", "rust-version"] {
        probe["package"]
            .as_table_mut()
            .unwrap()
            .insert(field.to_string(), workspace["package"][field].clone());
    }
    probe["workspace"]
        .as_table_mut()
        .unwrap()
        .insert("lints".into(), workspace["lints"].clone());
    fs::write(dir.join("Cargo.toml"), toml::to_string(&probe)?)?;
    // The field restriction is dormant in production. Exercise its mechanism
    // on a standard field without imposing an artificial product restriction.
    let mut config: toml::Table = fs::read_to_string(root.join("clippy.toml"))?.parse()?;
    config.insert(
        "disallowed-fields".into(),
        vec!["std::ops::Range::start"].into(),
    );
    fs::write(dir.join("clippy.toml"), toml::to_string(&config)?)?;
    fs::create_dir(dir.join("src"))?;

    let run = |source: &str| -> Result<_> {
        fs::write(dir.join("src/lib.rs"), source)?;
        // Inherit the toolchain. Isolate output and measure the manifest
        // levels even when the outer build promotes warnings to errors.
        Command::new(env!("CARGO"))
            .current_dir(dir)
            .env("CLIPPY_CONF_DIR", dir)
            .env_remove("RUSTFLAGS")
            // An unset variable falls back to target and build rustflags.
            .env("CARGO_ENCODED_RUSTFLAGS", "")
            .args([
                "clippy",
                "--tests",
                "--offline",
                "--target-dir",
                "target",
                "--message-format=json",
            ])
            .output()
            .context("running the lint fixture with cargo clippy")
    };
    let output = run(&bad)?;
    ensure!(!output.status.success(), "invalid lint fixture passed");
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let event: Value = serde_json::from_str(line)?;
        let message = &event["message"];
        let Some(code) = message["code"]["code"].as_str() else {
            continue;
        };
        for span in message["spans"].as_array().into_iter().flatten() {
            if span["is_primary"] == true {
                let line = span["line_start"].as_u64().unwrap();
                if let Some(level) = expected.remove(&(line, code.to_owned())) {
                    ensure!(
                        message["level"] == level,
                        "expected {code} at {level}: {message}"
                    );
                }
            }
        }
    }
    ensure!(
        expected.is_empty(),
        "missing diagnostics {expected:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = run(&good)?;
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let event: Value = serde_json::from_str(line)?;
        if event["reason"] == "compiler-message" {
            anyhow::bail!("clean control: {}", event["message"]["rendered"]);
        }
    }
    ensure!(
        output.status.success(),
        "clean control failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
