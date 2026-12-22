//! Parse actual provider YAML, then exercise its publication step locally.
use super::*;
use serial_test::serial;
use yaml_serde::Value;

const PROVIDERS: [&str; 3] = ["gitlab", "circleci", "azure-devops"];
const SECRET: &str = "ci-generator-sentinel";

fn generate(provider: &str, state_dir: &str) -> Result<Value> {
    let generator = tempdir()?;
    let output = shipper_cmd()
        .current_dir(generator.path())
        .env("CARGO_REGISTRY_TOKEN", SECRET)
        .args(["--state-dir", state_dir, "ci", provider])
        .timeout(Duration::from_secs(20))
        .output()?;
    ensure!(output.status.success(), "{provider} failed to generate");
    let yaml = String::from_utf8(output.stdout)?;
    ensure!(!yaml.contains(SECRET));
    ensure!(!yaml.contains(&*generator.path().to_string_lossy()));
    Ok(yaml_serde::from_str(&yaml)?)
}

// Check the provider-specific controls as well as which steps actually run.
fn recipe<'a>(provider: &str, yaml: &'a Value) -> Result<(&'a str, &'a str, &'a str)> {
    let (install, publish, artifact) = match provider {
        "gitlab" => {
            let job = &yaml["publish"];
            ensure!(job["rules"][0]["when"] == "manual");
            ensure!(
                job["rules"][0]["if"] == r#"$CI_COMMIT_TAG && $CI_COMMIT_REF_PROTECTED == "true""#
            );
            ensure!(job["artifacts"]["when"] == "always");
            ensure!(
                job["cache"]["paths"]
                    .as_sequence()
                    .context("cache paths")?
                    .as_slice()
                    == ["target/shipper-install/registry/cache/"]
            );
            (
                &job["script"][0],
                &job["script"][1],
                &job["artifacts"]["paths"][0],
            )
        }
        "circleci" => {
            let jobs = &yaml["workflows"]["publish"]["jobs"];
            ensure!(jobs[0]["approve-release"]["type"] == "approval");
            ensure!(jobs[1]["publish"]["requires"][0] == "approve-release");
            ensure!(jobs[1]["publish"]["context"] == "cargo-registry");
            ensure!(jobs[1]["publish"]["filters"]["branches"]["only"] == "main");
            let steps = &yaml["jobs"]["publish"]["steps"];
            ensure!(
                steps[3]["save_cache"]["paths"]
                    .as_sequence()
                    .context("cache paths")?
                    .as_slice()
                    == ["~/.cargo/registry/cache"]
            );
            ensure!(
                steps[4]["run"]["environment"].is_null(),
                "leave the context token intact"
            );
            (
                &steps[2]["run"]["command"],
                &steps[4]["run"]["command"],
                &steps[5]["store_artifacts"]["path"],
            )
        }
        "azure-devops" => {
            ensure!(yaml["trigger"] == "none" && yaml["pr"] == "none");
            let steps = &yaml["steps"];
            ensure!(steps[0]["inputs"]["path"] == "$(Pipeline.Workspace)/.cargo/registry/cache");
            ensure!(
                steps[2]["condition"]
                    .as_str()
                    .context("condition")?
                    .contains("'Manual'")
            );
            ensure!(steps[2]["env"]["CARGO_REGISTRY_TOKEN"] == "$(CARGO_REGISTRY_TOKEN)");
            ensure!(steps[3]["condition"] == "always()");
            (&steps[1]["bash"], &steps[2]["bash"], &steps[3]["publish"])
        }
        _ => bail!("unknown provider"),
    };
    Ok((
        install.as_str().context("installer")?,
        publish.as_str().context("publish script")?,
        artifact.as_str().context("artifact selector")?,
    ))
}

#[cfg_attr(shipper_packaged, ignore = "needs repository CI templates")]
#[test]
#[serial]
fn ci_providers_checked_in_examples_match_the_generated_publication() -> Result<()> {
    let gitlab: Value = yaml_serde::from_str(&checkout::fixture("templates/gitlab-publish.yml"))?;
    ensure!(gitlab == generate("gitlab", ".shipper")?);

    let circle: Value = yaml_serde::from_str(&checkout::fixture("templates/circleci-config.yml"))?;
    let generated = generate("circleci", ".shipper")?;
    ensure!(circle["jobs"]["publish"] == generated["jobs"]["publish"]);
    let jobs = &circle["workflows"]["publish"]["jobs"];
    ensure!(jobs[1]["approve-release"]["requires"][0] == "check");
    ensure!(jobs[2] == generated["workflows"]["publish"]["jobs"][1]);

    let azure: Value = yaml_serde::from_str(&checkout::fixture("templates/azure-pipelines.yml"))?;
    let generated = generate("azure-devops", ".shipper")?;
    ensure!(azure["jobs"][1]["dependsOn"] == "check");
    ensure!(azure["jobs"][1]["steps"] == generated["steps"]);
    ensure!(azure["trigger"] == "none" && azure["pr"] == "none");
    Ok(())
}

