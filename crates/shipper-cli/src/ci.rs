//! Checkout-relative CI recipes for fresh, explicitly approved publications.

use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};

use super::CiCommands;

const FRESH_PUBLISH: &str = r#"if [ -e "$SHIPPER_STATE_DIR" ] || [ -L "$SHIPPER_STATE_DIR" ]; then
  retained=$(find -L "$SHIPPER_STATE_DIR" \( -name state.json -o -name events.jsonl -o -name receipt.json -o -name reconciliation.json \) -print -quit)
  if [ -n "$retained" ]; then
    printf '%s\n' 'Retained release evidence is present. Inspect the selected source artifact and choose an approved recovery operation before publishing.' >&2
    exit 1
  fi
fi
shipper publish --quiet --state-dir "$SHIPPER_STATE_DIR""#;

fn indent(script: &str, prefix: &str) -> String {
    script
        .lines()
        .map(|line| format!("{prefix}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The generated job runs at the checkout/workspace root. A literal relative
/// path has the same meaning to Shipper, Bash and the artifact action.
fn state_path(command: &CiCommands, state_dir: &Path) -> Result<String> {
    let provider = match command {
        CiCommands::GitHubActions => "GitHub Actions",
        CiCommands::GitLab => "GitLab",
        CiCommands::CircleCI => "CircleCI",
        CiCommands::AzureDevOps => "Azure DevOps",
    };
    let raw = state_dir
        .to_str()
        .with_context(|| format!("{provider} state paths must be valid UTF-8"))?;
    ensure!(
        !raw.chars().any(char::is_control)
            && !raw.contains(['\\', ':', '*', '?', '[', ']', '!'])
            && !raw.contains("${{"),
        "{provider} requires a literal relative --state-dir with forward slashes; control characters, drive prefixes, globs and workflow expressions are unsupported"
    );
    let mut components = Vec::new();
    for component in state_dir.components() {
        match component {
            Component::Normal(value) => components.push(
                value
                    .to_str()
                    .with_context(|| format!("{provider} state paths must be valid UTF-8"))?,
            ),
            Component::CurDir => {}
            _ => anyhow::bail!(
                "{provider} requires a checkout-relative --state-dir without parent traversal; absolute paths from the generator's machine are not portable"
            ),
        }
    }
    ensure!(
        !components.is_empty(),
        "{provider} --state-dir must name a directory below the checkout root"
    );
    // All four providers retain the selected directory, including hidden
    // files on GitHub. A recipe can move to a case-insensitive checkout.
    ensure!(
        components.iter().all(|part| {
            !part.eq_ignore_ascii_case(".git") && !part.eq_ignore_ascii_case(".cargo")
        }),
        "{provider} needs a dedicated --state-dir outside Git metadata and Cargo configuration. Choose an evidence directory such as .shipper"
    );
    if !matches!(command, CiCommands::GitHubActions) {
        // The same literal goes through provider variable expansion, artifact
        // matching and a shell assignment. Only admit their common subset.
        ensure!(
            components.iter().all(|part| part.trim() == *part
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || " ._-".contains(c))),
            "{provider} --state-dir needs literal directory names with letters, digits, spaces, dots, hyphens or underscores"
        );
        ensure!(
            !matches!(command, CiCommands::GitLab)
                || !matches!(
                    components.as_slice(),
                    ["target"] | ["target", "shipper-install", ..]
                ),
            "GitLab --state-dir must be separate from the target/shipper-install tool cache"
        );
    }
    // In particular, ./ prevents a leading ~ from becoming an artifact-tool
    // home-directory expansion. Shell expansion cannot reinterpret the env value.
    Ok(format!("./{}", components.join("/")))
}

pub(super) fn render(command: CiCommands, state_dir: &Path) -> Result<String> {
    let path = state_path(&command, state_dir)?;
    match command {
        CiCommands::GitHubActions => github_actions_steps(&path),
        CiCommands::GitLab => Ok(gitlab(&path)),
        CiCommands::CircleCI => Ok(circleci(&path)),
        CiCommands::AzureDevOps => Ok(azure_devops(&path)),
    }
}

fn github_actions_steps(path: &str) -> Result<String> {
    let publish = indent(FRESH_PUBLISH, "    ");
    let shell_path = serde_json::to_string(path)?;
    let artifact_path = serde_json::to_string(&format!("{path}/"))?;
    Ok(format!(
        r#"# GitHub Actions steps for a fresh, approved Shipper publication.
# Insert under jobs.publish.steps; this is not a complete workflow file.
# The Cargo workspace must be at the checkout root. Install Shipper first.
# Use preflight --preflight-only; select retained-artifact recovery separately.
- name: Publish crates from fresh evidence
  shell: bash
  working-directory: ${{{{ github.workspace }}}}
  env:
    SHIPPER_STATE_DIR: {shell_path}
    CARGO_REGISTRY_TOKEN: ${{{{ secrets.CARGO_REGISTRY_TOKEN }}}}
  run: |
{publish}

- name: Retain Shipper evidence
  if: always()
  uses: actions/upload-artifact@v7
  with:
    name: shipper-state-${{{{ github.run_id }}}}-${{{{ github.run_attempt }}}}
    path: {artifact_path}
    include-hidden-files: true
    if-no-files-found: error
"#
    ))
}

// A job variable or an inherited SHIPPER_STATE_DIR could override the literal
// path. Assign it in the publish script so the artifact selector always agrees.
fn publish_script(path: &str, prefix: &str) -> String {
    indent(
        &format!(
            "set -eu\nexport PATH=\"$HOME/.cargo/bin:$PATH\"\nSHIPPER_STATE_DIR='{path}'\n{FRESH_PUBLISH}"
        ),
        prefix,
    )
}

const INSTALL: &str = r#"cargo install shipper --locked --version "=${SHIPPER_VERSION:?Set SHIPPER_VERSION to the approved version}" --root "$HOME/.cargo""#;

fn gitlab(path: &str) -> String {
    let publish = publish_script(path, "      ");
    format!(
        r#"# GitLab CI job for a fresh, approved publication from a protected tag.
# Review the exact checkout, plan and preflight --preflight-only report first.
# Use the default deploy stage. Configure SHIPPER_VERSION and a masked,
# protected CARGO_REGISTRY_TOKEN. Ignore /target/ and the evidence directory.
publish:
  image: rust:1.95
  stage: deploy
  rules:
    - if: '$CI_COMMIT_TAG && $CI_COMMIT_REF_PROTECTED == "true"'
      when: manual
  cache:
    key: shipper-archives-$CI_COMMIT_REF_SLUG
    paths:
      - target/shipper-install/registry/cache/
  script:
    - CARGO_HOME="$CI_PROJECT_DIR/target/shipper-install" {INSTALL}
    - |
{publish}
  artifacts:
    when: always
    paths:
      - "{path}/"
    expire_in: 30 days
"#
    )
}

fn circleci(path: &str) -> String {
    let publish = publish_script(path, "            ");
    format!(
        r#"# CircleCI config for a fresh, approved publication from main.
# Review the exact checkout, plan and preflight --preflight-only report first.
# Restrict the cargo-registry context and set SHIPPER_VERSION and CARGO_REGISTRY_TOKEN there.
version: 2.1
jobs:
  publish:
    docker:
      - image: cimg/rust:1.95
    steps:
      - checkout
      - restore_cache:
          keys:
            - shipper-archives-{{{{ arch }}}}-
      - run:
          name: Install Shipper
          command: {INSTALL}
      - save_cache:
          key: shipper-archives-{{{{ arch }}}}-{{{{ .Revision }}}}
          paths:
            - ~/.cargo/registry/cache
      - run:
          name: Publish crates
          command: |
{publish}
          no_output_timeout: 60m
      - store_artifacts:
          path: "{path}"
          destination: shipper-state
workflows:
  publish:
    jobs:
      - approve-release:
          type: approval
          filters:
            branches:
              only: main
      - publish:
          requires:
            - approve-release
          filters:
            branches:
              only: main
          context: cargo-registry
"#
    )
}

fn azure_devops(path: &str) -> String {
    let publish = publish_script(path, "      ");
    format!(
        r#"# Azure DevOps pipeline for a fresh, approved manual publication from main.
# Review the exact checkout, plan and preflight --preflight-only report first.
# Set SHIPPER_VERSION and the secret pipeline variable CARGO_REGISTRY_TOKEN.
trigger: none
pr: none
pool:
  vmImage: ubuntu-latest
steps:
  - task: Cache@2
    displayName: Cache Cargo downloads
    inputs:
      key: 'shipper-archives | "$(Agent.OS)" | "$(Build.SourceVersion)"'
      restoreKeys: 'shipper-archives | "$(Agent.OS)"'
      path: $(Pipeline.Workspace)/.cargo/registry/cache
  - bash: {INSTALL}
    displayName: Install Shipper
    env:
      CARGO_HOME: $(Pipeline.Workspace)/.cargo
  - bash: |
{publish}
    displayName: Publish crates
    condition: and(succeeded(), eq(variables['Build.Reason'], 'Manual'), eq(variables['Build.SourceBranch'], 'refs/heads/main'))
    env:
      CARGO_REGISTRY_TOKEN: $(CARGO_REGISTRY_TOKEN)
  - publish: "{path}"
    displayName: Retain Shipper evidence
    condition: always()
    artifact: shipper-state-$(System.JobAttempt)
"#
    )
}
