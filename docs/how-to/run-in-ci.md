# Run Shipper in GitLab CI, CircleCI or Azure Pipelines

Use these Linux jobs for a **fresh release** after the release owner has
approved the exact source, plan and registry. Generating YAML prints text.
Running the publish job can upload permanent crate versions. Keep credentials
in the repository that owns the release. For Shipper itself that repository
is `EffortlessMetrics/shipper`.

## Generate a job

Run one of these commands from the workspace root. Review the output before
merging it into the indicated configuration file. Redirecting straight to an
existing pipeline file would overwrite it.

| Command | Destination | Release action |
|---|---|---|
| `shipper ci gitlab` | `.gitlab-ci.yml`, default `deploy` stage | Play the manual job on a protected tag. |
| `shipper ci circleci` | `.circleci/config.yml` | Approve `approve-release` on `main`. |
| `shipper ci azure-devops` | `azure-pipelines.yml` | Manually queue the pipeline on `main`. |

For GitHub Actions, use the [dedicated guide](run-in-github-actions.md).
Its generator prints steps to insert under `jobs.publish.steps`.

The [GitLab job](../../templates/gitlab-publish.yml) uses the default state
directory. The [CircleCI](../../templates/circleci-config.yml) and
[Azure](../../templates/azure-pipelines.yml) examples also run formatting,
Clippy and workspace tests in a separate job. Retain your own CI checks and
approval rules when integrating the snippets.

On success, `shipper ci` exits with code 0 and writes YAML to stdout even
with `--quiet` or `--format json`. The generator does not start a release
or create the evidence directory. A refused path exits with code 1 and
a diagnostic on stderr. Check the exit code before using the output.

## Set up the runner

1. Check out the Cargo workspace at the repository root. Commit ignore rules
   for `/target/` and `/.shipper/`. Use a dedicated, ignored directory for
   evidence. Keep unrelated files and credentials out of it.
2. Set `SHIPPER_VERSION` to the exact approved version available on crates.io,
   without a `v` prefix. Match the generator and runner versions. For an
   unreleased candidate, replace the install step with the approved source
   build and put its binary in `$HOME/.cargo/bin`. Ensure the runner can build
   that version and your workspace.
3. Configure `CARGO_REGISTRY_TOKEN` for the reviewed crates.io target. On
   GitLab use a protected, masked variable. On CircleCI put both variables
   in the restricted `cargo-registry` context. On Azure set the token as a
   secret pipeline variable and the version as a regular variable. Restrict
   who can approve, queue or retry a release. Never paste the token into YAML.
4. Review Cargo and Shipper configuration, including the actual API and index
   endpoints. Use `shipper plan` and `shipper preflight --preflight-only
   --format json` on the same source and target before approval. Review
   `finishability`, the checks and any gaps. A zero exit alone can accompany
   a failed or inconclusive assessment. Stop on failure and resolve or
   explicitly review any missing proof with the release owner. The generated
   jobs assume this review has already happened.

## Choose an evidence directory

The generator uses `--state-dir`, then the top-level `state_dir` setting in
`.shipper.toml`, then `.shipper`. To select a different directory for GitLab, run

```bash
shipper --state-dir 'release records' ci gitlab
```

Ignore `/release records/` in the checkout and use that path for the plan
and standalone preflight too. The generated job passes `./release records`
as one argument and retains that same directory as the job artifact.

Use a path below the checkout with forward slashes. Use letters, digits,
dots, hyphens, underscores and interior spaces in directory names. Absolute
paths, parent traversal, globs, variable expressions, `.git` and `.cargo`
are rejected. The last two names are reserved in any letter case at every
level. Keep the directory dedicated to Shipper evidence and free of secrets.
The generator checks names only. Verify link targets in the runner's checkout
before granting access to release credentials.
GitLab also reserves `target/shipper-install` for tool downloads.
The jobs cache Cargo downloads only.

## Check the result before another run

Keep the artifact with its source commit, plan, job and attempt identity.
Verify the upload on your provider, including hidden files and retention on
failure. Configure access and expiry to match your recovery window. A stopped
runner or a missing artifact leaves the registry outcome uncertain.

The fresh job stops if it finds `events.jsonl`, `state.json`, `receipt.json`
or `reconciliation.json` anywhere in the selected directory. A standalone
`--preflight-only` sidecar is allowed. A new runner can start empty even
after another runner uploaded packages. Check the previous run before
approving a retry.

For an interrupted or partial release, download the exact prior artifact
into a separate directory. [Inspect its evidence](inspect-state-and-receipts.md)
and [choose a recovery operation](../tutorials/recover-from-interruption.md)
against the matching source, configuration and registry. Keep the originals
until the outcome is settled. See the [publish and resume exit codes](../reference/cli.md#the-publish--resume-exit-vocabulary).