#[test]
#[serial]
fn ci_providers_share_one_checkout_relative_path_and_cache_only_downloads() -> Result<()> {
    for provider in PROVIDERS {
        for (input, expected) in [
            (".shipper", "./.shipper"),
            (
                "./release records//./évidence",
                "./release records/évidence",
            ),
        ] {
            let yaml = generate(provider, input)?;
            let (install, script, artifact) = recipe(provider, &yaml)?;
            ensure!(
                install
                    .contains(r#"cargo install shipper --locked --version "=${SHIPPER_VERSION:?"#)
            );
            ensure!(script.contains(&format!("SHIPPER_STATE_DIR='{expected}'")));
            ensure!(artifact.trim_end_matches('/') == expected);
        }
    }
    Ok(())
}

#[test]
#[serial]
fn ci_providers_quiet_output_is_yaml_and_cli_overrides_the_workspace_setting() -> Result<()> {
    let root = tempdir()?;
    create_single_crate_workspace(root.path());
    fs::write(
        root.path().join(".shipper.toml"),
        r#"state_dir = "from config""#,
    )?;
    for provider in PROVIDERS {
        for (extra, expected) in [
            (&[][..], "from config"),
            (&["--state-dir", "override"][..], "override"),
        ] {
            let output = shipper_cmd()
                .current_dir(root.path())
                .args(["ci", provider, "--quiet", "--format", "json"])
                .args(extra)
                .timeout(Duration::from_secs(20))
                .output()?;
            ensure!(output.status.success() && output.stderr.is_empty());
            let yaml: Value = yaml_serde::from_slice(&output.stdout)?;
            ensure!(yaml == generate(provider, expected)?);
            ensure!(!root.path().join(expected).exists());
        }
    }
    Ok(())
}

#[test]
#[serial]
fn ci_providers_check_the_effective_evidence_path_before_printing_yaml() -> Result<()> {
    let root = tempdir()?;
    create_single_crate_workspace(root.path());
    fs::write(
        root.path().join(".shipper.toml"),
        r#"state_dir = "proof/.Cargo""#,
    )?;
    for provider in ["github-actions", "gitlab", "circleci", "azure-devops"] {
        let run = |args: &[&str]| {
            shipper_cmd()
                .current_dir(root.path())
                .args(["ci", provider, "--quiet"])
                .args(args)
                .timeout(Duration::from_secs(20))
                .output()
        };
        let refused = run(&[])?;
        ensure!(refused.status.code() == Some(1) && refused.stdout.is_empty());
        let error = String::from_utf8(refused.stderr)?;
        ensure!(error.contains("--state-dir") && error.contains(".shipper"));
        ensure!(!error.contains("proof/.Cargo"));
        let allowed = run(&["--state-dir", ".shipper"])?;
        ensure!(allowed.status.success() && allowed.stderr.is_empty());
        let recipe: Value = yaml_serde::from_slice(&allowed.stdout)?;
        ensure!(recipe == generate(provider, ".shipper")?);
    }
    ensure!(!root.path().join("proof").exists() && !root.path().join(".shipper").exists());
    Ok(())
}

#[test]
#[serial]
fn ci_providers_refuse_nonportable_paths_without_partial_yaml() -> Result<()> {
    let root = tempdir()?;
    for provider in PROVIDERS {
        for path in [
            ".",
            "/tmp/release",
            "../elsewhere",
            "child/../state",
            "C:/state",
            r"one\two",
            "archive/*",
            "bad\njob",
            "'quoted'",
            "$CI_PROJECT_DIR",
            "$(Pipeline.Workspace)",
            "<< pipeline.id >>",
            ".cargo",
            ".git/objects",
            "release/.GiT",
            ".CARGO/records",
            "trailing ",
        ]
        .into_iter()
        .chain((provider == "gitlab").then_some("target/shipper-install/registry"))
        {
            let output = shipper_cmd()
                .current_dir(root.path())
                .args(["ci", provider, "--state-dir", path])
                .timeout(Duration::from_secs(20))
                .output()?;
            ensure!(
                !output.status.success() && output.stdout.is_empty(),
                "{provider} accepted {path:?}"
            );
            ensure!(String::from_utf8_lossy(&output.stderr).contains("--state-dir"));
        }
    }
    Ok(())
}

#[cfg_attr(shipper_packaged, ignore = "needs repository Actions guide")]
#[test]
#[cfg(unix)]
#[serial]
fn ci_providers_publish_and_retain_success_and_failure_at_the_selected_path() -> Result<()> {
    for provider in PROVIDERS {
        for success in [true, false] {
            let path = "release records/ci";
            let yaml = generate(provider, path)?;
            let (_, script, artifact) = recipe(provider, &yaml)?;
            // Resolve the installer target to the fixture's CLI shim even
            // when a developer has a real shipper in $HOME/.cargo/bin.
            let script = format!("shipper() {{ ./fake-bin/shipper \"$@\"; }}\n{script}");
            super::ci_github_actions::assert_publication(path, &script, artifact, success)
                .with_context(|| format!("{provider}, success={success}"))?;
        }
    }
    Ok(())
}
