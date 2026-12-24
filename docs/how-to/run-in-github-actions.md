# How to run a Shipper release in GitHub Actions

Goal: an explicitly approved workspace release runs through Shipper and retains
the evidence needed to inspect its result and choose a later recovery operation.

> **Destructive live-registry fence:** the workflow below can publish permanent
> versions. Protect the `release` environment with maintainer approval and use
> it only from the repository that owns release authority. Pull requests and
> ordinary CI should use the fake-Cargo/mock-registry recovery rehearsal, not a
> live publish. `EffortlessMetrics/shipper` remains the release-authority
> repository. Its
> `.github/workflows/release.yml` is the production example; the active
> development repository does not own publish credentials.

## Minimal workflow

This example is for GitHub.com with the Cargo workspace at the checkout root.
Create a protected `release` environment with maintainer approval and its
`CARGO_REGISTRY_TOKEN` secret. Select an exact, approved Shipper version already
available on crates.io whose CLI matches the generator used below. For an
unreleased candidate, install the approved source through the release runbook;
an unreleased version cannot be installed from crates.io.

Review the checkout, including Cargo and Shipper configuration, before
approving the job. Confirm the registry name, API URL and index URL match
the intended destination for that credential. A registry name alone does
not pin the API host.

The preflight gate defaults to `require_proven`. Public owners metadata cannot
prove credential scope, so an otherwise successful existing-crate preflight
can remain `not_proven`. A release owner may review the exact source, package
set, registry and auth posture. For that narrow exception, record all three
protected environment values in the same independent release approval:

- `SHIPPER_APPROVED_PREFLIGHT_AUTHORITY=public_owners_unverified`;
- `SHIPPER_APPROVED_RELEASE_SHA`, the exact reviewed source commit;
- `SHIPPER_APPROVED_PREFLIGHT_PLAN_ID`, from the plan independently generated
  and reviewed on that source before dispatch.

The gate compares the latter two values with the actual clean checkout and
generated plan. A retained policy value cannot admit a later source or plan.
The exception accepts only the named authority gap after complete registry and
owners-query evidence and an executed successful workspace dry run. New crates,
skipped checks and other unknowns remain blocked. Do not obtain approval values
from the report or an unreviewed dispatch input. Changed release inputs require
the existing release owner's approval to be renewed; these fields do not grant
publication permission.

