//! The repository's Rust and Clippy policy commands.

mod policy;

pub use policy::check_lint_policy;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use regex::Regex;
use serde::Deserialize;

const EXCEPTIONS_LEDGER: &str = "policy/clippy-exceptions.toml";

// ─── check-clippy-exceptions ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ExceptionsLedger {
    #[serde(default)]
    exception: Vec<RawException>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawException {
    lint: Option<String>,
    path: Option<String>,
    owner: Option<String>,
    reason: Option<String>,
    expires: Option<String>,
}

pub fn check_clippy_exceptions() -> Result<()> {
    let workspace_root = workspace_root()?;
    let today = today_iso();

    let ledger: ExceptionsLedger = read_toml(&workspace_root.join(EXCEPTIONS_LEDGER))?;

    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    // Schema + expiry validation.
    for (idx, e) in ledger.exception.iter().enumerate() {
        let label = e
            .lint
            .clone()
            .unwrap_or_else(|| format!("entry {}", idx + 1));
        for (field, present) in [
            ("lint", e.lint.is_some()),
            ("path", e.path.is_some()),
            ("owner", e.owner.is_some()),
            ("reason", e.reason.is_some()),
            ("expires", e.expires.is_some()),
        ] {
            if !present {
                errors.push(format!(
                    "exception {label} missing required field `{field}`"
                ));
            }
        }
        if let Some(exp) = &e.expires
            && date_is_past(exp, &today)
        {
            errors.push(format!(
                "exception {label} expired: expires={exp} today={today}"
            ));
        }
    }

    // Shallow scan for bare `#[allow(clippy::...)]`. Informational only.
    let bare_allows = shallow_bare_allow_scan(&workspace_root)?;
    for occ in &bare_allows {
        warnings.push(format!(
            "bare `#[allow(clippy::...)]` at {} — prefer `#[expect(clippy::..., reason = \"...\")]` (informational; not failing in PR 5)",
            occ
        ));
    }

    println!(
        "check-clippy-exceptions: entries={} expired=0 schema_errors={} bare_allow_informational={}",
        ledger.exception.len(),
        errors.len(),
        bare_allows.len(),
    );
    for w in &warnings {
        println!("note: {w}");
    }

    if !errors.is_empty() {
        for e in &errors {
            eprintln!("error: {e}");
        }
        bail!("check-clippy-exceptions: {} error(s)", errors.len());
    }
    Ok(())
}

fn shallow_bare_allow_scan(workspace_root: &Path) -> Result<Vec<String>> {
    let re = Regex::new(r"#\s*\[\s*allow\s*\(\s*clippy::[A-Za-z0-9_]+")
        .context("compiling bare-allow regex")?;

    let output = Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .arg("ls-files")
        .arg("-z")
        .arg("*.rs")
        .output()
        .context("running `git ls-files -z *.rs`")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`git ls-files -z *.rs` exited {}: {}",
            output.status,
            stderr.trim()
        );
    }

    let mut hits: Vec<String> = Vec::new();
    for entry in output.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let rel = String::from_utf8_lossy(entry).into_owned();
        let abs = workspace_root.join(&rel);
        let content = match fs::read_to_string(&abs) {
            Ok(s) => s,
            Err(_) => continue,
        };
        for (lineno, line) in content.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{}:{}", rel, lineno + 1));
            }
        }
    }
    hits.sort();
    Ok(hits)
}

// ─── Shared helpers ─────────────────────────────────────────────────────────

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("parsing TOML in {}", path.display()))
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .context("CARGO_MANIFEST_DIR not set; run via `cargo xtask`")?;
    let xtask_dir = PathBuf::from(manifest_dir);
    let root = xtask_dir
        .parent()
        .with_context(|| format!("xtask manifest dir has no parent: {}", xtask_dir.display()))?
        .to_path_buf();
    Ok(root)
}

fn today_iso() -> String {
    chrono::Utc::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string()
}

fn date_is_past(date: &str, today: &str) -> bool {
    let parsed = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok();
    let today_parsed = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok();
    match (parsed, today_parsed) {
        (Some(d), Some(t)) => d < t,
        _ => date.trim() < today,
    }
}
