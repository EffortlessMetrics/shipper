//! Cross-check the Rust and Clippy policy against Cargo's actual workspace.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::{read_toml, workspace_root};

const LEDGER: &str = "policy/clippy-lints.toml";

#[derive(Deserialize)]
struct CargoToml {
    workspace: Workspace,
}

#[derive(Deserialize)]
struct Workspace {
    package: Package,
    lints: WorkspaceLints,
}

#[derive(Deserialize)]
struct Package {
    #[serde(rename = "rust-version")]
    rust_version: String,
}

#[derive(Deserialize)]
struct WorkspaceLints {
    rust: toml::Table,
    clippy: toml::Table,
}

impl WorkspaceLints {
    fn levels(&self) -> Result<BTreeMap<String, &str>> {
        let mut levels = BTreeMap::new();
        for (tool, lints) in [("rust", &self.rust), ("clippy", &self.clippy)] {
            for (name, setting) in lints {
                // Cargo accepts both "warn" and { level = "warn", priority = ... }.
                let level = setting
                    .get("level")
                    .unwrap_or(setting)
                    .as_str()
                    .with_context(|| format!("[workspace.lints.{tool}] {name} needs a level"))?;
                let key = format!("{tool}::{}", name.replace('-', "_"));
                ensure!(
                    levels.insert(key.clone(), level).is_none(),
                    "duplicate Cargo lint {key}"
                );
            }
        }
        Ok(levels)
    }
}

#[derive(Deserialize)]
struct ClippyConfig {
    msrv: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    schema_version: String,
    policy: String,
    owner: String,
    status: String,
    msrv: String,
    active: Vec<Active>,
    #[serde(default)]
    planned: Vec<Planned>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Active {
    name: String,
    level: String,
    class: String,
    reason: String,
    since: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Planned {
    name: String,
    min_msrv: String,
    owner: String,
    expected_fallout: String,
    activation: String,
}

fn validate(workspace: &Workspace, clippy: &ClippyConfig, ledger: &Ledger) -> Result<()> {
    let msrv = &workspace.package.rust_version;
    ensure!(
        !msrv.trim().is_empty() && msrv == &clippy.msrv && msrv == &ledger.msrv,
        "MSRV disagreement: Cargo.toml={msrv}, clippy.toml={}, {LEDGER}={}",
        clippy.msrv,
        ledger.msrv
    );
    ensure!(
        ledger.schema_version == "1.0"
            && ledger.policy == "clippy-lints"
            && ledger.status == "active"
            && !ledger.owner.trim().is_empty(),
        "invalid header in {LEDGER}"
    );
    let mut configured = workspace.lints.levels()?;
    ensure!(
        configured.get("rust::unsafe_code") == Some(&"forbid"),
        "rust::unsafe_code must remain forbidden"
    );
    let mut errors = Vec::new();
    let mut names = BTreeSet::new();
    for name in ledger
        .active
        .iter()
        .map(|a| &a.name)
        .chain(ledger.planned.iter().map(|p| &p.name))
    {
        if !names.insert(name) {
            errors.push(format!("duplicate active or planned lint {name}"));
        }
        if !matches!(name.split_once("::"), Some(("clippy" | "rust", lint)) if !lint.is_empty()
            && lint.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        {
            errors.push(format!("invalid lint name {name:?}"));
        }
    }
    for rule in &ledger.active {
        let name = &rule.name;
        if !matches!(rule.level.as_str(), "warn" | "deny" | "forbid") {
            errors.push(format!("{name} has invalid active level {:?}", rule.level));
        }
        if [&rule.class, &rule.reason, &rule.since]
            .iter()
            .any(|v| v.trim().is_empty())
        {
            errors.push(format!("{name} needs class, reason and since"));
        }
        match configured.remove(name) {
            None => errors.push(format!("active {name} is missing from Cargo.toml")),
            Some(level) if level != rule.level => errors.push(format!(
                "{name} level differs: Cargo.toml={level}, {LEDGER}={}",
                rule.level
            )),
            Some(_) => {}
        }
    }
    for rule in &ledger.planned {
        if [
            &rule.min_msrv,
            &rule.owner,
            &rule.expected_fallout,
            &rule.activation,
        ]
        .iter()
        .any(|v| v.trim().is_empty())
        {
            errors.push(format!(
                "{} needs min_msrv, owner, expected_fallout and activation",
                rule.name
            ));
        }
        if configured.remove(&rule.name).is_some() {
            errors.push(format!(
                "planned {} is already enabled in Cargo.toml",
                rule.name
            ));
        }
    }
    for name in configured.keys() {
        errors.push(format!("{name} has no active entry in {LEDGER}"));
    }
    if !errors.is_empty() {
        bail!("check-lint-policy:\n{}", errors.join("\n"));
    }
    Ok(())
}

fn check_inheritance(manifest: &Path) -> Result<()> {
    let cargo: toml::Table = read_toml(manifest)?;
    ensure!(
        cargo
            .get("lints")
            .and_then(|t| t.get("workspace"))
            .and_then(toml::Value::as_bool)
            == Some(true),
        "{} must inherit the workspace lint policy with [lints] workspace = true",
        manifest.display()
    );
    Ok(())
}

pub fn check_lint_policy() -> Result<()> {
    let root = workspace_root()?;
    let cargo: CargoToml = read_toml(&root.join("Cargo.toml"))?;
    let config = read_toml(&root.join("clippy.toml"))?;
    let ledger: Ledger = read_toml(&root.join(LEDGER))?;
    validate(&cargo.workspace, &config, &ledger)?;

    let manifests = crate::package_surface::workspace_manifests(&root)?;
    for manifest in &manifests {
        check_inheritance(manifest)?;
    }
    println!(
        "check-lint-policy: msrv={} rust={} clippy={} planned={} members={}",
        ledger.msrv,
        cargo.workspace.lints.rust.len(),
        cargo.workspace.lints.clippy.len(),
        ledger.planned.len(),
        manifests.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