Commit `/.shipper/` in the root `.gitignore` before dispatch. Check it with
`git check-ignore -v .shipper/plan.txt`. The workflow creates plan and
preflight files before Shipper checks the working tree. Untracked files
can stop the run. Keep the configuration and ignore rules under review
and [retain the evidence separately](../reference/state-files.md#before-the-first-run).

The final two steps are the output of `shipper ci github-actions`, inserted under
`jobs.publish.steps`. The job installs the tool and performs proof first. Its
preflight uses `--preflight-only`, which writes a session sidecar rather than
creating authoritative publish history that would make the fresh-run step refuse.

```yaml
name: Release

on:
  workflow_dispatch:
    inputs:
      shipper_version:
        description: Exact approved Shipper version available on crates.io
        required: true
        type: string

permissions:
  contents: read

jobs:
  publish:
    runs-on: ubuntu-latest
    environment: release
    timeout-minutes: 180
    env:
      SHIPPER_STATE_DIR: "./.shipper"
    steps:
      - uses: actions/checkout@v6
        with:
          persist-credentials: false

      - name: Install Rust
        uses: dtolnay/rust-toolchain@stable

      - name: Install Shipper
        env:
          SHIPPER_VERSION: ${{ inputs.shipper_version }}
        run: cargo install shipper --version "=$SHIPPER_VERSION" --registry crates-io --locked

      - name: Diagnose release prerequisites
        run: shipper doctor

      - name: Plan
        run: |
          mkdir -p "$SHIPPER_STATE_DIR"
          shipper plan --format json | tee "$SHIPPER_STATE_DIR/plan.txt"

      - name: Upload plan artifact (before anything destructive)
        if: always()
        uses: actions/upload-artifact@v7
        with:
          name: shipper-state-plan-${{ github.run_id }}-${{ github.run_attempt }}
          path: ${{ env.SHIPPER_STATE_DIR }}/
          include-hidden-files: true
          retention-days: 30

      - name: Preflight
        env:
          CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}
          PREFLIGHT_AUTHORITY_POLICY: ${{ vars.SHIPPER_APPROVED_PREFLIGHT_AUTHORITY || 'require_proven' }}
          APPROVED_PREFLIGHT_SOURCE_SHA: ${{ vars.SHIPPER_APPROVED_RELEASE_SHA }}
          APPROVED_PREFLIGHT_PLAN_ID: ${{ vars.SHIPPER_APPROVED_PREFLIGHT_PLAN_ID }}
        shell: bash
        run: |
          set -euo pipefail
          shipper preflight --policy safe --strict-ownership --verify-mode workspace \
            --preflight-only --state-dir "$SHIPPER_STATE_DIR" --format json \
            > "$SHIPPER_STATE_DIR/preflight.json"
          if [[ "${PREFLIGHT_AUTHORITY_POLICY:-require_proven}" == public_owners_unverified ]]; then
            : "${APPROVED_PREFLIGHT_SOURCE_SHA:?set from the independent release approval}"
            : "${APPROVED_PREFLIGHT_PLAN_ID:?set from the same release approval}"
            actual_source_sha=$(git rev-parse --verify HEAD)
            checkout_status=$(git status --porcelain --untracked-files=all)
            test "$actual_source_sha" = "$APPROVED_PREFLIGHT_SOURCE_SHA"
            test -z "$checkout_status"
          fi
          workspace_bytes=$(wc -c < "$SHIPPER_STATE_DIR/preflight_workspace_verify.txt")
          jq -e -s --arg policy "${PREFLIGHT_AUTHORITY_POLICY:-require_proven}" \
            --arg approved_plan_id "${APPROVED_PREFLIGHT_PLAN_ID:-}" \
            --argjson workspace_bytes "$workspace_bytes" \
            --rawfile workspace "$SHIPPER_STATE_DIR/preflight_workspace_verify.txt" \
            --slurpfile plan "$SHIPPER_STATE_DIR/plan.txt" '
            length == 1 and ($plan | length == 1) and
            ($workspace | utf8bytelength) == $workspace_bytes and
            ($workspace | startswith("workspace dry-run: exit_code=0\n\n--- stdout ---\n") and
             (ltrimstr("workspace dry-run: exit_code=0\n\n--- stdout ---\n") |
              split("\n\n--- stderr ---\n") | length > 1 and
              (.[1:] | join("\n\n--- stderr ---\n") | endswith("\n")))) and
            ($plan[0] | .schema_version == "shipper.plan.v1" and
             .outcome.status == "planned" and .outcome.publication_performed == false and
             (.plan_id | type == "string" and length > 0) and
             (.packages | type == "array" and length > 0) and
             all(.packages[]; (.name | type == "string" and length > 0) and
                 (.version | type == "string" and length > 0)) and
             ([.packages[].name] | unique | length) == .publishable_count and
             .publishable_count == (.packages | length)) and
            (.[0] | .dry_run_output as $workspace_evidence |
             [.packages[] | .name + "@" + .version] as $refs |
             .schema_version == "shipper.preflight.v1" and
             .plan_id == $plan[0].plan_id and
             .outcome.publication_performed == false and
             .failed_checks == [] and .token_detected == true and
             (.dry_run_output | capture("^workspace dry-run: exit_code=0; sidecar=(?<sidecar>.+); sidecar_bytes=(?<bytes>[0-9]+); stderr_tail_summary=.+$") |
              (.sidecar | split("\\") | last | split("/") | last == "preflight_workspace_verify.txt") and
              (.bytes | tonumber) == $workspace_bytes) and
             (.packages | type == "array" and length > 0) and
             ([.packages[] | [.name, .version]] == [$plan[0].packages[] | [.name, .version]]) and
             all(.packages[]; .dry_run_status == "passed" and .dry_run_passed == true and
                 .auth_type == "token" and
                 .dry_run_output == $workspace_evidence and .owners_query_status == "passed" and
                 .is_new_crate == false and .already_published == false) and
             (.proofs | type == "array") and
             ([.proofs[] | select(.id == "local_dry_run") | {status, packages}] ==
              [{status: "passed", packages: $refs}]) and
             ([.proofs[] | select(.id == "registry_version_checks") | {status, packages}] ==
              [{status: "completed", packages: $refs}]) and
             ([.proofs[] | select(.id == "owners_query") | {status, packages}] ==
              [{status: "completed", packages: $refs}]) and
             all(.proofs[]; .id == "local_dry_run" or .id == "registry_version_checks" or
                 .id == "owners_query" or (.id == "registry_pacing_estimate" and
                 .status == "completed" and .packages == [])) and
             ([.proofs[] | select(.id == "registry_pacing_estimate")] | length <= 1) and
             (if $policy == "require_proven" then
                .finishability == "proven" and .outcome.status == "proven" and .gaps == [] and
                all(.packages[]; .ownership_verified == true)
              elif $policy == "public_owners_unverified" then
                .plan_id == $approved_plan_id and
                .finishability == "not_proven" and .outcome.status == "not_proven" and
                all(.packages[]; .ownership_verified == false) and
                (.gaps | type == "array" and length == 1) and
                .gaps[0].id == "ownership_unverified" and .gaps[0].status == "not_proven" and
                .gaps[0].packages == $refs
              else false end))
          ' "$SHIPPER_STATE_DIR/preflight.json" >/dev/null

      - name: Upload preflight artifact
        if: always()
        uses: actions/upload-artifact@v7
        with:
          name: shipper-state-preflight-${{ github.run_id }}-${{ github.run_attempt }}
          path: ${{ env.SHIPPER_STATE_DIR }}/
          include-hidden-files: true
          retention-days: 30

      - name: Publish crates from fresh evidence
        shell: bash
        working-directory: ${{ github.workspace }}
        env:
          SHIPPER_STATE_DIR: "./.shipper"
          CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}
        run: |
          if [ -e "$SHIPPER_STATE_DIR" ] || [ -L "$SHIPPER_STATE_DIR" ]; then
            retained=$(find -L "$SHIPPER_STATE_DIR" \( -name state.json -o -name events.jsonl -o -name receipt.json -o -name reconciliation.json \) -print -quit)
            if [ -n "$retained" ]; then
              printf '%s\n' 'Retained release evidence is present. Inspect the selected source artifact and choose an approved recovery operation before publishing.' >&2
              exit 1
            fi
          fi
          shipper publish --quiet --state-dir "$SHIPPER_STATE_DIR"

      - name: Retain Shipper evidence
        if: always()
        uses: actions/upload-artifact@v7
        with:
          name: shipper-state-${{ github.run_id }}-${{ github.run_attempt }}
          path: "./.shipper/"
          include-hidden-files: true
          if-no-files-found: error
```

## Key considerations

### `include-hidden-files: true`

`.shipper/` is a hidden directory. Without this flag, the artifact upload silently skips it. This bit us in rc.1 (issue #89).

### Upload state at every stage

This example assumes existing crates and uses Bash and `jq` on the Ubuntu runner. A zero preflight exit can accompany a
`failed` or `not_proven` report. Require the structured verdict before allowing
publication. Both policies require exactly one completed registry-version
proof and one completed owners-query proof over the full ordered package set,
plus the successful dry-run proof. Other proof items are rejected except one
completed pacing estimate with no package references. The retained workspace
transcript must include both output sections, match the report's sidecar
filename, and have the byte length recorded from the producer's full in-memory
buffer. A newline or footer alone does not prove completion. Failed writes
report an unavailable sidecar. Older reports without this length are unavailable
evidence for this gate. The old absolute checkout prefix is not a portable identity.
Each package must also report the observed resolved `token`; this confirms
credential presence, not the token's actor, scope or publishing authority.
Shipper's own release workflow checks the public destination
and approved package set with `cargo xtask verify-release-plan` before
authentication. It checks the fresh workspace dry-run transcript with
`cargo xtask verify-release-preflight` and binds its authority policy to the
approved release identity. Successful ownership reads alone cannot establish
permission to publish; the narrow policy preserves that `not_proven` verdict
instead of manufacturing a `proven` report. This example's protected
environment decision is separate from Shipper's own release approval.

Upload the selected state directory after plan, after preflight, and after
publish or failure. `if: always()` retains available evidence after a command
failure; it cannot upload files after a runner disappears or guarantee an upload
after hard cancellation. Inspect the retained artifact before choosing recovery.
Keep unrelated files and credentials out of this directory: hidden-file inclusion
uploads its hidden contents too.

### Timeout budget

Registry rate limits and visibility delays can change. Budget from a rehearsal
of the actual package graph, retain Shipper's wait/backoff events, and leave
enough workflow time for evidence upload even after a failure. The example uses
180 minutes; that number is an operator budget, not a registry guarantee.

### Token vs Trusted Publishing

The example above uses `CARGO_REGISTRY_TOKEN` — a long-lived personal
access token stored as a repo secret. The retained 0.4.0 Shipper release
evidence proves that fallback path: it recorded Trusted Publishing token
mint failure, a configured fallback secret, and `selected_token_source =
"fallback_secret"` without storing token values.

Trusted Publishing (OIDC) is the target path once crates.io registration and a
release rehearsal prove it for every crate in the workspace. It uses
short-lived tokens scoped to a specific repo, workflow, ref pattern, and GitHub
Actions environment, with no PATs to rotate or leak. Keep the fallback secret
configured until the Trusted Publishing path is proven end to end.

**One-time setup on crates.io** (per crate):

1. Log in to <https://crates.io>, open the crate's **Settings →
   Trusted Publishing** panel.
2. Add a new trusted publisher:
   - Repository: `<owner>/<repo>`
   - Workflow filename: `release.yml` (or whatever yours is called)
   - Environment: `release` (match the `environment:` name in the job
     below — this is the scope guard)
3. Repeat for **every** crate the workspace publishes. Do NOT enable
   OIDC until the list is complete.

> **Why "every crate"**: if only some crates are registered, an exchanged
> token can still fail on an unregistered crate after earlier publishes
> succeeded. Shipper's preflight ownership checks add evidence for existing
> crates, but do not prove all token permissions. New crates have no owner
> record yet, so their first publication still depends on complete setup.
> Complete registration first; rehearse second; tag third.
>
> **Rehearsal checks the mechanism.** `release.yml`'s
> `release-rehearse` job binds to `environment: release` so the OIDC
> context matches the intended production environment. A successful mint
> establishes that the exchange returned a token; it does not establish
> authorization for every crate or successful publication. A mid-train 401
> can indicate missing registration. Check the retained auth evidence and
> per-crate configuration before choosing a recovery action.

**Token selection fragment**

This excerpt shows how to select a token in a protected publish job. Keep
the checkout review, pinned installation, plan and preflight checks, fresh
state guard and artifact retention from the [complete workflow](#minimal-workflow).
Use the selected credential for the ownership check. This example has a
single protected job. In a workflow with multiple jobs, grant
`id-token: write` only on the job that needs it.

```yaml
permissions:
  contents: read
  id-token: write           # required to mint the OIDC token

jobs:
  publish:
    runs-on: ubuntu-latest
    environment: release    # must match the crates.io trusted-publisher config
    steps:
      # Exchange the workflow's OIDC token for a short-lived
      # crates.io publish token. Output: steps.auth.outputs.token.
      - id: auth
        # Allow an approved fallback to be evaluated after a failed mint.
        continue-on-error: true
        uses: rust-lang/crates-io-auth-action@v1

      - name: shipper publish
        shell: bash
        env:
          # Keep the release workflow's selection: minted output first,
          # then the explicitly configured long-lived fallback secret.
          CARGO_REGISTRY_TOKEN: ${{ steps.auth.outputs.token || secrets.CARGO_REGISTRY_TOKEN }}
          SHIPPER_TOKEN_MINTED: ${{ steps.auth.outputs.token != '' }}
        run: |
          set -euo pipefail
          if [[ -z "${CARGO_REGISTRY_TOKEN//[[:space:]]/}" ]]; then
            echo "::error::No usable publish token; publication was not started." >&2
            exit 1
          fi
          if [[ "$SHIPPER_TOKEN_MINTED" == "true" ]]; then
            echo "Publish token source: trusted_publishing"
          else
            echo "::warning::Publish token source: fallback_secret"
          fi
          shipper publish --policy safe
```

The auth action's
[`continue-on-error`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepscontinue-on-error)
allows a failed mint to reach the explicit fallback selection. A nonempty minted
output wins over the fallback; successful minting also works without a fallback
secret. If the selected token is empty or whitespace-only, the shell exits before
`shipper publish`. A nonempty but unusable minted token does not trigger an
automatic fallback after publication fails. The fixed source labels reveal no
token values. Use the same selected-token expression for Doctor and preflight
when integrating the fragment into your release job.

`shipper doctor` validates the local workflow prerequisites it can see:
`id-token: write`, `environment: release`,
`rust-lang/crates-io-auth-action@v1`, and an explicit
`secrets.CARGO_REGISTRY_TOKEN` fallback. It does not validate crates.io's
per-crate Trusted Publishing registration. Visible OIDC environment variables,
a returned token, per-crate registration, fallback use, and successful publication
are separate observations. Ownership checks for existing crates do not establish
authorization for a new crate's first publication.

The local example fixtures parse this YAML and execute its publish shell with
synthetic tokens and a fake command. They cover minted-token precedence, failed
mint with fallback, minted-only use, and refusal without a usable token. They do
not perform an OIDC exchange, inspect crates.io registration, or publish anything.
The release authority's auth evidence remains owned by
[#105](https://github.com/EffortlessMetrics/shipper/issues/105); this example does
not promote the [Trusted Publishing support tier](../status/SUPPORT_TIERS.md).

When the workflow keeps `secrets.CARGO_REGISTRY_TOKEN` as a fallback,
`shipper doctor` and `shipper preflight` keep that path visible with
advisory warnings. Treat the fallback as the retained proven posture and the
incident-recovery path until newer release evidence proves otherwise. Promote the short-lived token from
`rust-lang/crates-io-auth-action@v1` to the normal release path only after
release evidence proves the token mint path succeeds and fallback use is
explicitly unnecessary for the published crate set.

**Troubleshooting**:

- `id-token: write` missing → GitHub refuses the OIDC exchange → the
  action fails. This example continues to the explicit fallback, or refuses
  publication when no usable token is selected; fix the missing permission.
- Crate not registered as a trusted publisher → `cargo publish` returns
  401 despite a valid-looking token. Check crates.io's Trusted
  Publishing panel for the crate.
- Tag/branch mismatch → token minted for the wrong ref pattern →
  crates.io refuses. The `environment:` name is the tightest scope —
  make sure the workflow's environment matches what you registered.

See the release authority's
[`release.yml`](https://github.com/EffortlessMetrics/shipper/blob/main/.github/workflows/release.yml)
for the production example, and
[#96](https://github.com/EffortlessMetrics/shipper/issues/96) for the migration
history.

### Resume mode

For Shipper's own release workflow, [approve the immediate checkpoint](../release/release-preparation-checklist.md#approve-the-immediate-recovery-checkpoint)
before a fresh `mode=resume` dispatch. The `artifact_run_id` must match
the protected approval for the last run, attempt, artifact ID and archive
digest. The approval also sets the cumulative per-crate attempt limit.
After another interruption, review the latest checkpoint again.

The generated fresh-publication recipe does not download or cache mutable
execution state. For recovery, explicitly select the source run and the named
`shipper-state-<run_id>-<run_attempt>` artifact, restore it into the matching
source checkout with the matching Shipper binary and registry configuration, and
inspect `shipper status --durable` and the retained events. A missing artifact
is a stopped recovery step, not permission to start a new publication.

`publish` can load existing state, but state existence does not authorize a
retry. A controlled `NotPublished` stop requires its supported, explicitly chosen
resume operation and retry budget. `StillUnknown`, mismatched identity, and
unresolved process-cleanup uncertainty require investigation before another
upload. Do not remove evidence or substitute an unconditional `publish` to bypass
those refusals. The generated fresh-run check leaves retained files untouched
and also checks registry subdirectories. An unreadable directory or symlink loop
stops the check before publication; it does not establish fresh state.

### Exit codes

Interpret the exit code from `shipper publish` or `shipper resume` with the
current invocation's output for each registry.

| Code | Meaning | CI action |
|-----:|---------|-----------|
| 0 | All targeted packages were published or skipped | Confirm the intended plan and registries ran |
| 1 | Operational error or controlled stop | Preserve earlier results and inspect each registry before choosing a recovery action |
| 2 | Finalized partial result or Clap usage error | Check the current output to distinguish the two |

A plan with any unfinished package reports `partial_failure` even if every
package failed. Argument errors can leave older state files in place. Never
treat exit `2` as permission to retry. For completed JSON results read
`execution_result` and `outcome.next_action`. Check
`outcome.safe_to_rerun.value` for publish and `outcome.safe_to_resume.value`
for resume. Preflight has a different contract. Require the structured verdict
accepted by the independently approved preflight-authority policy for the exact
matching plan; exit `0` alone is insufficient.

To retain machine-readable output, replace **only the final publish
command** in the approved workflow's guarded shell block with the lines
below. Keep its state-directory check, selected credential, working
directory and always-run evidence upload. Plan and preflight must already
have created the directory. Do not add a second publish step.

```bash
set +e
shipper publish --quiet --state-dir "$SHIPPER_STATE_DIR" --format json \
  > "$SHIPPER_STATE_DIR/publish.json" \
  2> "$SHIPPER_STATE_DIR/publish.stderr"
code=$?
echo "shipper_exit=$code" >> "$GITHUB_OUTPUT"
exit "$code"
```

For wrapped plan-build and publish-engine failures, inspect the redacted
`shipper.publish.error.v1` envelope in `$SHIPPER_STATE_DIR/publish.stderr`. Check
the top-level guidance for that error. A target that fails before
finalization has no completed result of its own. With multiple registries,
an earlier target can already have emitted a result and saved a receipt.
Parser, configuration and option errors can instead produce plain text.
Retain both output files with the rest of the evidence.

The current finalizer emits `success` or `partial_failure`. The schema's
legacy `complete_failure` value is not a current finalizer result.
An approved recovery job can restore the exact artifact to the original
state directory in the matching checkout. Use the same binary, registry
name, API and index settings. A multi-registry publish nests the evidence
under the registry name. Inspect each target separately. The singular
`--registry` flag sets a name. It does not load the corresponding API,
index or policy from the multi-registry list.

For a multi-registry run with the default state root and a registry named
`internal`, use a reviewed configuration whose single `[registry]` entry
matches that target's name, API, index and policy. Keep the other settings
and Cargo registry mapping consistent with the release. Here
`$RECOVERY_CONFIG` points to that file outside the clean checkout.

```bash
shipper status --durable --config "$RECOVERY_CONFIG" \
  --registry internal --state-dir .shipper/internal
```

For a single target, keep its original state directory without adding the
registry name. Require a positive resume decision and the `resume` action.
Keep the same configuration, single registry and state path when invoking
`shipper resume`.

## Generate and place the step snippet

```bash
shipper ci github-actions > shipper-release-steps.yml
```

This produces a YAML **sequence of steps**, not a complete workflow. Keep the
snippet outside `.github/workflows/` and replace the final two steps of the
complete workflow above with it. Save the assembled workflow as
`.github/workflows/release.yml`. Its deliberate manual trigger, protected release
environment, installation and preflight are part of the wrapper, not generated
publication authority.

For a custom directory, including spaces:

```bash
shipper --state-dir 'release evidence' ci github-actions > shipper-release-steps.yml
```

For this example, commit `/release evidence/` in the root `.gitignore`.
Set the wrapper's job-level `SHIPPER_STATE_DIR` to `./release evidence` too, so
plan and preflight use the same directory. The generated publish step passes that
path to Shipper and the upload step names the same directory. Paths must be
literal and relative to the checkout/workspace root; absolute paths, `..`, drive
prefixes, backslashes, globs, control characters and workflow expressions are
refused. Use a dedicated evidence directory. The generator also rejects
`.git` and `.cargo` path components, including mixed-case spellings. The
upload includes hidden files. Keep credentials and unrelated files out of
the directory and check where any links point in the actual checkout.
Spaces, quotes and ordinary Unicode names are supported. The snippet
does not transfer the generator's manifest path or runtime flags: keep the Cargo
workspace at the checkout root and put the intended policy and registry settings
in the reviewed checkout configuration.

The recipe uses GitHub.com's
[`actions/upload-artifact@v7`](https://github.com/actions/upload-artifact), with
hidden-file inclusion and a run/attempt-specific artifact name. Artifact v4 and
later are not supported on GitHub Enterprise Server; this generated recipe does
not claim GHES support. Validate the assembled workflow with the repository's
`actionlint` entry before use. Local fake-Cargo tests establish the command and
file contract, not a hosted artifact transfer or successful live publication.

## See also

- [Publish missing workspace crates](publish-missing-workspace-crates.md) — minimal idempotent publish recipe for CI
- [Tutorial: First publish](../tutorials/first-publish.md)
- [Tutorial: Recover from an interrupted release](../tutorials/recover-from-interruption.md)
- [Release runbook](../release-runbook.md) — operator reference for production releases
