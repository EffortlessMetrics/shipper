# Shipper release operator runbook

Status: active

This runbook is the ordered procedure for preparing, promoting, rehearsing, publishing, and closing a Shipper release. Use it with a copied [release preparation checklist](release/release-preparation-checklist.md); the checklist is the durable evidence record, while this document explains the procedure and stop decisions.

Shell examples use Bash with `pipefail`. On Windows, use equivalent PowerShell commands and record the same identities and results.

## Non-negotiable authority boundary

| Repository | Authority | Normal merge method |
| --- | --- | --- |
| `EffortlessMetrics/shipper-swarm` | development, Changie fragments, changelog preparation, candidate proof, source freeze | squash-merged PRs |
| `EffortlessMetrics/shipper` | release rehearsal, tags, crates.io publication, GitHub Release, signing, and credentials | merge commits |

The shared `.github/workflows/release.yml` file is intentionally inert in `shipper-swarm`. Jobs that can rehearse, publish, resume a train, build release artifacts, or create a GitHub Release are guarded by:

```text
github.repository == 'EffortlessMetrics/shipper'
```

Do not add publication credentials to swarm and do not treat a workflow dispatch in swarm as release proof.

## Release sequence

```text
fragment intake and changelog preparation in shipper-swarm
→ exact merged-main candidate proof
→ freeze swarm SHA and tree
→ non-fast-forward promotion into shipper
→ prove promotion tree identity
→ exact release-authority rehearsal and binary matrix
→ authorize and push tag from shipper
→ monitor/resume the topological publish train
→ verify crates.io and GitHub Release
→ backfill final shipper history into shipper-swarm
```

If swarm main advances after the freeze, reopen the candidate and repeat its proof. Public changes after promotion require separate review and qualification.

## 1. Open the release record

Start at the clean repository root. Keep the working checklist and proof
outside the checkout. In particular,
`docs/release/0.5.0-preparation.md` is an existing control record. Preserve
it when starting or refreshing a candidate.

```bash
set -euo pipefail
RECORD_DIR=$(mktemp -d)
python3 - "$RECORD_DIR" <<'PY'
from pathlib import Path
import sys
if Path.cwd().resolve() in Path(sys.argv[1]).resolve().parents:
    raise SystemExit("Set TMPDIR outside the repository and retry")
PY
cp docs/release/release-preparation-checklist.md "$RECORD_DIR/checklist.md"
printf 'Working checklist: %s/checklist.md\n' "$RECORD_DIR"
```

Use a temporary directory outside the repository. Copy the completed
checklist and sanitized evidence to durable, access-controlled storage
before the runner exits. Record the version, owner and status immediately.
Record a merged identity only after reading it from the corresponding
repository. Never put a credential or raw private transcript in a public
issue.

Before release preparation begins:

- drain or explicitly disposition the swarm PR queue;
- identify blocking issues and carry-over;
- confirm the selected version matches the compatibility change;
- pause unrelated release-document edits;
- confirm no tag or publication has already occurred.

For the 0.5 line, [the readiness record](release/0.5.0-readiness.md) retains earlier candidate, promotion, semver, and binary evidence. Those records remain useful historical evidence, but a later swarm commit requires a fresh exact candidate and promotion before publication.

## 2. Prepare the changelog with Changie

Changie is local authoring support, not a CI gate. Fragment creation and dry-render validation occur at commit time; release batching and merge are deliberate maintainer actions.

Install and verify the pinned tool:

```bash
changie --version
# must report v1.25.1
cargo precommit install
cargo precommit status
```

### Historical boundary

`CHANGELOG.md` through 0.5.0 predates Changie. The complete historical body is retained verbatim in `.changes/0.5.0.md`, while `.changes/header.tpl.md` owns the title and `[Unreleased]` boundary.

Always prove the baseline before changing release files:

```bash
cargo changelog-roundtrip
```

Never run `changie batch 0.5.0`. The 0.5.0 release section is the opaque pre-Changie baseline and must not be regenerated or reinterpreted.

A synthetic configuration proof may use a deliberately impossible version without writing files:

```bash
changie batch 9999.0.0-baseline-proof \
  --dry-run \
  --allow-no-changes=true
```

### Releases after 0.5.0

Review every unreleased fragment before batching. Then:

```bash
: "${VERSION:?set VERSION to the next release after 0.5.0}"
cargo changelog-roundtrip
changie batch "$VERSION"
# Deliberately curate .changes/$VERSION.md.
changie merge
cargo changelog-roundtrip
```

The generated version file is an editorial starting point. Reorder and edit it to communicate the release accurately, but do not rewrite retained historical files. Confirm that remaining unreleased fragments are intentional next-release work.

## 3. Prove the swarm candidate

Run from a clean checkout of `shipper-swarm/main` after every intended release change is merged:

```bash
set -euo pipefail
test -z "$(git status --short)"
git rev-parse HEAD
git rev-parse HEAD^{tree}

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo nextest run --workspace --all-targets --all-features --locked --profile ci
cargo test --workspace --doc --locked
cargo test -p xtask --all-targets --locked

# Generate the advisory summary first so it cannot overwrite the blocking reports.
cargo xtask policy-report
cargo xtask package-surface
cargo xtask check-lint-policy
cargo xtask no-panic check --mode blocking
cargo xtask check-file-policy --mode blocking-allowlist
cargo xtask check-generated --mode blocking-allowlist
cargo xtask check-executable-files --mode blocking-allowlist
cargo xtask check-dependency-surfaces --mode blocking-allowlist
cargo xtask check-workflow-surfaces --mode blocking-allowlist
cargo xtask check-process-policy --mode blocking-allowlist
cargo xtask check-network-policy --mode blocking-allowlist
cargo xtask check-doc-contracts --mode advisory

PACKAGE_TARGET_DIR=$(mktemp -d)
trap 'rm -rf "$PACKAGE_TARGET_DIR"' EXIT
CARGO_TARGET_DIR="$PACKAGE_TARGET_DIR" CARGO_BUILD_BUILD_DIR="$PACKAGE_TARGET_DIR" \
  cargo package --workspace --locked --exclude xtask

cargo changelog-roundtrip
git diff --check
```

The isolated package gate is the complete 13-crate archive proof. It makes Cargo verify each generated `.crate` archive with intra-workspace path dependencies resolved through the archives produced by the same command, while avoiding stale temporary-registry state from a prior commit.

### Check Cargo's publish dry runs

Keep the isolated archive proof above. To check the whole release together
with Cargo 1.95, run this from the clean workspace root. Use a new path for
each check. Cargo can reuse a cached sibling at the same version even if you
delete the old target directory. A separate `build.build-dir` can also
control where Cargo creates its temporary registry, so set both paths.

```bash
(
  check_dir=$(mktemp -d) || exit 1
  trap 'rm -rf -- "$check_dir"' EXIT
  CARGO_TARGET_DIR="$check_dir" CARGO_BUILD_BUILD_DIR="$check_dir" \
    cargo publish --workspace --dry-run --locked --registry crates-io
)
```

Cargo can verify dependent crates against the other packages selected in
the same invocation, even before those versions appear on crates.io. Check
for exit zero and all 13 expected packages at the candidate version. Cargo
can print `Uploading` followed by `aborting upload due to dry run`. The
`--dry-run` flag prevents uploads. The check still uses the registry index
and cannot establish permission to publish.

If this workspace check fails, investigate the first error. Check registry
access, package selection and dependency versions. Keep the failure separate
from any successful archive check. The later [Shipper preflight](preflight.md#4-dry-run-verification)
still needs its own report for the approved plan.

Check these five crates individually. They have no build or runtime
dependencies on other Shipper crates. The loop stops at the first failure.

```bash
(
  for crate in \
    shipper-cargo-failure \
    shipper-duration \
    shipper-encrypt \
    shipper-output-sanitizer \
    shipper-sparse-index
  do
    cargo publish --dry-run --locked --registry crates-io -p "$crate" || exit 1
  done
)
```

`shipper-webhook` and `shipper-retry` left this set when their configuration
values moved to `shipper-types` (#261); both now publish after `shipper-types`
and are covered by the dependent train.

When run alone with `-p`, a dependent crate needs its packaged dependencies
to resolve from the registry. For example, checking `shipper-types` alone
can fail if crates.io lacks the required `shipper-duration` version. Confirm
the exact missing version and its place in the workspace plan before
attributing a single-package failure to release order. Investigate any
workspace failure separately.

### Check the merged commit

Swarm runs integration on the merge queue. Landing does not start a
second Rust build. For fresh proof of the **exact merged candidate**,
dispatch the Rust workflow on `main` and verify that the run SHA is the
recorded candidate.

```bash
gh workflow run em-ci-routed-rust.yml --repo EffortlessMetrics/shipper-swarm --ref main
```

Record the run ID and attempt. Require both `Shipper Rust Small (GitHub-hosted)`
and the following normalized check to finish with `success` in that same
attempt on the exact candidate SHA. Verify that GitHub Actions app 15368
reported the check. A missing, skipped, cancelled or failed job blocks
qualification.

```text
Shipper Rust Small Result
```

Do not substitute a PR merge ref, an earlier branch head, a queued job,
or a route-specific implementation job. Review output must show that no
substantive thread remains unresolved. The manual check can establish
candidate evidence only. The [admission and queue procedure](ci/test-evidence-lanes.md#enter-and-verify-the-queue)
governs integration.

### Install-facade smoke

```bash
rm -rf target/install-smoke
cargo install --path crates/shipper --locked --root target/install-smoke

target/install-smoke/bin/shipper --version
target/install-smoke/bin/shipper doctor --help
target/install-smoke/bin/shipper plan --help
target/install-smoke/bin/shipper publish --help
target/install-smoke/bin/shipper resume --help
```

Use `shipper.exe` on Windows.

### Compatibility and product evidence

The release record must identify current evidence for:

- no-upload replay of a published 0.4 terminal plaintext journal and
  initial/repeat mock-registry resume of a separate tagged-writer interruption;
- tagged-writer encrypted v1 state/receipt inspection via durable status and
  refusal of wrong passphrases or tampering (not encrypted resume);
- encrypted execution refusal with no evidence writes or registry operations,
  plus ordinary plaintext execution as a control;
- rebuilding current state from events for every claimed field;
- sequential/parallel scheduler conformance;
- interruption and artifact handoff;
- ambiguous-outcome reconciliation;
- registry destination, redirect, resolved-address, and credential-authority policy;
- webhook and authorization non-disclosure;
- package surface and semver compatibility across all 13 publishable crates;
- release binary targets on matching operating systems.

An earlier proof may be reused only when the checklist records both SHAs, the complete diff boundary, and why that diff cannot affect the claim. The exact-head Rust gate and release-authority rehearsal are always rerun.

### Check Rust API changes

For the 0.5 candidate, use [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks)
from the workspace root to compare all 13 publishable crates with their
published 0.4.0 versions. Keep the tool version, output and exit status of
each comparison in the external release record.

```bash
cargo semver-checks --version
cargo semver-checks check-release --workspace --exclude xtask \
  --baseline-version 0.4.0
```

**Read the counts for each crate.** Cargo treats 0.4 to 0.5 as a breaking
release. For example, cargo-semver-checks 0.52.0 can exit 0 with `0 checks`
on every crate. Record that the rules were skipped.

Run this second comparison separately to find changes that could break
downstream Rust code. `--release-type minor` changes the compatibility
assumption for this check only. It leaves the release version unchanged.

```bash
cargo semver-checks check-release --workspace --exclude xtask \
  --baseline-version 0.4.0 --release-type minor
```

This comparison can exit nonzero for an intentional change. For example,
existing `RegistryConfig` literals that list every field need `allow_private`.
Confirm that all 13 crates built and ran checks. Stop before freezing if a
result is missing, a build failed or a change remains unexplained.

Compare findings with the [migration notes](release/0.5.0-migration.md#rust-source-compatibility)
and compile affected consumers. The checker can report a moved type such as
`shipper_retry::RetryStrategyConfig` as missing even though the re-export
still works. It can also miss the changed return type of `shipper_cli::run()`.

## 4. Freeze the candidate

After the gate passes on merged swarm main:

```bash
set -euo pipefail
: "${SWARM_SHA:?}" "${SWARM_TREE:?}"
git fetch origin --prune
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$SWARM_SHA"
test "$(git rev-parse refs/remotes/origin/main)" = "$SWARM_SHA"
test "$(git rev-parse HEAD)" = "$SWARM_SHA"
test "$(git rev-parse HEAD^{tree})" = "$SWARM_TREE"
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
git show HEAD:Cargo.lock | python3 -c 'import hashlib,sys; print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())'
```

Compare the lock digest with the qualified build. In the external checklist
and [swarm #255](https://github.com/EffortlessMetrics/shipper-swarm/issues/255),
record the owner-approved SHA, tree, lock digest, package versions and graph,
review and PR dispositions, run IDs, artifact digests, limitations and proof
manifest. Announce the normal merge pause there. Keep it in effect through
reconciliation of public history. If swarm changes, supersede this record
and return to section 3.

The candidate must include:

- final changelog and release notes;
- migration and compatibility notes;
- support-tier claim updates;
- release carry-over;
- the completed local Changie baseline proof;
- exact-SHA test, policy, package, and install evidence.

## 5. Promote the candidate into `shipper`

Run from an `EffortlessMetrics/shipper` checkout. The release-authority main branch must already be an ancestor of the frozen swarm candidate. If it is not, stop and use the source-backfill procedure in [SWARM_OPERATION.md](status/SWARM_OPERATION.md) before creating another candidate.

For 0.5.0, use [public #506](https://github.com/EffortlessMetrics/shipper/issues/506).
Refresh both queues, the public protection rules and the disposition of
public draft #504. Inspect `git remote -v` and verify every fetch and push
destination. Use `origin` for `EffortlessMetrics/shipper` and `swarm` for
`EffortlessMetrics/shipper-swarm`. Set `PUBLIC_BASE` to the reviewed public
main commit. Use the full SHA and tree from the external freeze record.
Stop on changed inputs, a conflict or a failed check. Preserve
`--no-follow-tags` on every push. Otherwise a Git configuration with
`push.followTags=true` can send unrelated annotated tags alongside the
requested ref.

```bash
set -euo pipefail
: "${SWARM_SHA:?}" "${SWARM_TREE:?}" "${PUBLIC_BASE:?}"
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
git fetch origin --prune
git fetch swarm --prune --no-tags
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$PUBLIC_BASE"
test "$(git ls-remote --exit-code swarm refs/heads/main | cut -f1)" = "$SWARM_SHA"
test "$(git rev-parse refs/remotes/origin/main)" = "$PUBLIC_BASE"
test "$(git rev-parse refs/remotes/swarm/main)" = "$SWARM_SHA"
test "$(git rev-parse "$SWARM_SHA^{tree}")" = "$SWARM_TREE"
git merge-base --is-ancestor "$PUBLIC_BASE" "$SWARM_SHA"

SYNC_BRANCH="sync/shipper-swarm-${SWARM_SHA:0:12}"
git switch -c "$SYNC_BRANCH" "$PUBLIC_BASE"
git merge --no-ff "$SWARM_SHA" -m "merge: sync shipper-swarm development"
test "$(git show -s --format=%P HEAD)" = "$PUBLIC_BASE $SWARM_SHA"
test "$(git rev-parse HEAD^{tree})" = "$SWARM_TREE"
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
git show -s --format='%H %T %P' HEAD
git push --no-follow-tags -u origin "refs/heads/$SYNC_BRANCH:refs/heads/$SYNC_BRANCH"
test "$(git ls-remote --exit-code origin "refs/heads/$SYNC_BRANCH" | cut -f1)" = "$(git rev-parse HEAD)"
```

Open the PR in `EffortlessMetrics/shipper`. Merge with a merge commit. Never squash or rebase a swarm promotion.

The tree-equality check is blocking. A normal promotion merge should preserve the frozen swarm tree exactly. A conflict or content edit is not routine release preparation; return the source-authority change to swarm through a reviewed backfill, rebuild the candidate, and promote again.

Retain the topic SHA (`TOPIC_SHA`), tree, ordered parents, PR, independent
review and required checks. Repeat the composition checks if either side moves.
After the merge, obtain `PROMOTION_SHA` from the merged PR and check the
actual landed commit in the public checkout before any date-only changes.

```bash
set -euo pipefail
: "${PUBLIC_BASE:?}" "${TOPIC_SHA:?}" "${PROMOTION_SHA:?}" "${SWARM_SHA:?}" "${SWARM_TREE:?}"
git fetch origin --prune
test "$(git rev-parse refs/remotes/origin/main)" = "$PROMOTION_SHA"
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$PROMOTION_SHA"
test "$(git ls-remote --exit-code swarm refs/heads/main | cut -f1)" = "$SWARM_SHA"
git show -s --format='%H %T %P' "$PROMOTION_SHA"
test "$(git show -s --format=%P "$TOPIC_SHA")" = "$PUBLIC_BASE $SWARM_SHA"
if test "$PROMOTION_SHA" != "$TOPIC_SHA"; then
  test "$(git show -s --format=%P "$PROMOTION_SHA")" = "$PUBLIC_BASE $TOPIC_SHA"
fi
test "$(git rev-parse "$TOPIC_SHA^{tree}")" = "$SWARM_TREE"
git merge-base --is-ancestor "$TOPIC_SHA" "$PROMOTION_SHA"
git merge-base --is-ancestor "$PUBLIC_BASE" "$PROMOTION_SHA"
git merge-base --is-ancestor "$SWARM_SHA" "$PROMOTION_SHA"
test "$(git rev-parse "$PROMOTION_SHA^{tree}")" = "$SWARM_TREE"
```

Record the actual SHA, tree and ordered parents. GitHub can introduce a
second merge commit. Account for that layer and verify the reviewed topic
is in the landed ancestry. A synthetic PR preview cannot serve as this
receipt.

Keep the merge pause in place through the [final history backfill](#11-backfill-release-authority-into-swarm).

## 6. Prove the release authority

After promotion is merged, operate only in `EffortlessMetrics/shipper`:

```bash
set -euo pipefail
test "$(gh repo view --json nameWithOwner -q .nameWithOwner)" = \
  "EffortlessMetrics/shipper"

git fetch origin --prune --tags
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
git switch --detach refs/remotes/origin/main
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$(git rev-parse HEAD)"
test "$(git rev-parse HEAD)" = "$(git rev-parse refs/remotes/origin/main)"

RELEASE_SHA=$(git rev-parse HEAD)
RELEASE_TREE=$(git rev-parse HEAD^{tree})
```

At [public #478](https://github.com/EffortlessMetrics/shipper/issues/478),
reconcile the prior editorial proposal with the actual promoted tree.
Keep `## [0.5.0] - Unreleased` in development. On the public side, agree
on the intended tag date and update `CHANGELOG.md` and `.changes/0.5.0.md`
together in a separate reviewed PR. Keep the earlier history intact.
After this or any other approved public change, refresh the checkout and
record the resulting SHA and tree. Rerun the full gate on that source.
Keep the release on hold until its own qualification and explicit GO.

Record an immutable release-workflow ref and its definition SHA in the release
record. If the GitHub CLI accepts the approved commit as a workflow ref, use
`RELEASE_SHA`; otherwise use a protected release-preparation tag and record its
definition SHA before dispatching. The workflow definition, event and
approved release must resolve to the same commit. Choose a preparation tag
such as `release-preparation-0.5.0` outside the `v*.*.*` release trigger.
Keep that tag fixed through finalization. Use the exact same workflow ref
for the binary dispatch and every resume. A branch, the release tag and a
different preparation tag at the same commit are refused.

Repeat the local checks in section 3 in the release-authority checkout,
including `cargo changelog-roundtrip`. For the Rust check, replace the
swarm dispatch in section 3 with this command.

```bash
gh workflow run em-ci-routed-rust.yml --repo EffortlessMetrics/shipper --ref main
```

Apply the same provider and success checks to both jobs in one run attempt
on `RELEASE_SHA`. Stop if public main moved. A run on `SWARM_SHA` cannot
qualify the public commit.

The release workflow consumes the approved identity through the protected
`release` environment. Before tagging or dispatching `release.yml`, set
the following non-secret environment variables from the reviewed GO record.

```text
SHIPPER_APPROVED_RELEASE_VERSION
SHIPPER_APPROVED_RELEASE_SHA
SHIPPER_APPROVED_RELEASE_TREE
SHIPPER_APPROVAL_RECORD_REF
SHIPPER_APPROVAL_RECORD_SHA
SHIPPER_APPROVED_REGISTRY=crates-io
SHIPPER_APPROVED_AUTH_POSTURE=trusted_publishing|fallback_secret
SHIPPER_APPROVED_PREFLIGHT_PLAN_ID=<independently reviewed 64-character lowercase plan ID>
SHIPPER_APPROVED_PREFLIGHT_AUTHORITY=require_proven|public_owners_unverified
```

Generate `shipper plan --registry crates-io --format json` independently at the
approved source. Record its `plan_id` in the approval record and protected
`SHIPPER_APPROVED_PREFLIGHT_PLAN_ID` variable. For local validation, export
`APPROVED_PREFLIGHT_PLAN_ID` from that record. Never derive the approval from
the checkpoint under review. The ID binds package order and versions. The
separate checkout comparison also checks dependency edges.

The preflight-authority policy defaults to `require_proven`. Public owners
metadata does not prove that a supplied token can publish. If the release
owner approves `public_owners_unverified` in the same independent GO record,
the release consumer permits exactly that remaining ownership gap: every
selected crate must already exist, have an executed successful owners query
and workspace dry run, and have a detected token. New or already-published
versions, skipped checks, other unknowns, mismatched proof arrays and actual
failures remain blocked. The report retains its factual `not_proven` verdict.
Set the protected value only from that reviewed decision; a candidate report
cannot choose its own policy. See the [structured consumer contract](how-to/run-in-github-actions.md).

The tag-time identity job rejects missing values, a changed `shipper/main`, a
tag/version/SHA/tree mismatch, a changed 13-crate package graph, a missing or
wrong-date `CHANGELOG.md` section, or missing
`RELEASE_NOTES_v<version>.md`. Dispatch inputs can only confirm the protected
values. A missing approval or conflicting input stops the run before checkout.
The sanitized handoff is `target/policy/release-identity.json`. It contains no
credential material.

For a tag push, the identity gate reads the live `main` and tag refs from
`EffortlessMetrics/shipper`. It records the tag object ID in `tag_object`,
separately from the approved commit and tree. Require an annotated tag with
the expected internal name pointing directly to the approved commit. A
lightweight ref, an alias or a nested tag fails this check even when it
resolves to that commit. The publication and GitHub Release workers repeat both reads and
check the original tag object, its target commit and the approved main SHA.
Publish and resume each repeat this check immediately before invoking Shipper
in a separate step without registry credentials. Keep the release branch
and tag fixed throughout the entire train.
Pre-tag rehearsal and binary dispatches need no tag.

The release-authority workflow definition and its `xtask` validator are trusted
only when sourced from the recorded immutable `WORKFLOW_REF`/`WORKFLOW_SHA`
pair. The approved release SHA, tree, version, tag, and artifact values are
candidate data until that validator checks them; never run the validator from a
mutable branch or accept release proof whose workflow-definition identity was
not independently recorded and matched.

The release-authority coordination issues consume this contract as follows:

- `EffortlessMetrics/shipper#476` records the approved version, SHA, tree,
  approval-record identifier, registry posture, auth posture, workflow
  definition identity, preflight-authority policy, reviewed release notes,
  and binary dependency before marking rehearsal/GO readiness.
- `EffortlessMetrics/shipper#477` refuses tag/publication/resume unless those
  fields are present and the tag-time identity gate, reversible release gate,
  exact four-platform binary matrix, reviewed-note binding, and exact public
  verification all pass on the same approved source.

Those release-authority issues remain separate from swarm implementation; no
release credential or publication capability belongs in this repository.

The tag-time dependency graph is fail-closed:

```text
release-identity-gate ──> build-binaries ──> verify-binaries ──┐
                         release-proof-gate ───────────────────┼─> publish-crates-io ──> exact public verification ──> create-release
                         msrv-gate + policy-gate ──────────────┘
```

Run the reversible proof gate before tagging with `mode=binaries`. It runs
the Rust, package and policy checks on the approved source and runs again
at tag time. The binary verification gate downloads each retained artifact
and checks its source SHA/tree, target, retention metadata, checksum, and native
executable smoke receipt before publication. Each matrix job builds with
`--locked`, extracts its actual archive, verifies the approved embedded version
and primary help, and executes an offline plan for a tiny dependency-free Cargo
workspace. The plan must report the expected package and registry metadata and
confirm that no publication occurred. Publication cannot begin if the proof, MSRV/policy checks, any
binary matrix child, or binary verification is failed, skipped, unavailable,
expired, or tied to a different SHA/tree.

### Non-publishing rehearsal

Dispatch against the exact approved SHA:

```bash
set -euo pipefail
: "${VERSION:?set VERSION from the approved release record}"
: "${RELEASE_SHA:?set RELEASE_SHA from the approved release record}"
: "${RELEASE_TREE:?set RELEASE_TREE from the approved release record}"
: "${APPROVAL_RECORD_REF:?set APPROVAL_RECORD_REF from the approved release record}"
: "${APPROVAL_RECORD_SHA:?set APPROVAL_RECORD_SHA from the approved release record}"
: "${APPROVED_AUTH_POSTURE:?set APPROVED_AUTH_POSTURE from the approved release record}"
case "$APPROVED_AUTH_POSTURE" in
  trusted_publishing|fallback_secret) ;;
  *) echo "unsupported approved auth posture" >&2; exit 1 ;;
esac

: "${WORKFLOW_REF:?}" "${WORKFLOW_SHA:?}"
test "$(git rev-parse "$WORKFLOW_REF^{commit}")" = "$WORKFLOW_SHA"
test "$WORKFLOW_SHA" = "$RELEASE_SHA"

gh workflow run release.yml \
  --repo EffortlessMetrics/shipper \
  --ref "$WORKFLOW_REF" \
  -f mode=rehearse \
  -f ref="$RELEASE_SHA" \
  -f approved_sha="$RELEASE_SHA" \
  -f approved_tree="$RELEASE_TREE" \
  -f approved_version="$VERSION" \
  -f approval_record_ref="$APPROVAL_RECORD_REF" \
  -f approval_record_sha="$APPROVAL_RECORD_SHA" \
  -f approved_registry=crates-io \
  -f approved_auth_posture="$APPROVED_AUTH_POSTURE"
```

Before authentication, `cargo xtask verify-release-plan` checks all 13 planned
updates, the crates.io API and the public index. It recomputes the plan ID from
the API URL and the ordered package names and versions. The public release
checkout must have no `.shipper.toml`, including symlinks. The workflow checks
the plan and identity digests again after preflight.

On resume, preserve the downloaded checkpoint. The tagged identity must
contain exactly the approved fields, including `preflight_authority_policy`,
even for `require_proven`. Before requesting a new
publishing token, the workflow generates a separate plan in the approved
checkout. It runs `cargo xtask verify-release-preflight --current-plan <path>`
to compare the retained selection, order and dependency edges with that plan
and validate the original report and workspace transcript. Missing or
inconsistent evidence stops recovery. Do not replace a missing original
report with a fresh assessment.

After authentication, the workflow reads `shipper status --durable` and runs
a separate workspace preflight with `--preflight-only` in a new temporary
directory. Recovery requires explicit safe-resume advice. Completed versions
must still be visible. Pending and retryable versions must still be absent.
A durably acknowledged upload can continue visibility checks without a new
upload. Any other ambiguity, missing package or conflicting observation
stops the run. Preserve the checkpoint and investigate before retrying.

Keep `recovery-<run_id>.json` in each resumed checkpoint. It retains the
status, fresh report, transcript and audit journal, with digests tying them
to the predecessor and current authentication evidence. The workflow rechecks
the binding immediately before resume. Finalization verifies each assessment
against the preceding archive and reruns the preflight validator on those
bytes. A missing assessment stops automatic sign-off. Never fill it in by hand.

Retain `release-identity.json`, `plan.txt`, the authentication evidence,
`preflight.json`, `preflight_workspace_verify.txt` and the isolated
`preflight-only-*.events.jsonl` log. Require `cargo xtask verify-release-preflight`
to accept the factual verdict under the approved identity's authority policy
and confirm the executed workspace dry run and exact proof package set.
A completed report can describe a failure. Rehearsal creates no publish state or receipt.
The separate binaries run retains the reversible policy evidence.

### Binary matrix

```bash
gh workflow run release.yml \
  --repo EffortlessMetrics/shipper \
  --ref "$WORKFLOW_REF" \
  -f mode=binaries \
  -f ref="$RELEASE_SHA" \
  -f approved_sha="$RELEASE_SHA" \
  -f approved_tree="$RELEASE_TREE" \
  -f approved_version="$VERSION" \
  -f approval_record_ref="$APPROVAL_RECORD_REF" \
  -f approval_record_sha="$APPROVAL_RECORD_SHA" \
  -f approved_registry=crates-io \
  -f approved_auth_posture="$APPROVED_AUTH_POSTURE"
```

Require four matching-platform artifacts:

- Linux x86_64;
- macOS x86_64;
- macOS arm64;
- Windows x86_64.

Record the workflow runs, artifact names, checksums, source SHA/tree, and expiry
window. Each archive has a `<archive>.smoke.json` receipt binding its exact digest
and extracted executable digest to the approved source/version, unchanged
`Cargo.lock`, native target/host, actual Rust/Cargo toolchain, and successful
version, help, and offline-plan checks. The workflow's `verify-binaries` job
reopens all four archives and requires matching successful receipts; missing,
skipped, wrong-version, wrong-architecture, invalid-payload, or mismatched-digest
evidence fails the gate. Its aggregate receipt is retained for 90 days, and the
per-archive receipts accompany the eventual GitHub Release assets.

The nonpublishing regression harness uses explicit synthetic protocol fixtures
to exercise refusals. Those fixtures do not qualify Shipper on any native target:
all four actual archived Shipper binaries must pass on their matching operating
systems for the exact approved release candidate. Publication remains blocked
until every exact-source build and verification succeeds.
Rehearsal and binary-only modes cannot publish crates or create a GitHub
Release. Do not tag if artifacts will expire before publication or if a target
used the wrong operating-system runner.

### Approve the retained archives

From a clean checkout of the approved release-authority commit, use GitHub
CLI with Actions read access. Set `BINARY_RUN_ID` and `BINARY_ATTEMPT` from
the completed public `mode=binaries` run. Use a new private directory outside
the checkout for `EVIDENCE_DIR`. Read the identity fields and preflight-authority
policy from the independent release record. Do not derive approval from the run under review.

```bash
set -eu
export APPROVED_SHA="$RELEASE_SHA" APPROVED_TREE="$RELEASE_TREE"
export APPROVED_VERSION="$VERSION" APPROVED_REGISTRY=crates-io
export APPROVAL_RECORD_REF APPROVAL_RECORD_SHA APPROVED_AUTH_POSTURE
export APPROVED_PREFLIGHT_PLAN_ID="${APPROVED_PREFLIGHT_PLAN_ID:?set from the independent GO record}"
export APPROVED_PREFLIGHT_AUTHORITY="${APPROVED_PREFLIGHT_AUTHORITY:?set from the independent GO record}"
manifest="${EVIDENCE_DIR:?}/reviewed-binaries.json"
test ! -e "$manifest"
python -IB scripts/release/reviewed_binaries.py inspect \
  --run-id "$BINARY_RUN_ID" --attempt "$BINARY_ATTEMPT" > "$manifest"
```

A successful inspection prints the proposed `RUN_ID:ATTEMPT:sha256:HEX` on
stderr. Keep the exact JSON bytes. Verify the hash independently, review the
six Actions ZIPs, upload jobs, expiry times, native receipts and all 16 file
hashes. Record the decision alongside the other pre-tag evidence. Only after
review may a release owner bind that value to `SHIPPER_APPROVED_BINARY_SET`
in the protected release environment. Leave the original identity fields
unchanged. Stop on a rerun, missing evidence, expired archives, changed source
or changed approval. A replacement requires a fresh dispatch and review.

The tag workflow repeats native builds as a separate check. Before publication
it retrieves the approved dispatch, recomputes the manifest and stages only
the reviewed bytes in `reviewed-release-binaries`. The release job downloads
that exact artifact ID and checks the manifest and all files again. Even a
rebuild from the same commit can change archive timestamps. Never substitute a
rebuild when completing a release after recovery.

### Authentication posture

Review the release auth evidence. It must identify observed OIDC context, token minting, fallback configuration/use, and selected auth source without retaining token values. Trusted Publishing may remain advisory when the fallback-token path is the proved release posture; the checklist must state which path is actually authorized.

## 7. Authorize the tag

Tag only when every blocking checklist item passes and the approved release-authority SHA is still current.

Only the public release owner can perform this step after explicit GO.
Load the approved version, commit, tree and intended `TAG_DATE` (YYYY-MM-DD)
from that decision. Verify the fetch and push remotes again. If the actual
annotation date differs, stop and reopen the identity handoff. Never move
an existing release tag.

```bash
set -euo pipefail
: "${VERSION:?}" "${RELEASE_SHA:?}" "${RELEASE_TREE:?}" "${TAG_DATE:?}"
test "$(gh repo view --json nameWithOwner -q .nameWithOwner)" = "EffortlessMetrics/shipper"
git fetch origin --prune --tags
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
test "$(git rev-parse HEAD)" = "$RELEASE_SHA"
test "$(git rev-parse HEAD^{tree})" = "$RELEASE_TREE"
test "$(git rev-parse refs/remotes/origin/main)" = "$RELEASE_SHA"
WORKSPACE_VERSION=$(cargo metadata --locked --no-deps --format-version 1 \
  | jq -r '.packages[] | select(.name == "shipper") | .version')
test "$WORKSPACE_VERSION" = "$VERSION"
grep -Fx "## [$VERSION] - $TAG_DATE" CHANGELOG.md
TAG_REF="refs/tags/v$VERSION"
existing=$(git ls-remote --refs origin "$TAG_REF")
test -z "$existing"
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$RELEASE_SHA"

git tag -a "v$VERSION" "$RELEASE_SHA" -m "shipper $VERSION"
TAG_OBJECT=$(git rev-parse "$TAG_REF")
test "$(git for-each-ref --format='%(objectname) %(*objectname) %(creatordate:short)' "$TAG_REF")" = "$TAG_OBJECT $RELEASE_SHA $TAG_DATE"
git push --no-follow-tags origin "$TAG_OBJECT:$TAG_REF"
test "$(git ls-remote --refs origin "$TAG_REF" | cut -f1)" = "$TAG_OBJECT"
```

The tag push starts the irreversible release workflow only in `EffortlessMetrics/shipper`.

Record the tag name, annotated object ID, direct target commit, date
and workflow run immediately. The object ID must match `TAG_OBJECT` and
the direct target must match `RELEASE_SHA`. Stop on any mismatch.

## 8. Monitor the publish train

The generated Shipper plan is authoritative for package order. The current public surface is:

- `shipper-cargo-failure`
- `shipper-duration`
- `shipper-encrypt`
- `shipper-output-sanitizer`
- `shipper-sparse-index`
- `shipper-types`
- `shipper-registry`
- `shipper-retry`
- `shipper-webhook`
- `shipper-config`
- `shipper-core`
- `shipper-cli`
- `shipper`

Before the first upload, confirm the plan contains exactly the intended versions and a topological order. During the train, treat `events.jsonl` as truth, `state.json` as its projection, and `receipt.json` as a summary.

After each package:

- confirm the durable event exists;
- confirm state projection agrees;
- confirm registry visibility before a dependent package runs;
- confirm the latest `.shipper` artifact can be used for resume;
- confirm logs and artifacts remain sanitized.

### Stop conditions

Stop rather than retry when any of these appears:

- `StillUnknown` reconciliation;
- event/state/receipt drift;
- missing or malformed state artifact;
- tag, version, repository, branch, or SHA mismatch;
- unexpected crate, version, owner, or package count;
- registry trust or credential-authority violation;
- cross-origin authorization forwarding;
- binary or checksum mismatch;
- an approved SHA superseded by a later commit.

Cargo output is a hint. Registry truth is the safety boundary. Never blind-retry an ambiguous publish.

## 9. Resume an interrupted train

Use the release record's approved version and SHA. Identify the original publish
run, or the most recent interrupted resume run, that uploaded the last valid
`shipper-state-final` artifact. Every publish and resume run uses this same name
within its own run. Follow [checkpoint approval](release/release-preparation-checklist.md#approve-the-immediate-recovery-checkpoint)
before dispatch. Record the immediate producer's run, attempt, artifact ID and
archive digest independently. Include the reviewed cumulative per-crate
attempt limit in `SHIPPER_APPROVED_RESUME_PREDECESSOR` in the protected
release environment. An interrupted first attempt can reuse the original
ceiling of 12 if it still covers the remaining work. After a controlled stop
at 12 attempts, a ceiling of 13 permits that crate one more attempt. Raising
the ceiling requires review of the entire train because it applies to every crate.
Use the approved run ID in a new dispatch. An older artifact can share the
same plan ID even when it lacks the most recent retry.

```bash
set -euo pipefail
: "${VERSION:?}" "${RELEASE_SHA:?}" "${RELEASE_TREE:?}"
: "${WORKFLOW_REF:?}" "${WORKFLOW_SHA:?}" "${PREDECESSOR_RUN_ID:?}"
: "${APPROVAL_RECORD_REF:?}" "${APPROVAL_RECORD_SHA:?}" "${APPROVED_AUTH_POSTURE:?}"

git fetch origin --prune --tags
test "$(git rev-parse refs/remotes/origin/main)" = "$RELEASE_SHA"
test "$(git rev-list -n 1 "v$VERSION")" = "$RELEASE_SHA"
test -n "$RELEASE_TREE"
test "$(git rev-parse "$WORKFLOW_REF^{commit}")" = "$WORKFLOW_SHA"
test "$WORKFLOW_SHA" = "$RELEASE_SHA"

gh workflow run release.yml \
  --repo EffortlessMetrics/shipper \
  --ref "$WORKFLOW_REF" \
  -f mode=resume \
  -f ref="$RELEASE_SHA" \
  -f artifact_run_id="$PREDECESSOR_RUN_ID" \
  -f approved_sha="$RELEASE_SHA" \
  -f approved_tree="$RELEASE_TREE" \
  -f approved_version="$VERSION" \
  -f approval_record_ref="$APPROVAL_RECORD_REF" \
  -f approval_record_sha="$APPROVAL_RECORD_SHA" \
  -f approved_registry=crates-io \
  -f approved_auth_posture="$APPROVED_AUTH_POSTURE"
```

The source artifact must contain seven nonempty regular files. Retain
`state.json`, `events.jsonl`, `auth-evidence.json`, `release-identity.json`,
`plan.txt`, `preflight.json` and `preflight_workspace_verify.txt`. Symlinks
do not qualify. A terminal receipt can be
absent after interruption. The resume job checks the original auth receipt
against the producing job, run and attempt. It also validates source
SHA/tree, version, tag, registry, approval record, and approved auth posture
before minting a fresh token. Resume derives the tag name from the approved
version, checks the live refs again, and compares the fetched tag object and
date with the retained identity and dated changelog. A missing `tag_object`,
changed annotation, moved ref or failed read stops recovery. Preserve the
original checkpoint and return to the release owner. Record both the source artifact run
and the resume run. Before resuming, inspect events and state; after resuming,
verify already-published packages were skipped and no duplicate upload occurred.

Selection is restricted to exactly one nonexpired `shipper-state-final` in the
requested run; the download consumes its immutable artifact ID. Missing, expired,
ambiguous, or mismatched evidence stops the job without falling back to another
run. The job summary records the selected predecessor run and artifact ID. A
`shipper-state-preflight` artifact is not a resume input. If another interruption
occurs, record and approve the new checkpoint before a new dispatch. Never
reuse the original publication artifact or rename a download manually.
Both fresh publication and resume refuse reruns. The resume job checks
every page of the repository checkpoint
listing for a newer or simultaneous artifact on this source. It never chooses
a replacement. Publication and recovery share one concurrency group. Let each
run finish and reconcile its evidence before dispatching the next attempt.
The workflow attempts to preserve partial evidence once it invokes Shipper.
A missing or incomplete upload requires a release-owner investigation.

Do not create a new tag or start a fresh publish workflow to recover an interrupted train.

## 10. Verify and close the release

Use this path after a normal publication **and** after a successful resume.
The resume job ends at checkpoint upload. Its exit code alone cannot establish
that the package train, public installation or GitHub Release is complete.

Only the release operator in `EffortlessMetrics/shipper` may take the write
steps below, after [#476's explicit GO](https://github.com/EffortlessMetrics/shipper/issues/476)
for this exact source and [#477's publication decision](https://github.com/EffortlessMetrics/shipper/issues/477).
Wait for the producing workflow to finish. Keep other operators and workflows
quiescent. Never start another publication or create a tag to retry finalization.

### Select the completed checkpoint

Use a clean Linux checkout of the approved public commit, Python 3.11 or
newer, GitHub CLI with Actions read access and visibility into drafts, curl,
jq and Rust. Keep the [approved source, policy and binary values](#approve-the-retained-archives)
from the independent handoff. Use the **annotated tag object ID** recorded
at tag push as `RELEASE_TAG_OID`. It differs from the commit ID. Keep the
recorded `WORKFLOW_REF` and `WORKFLOW_SHA` from the binary and resume
dispatches. The preparation tag must still resolve to the approved commit.

Create `$EVIDENCE_DIR/checkpoints.txt` outside the checkout from the reviewed
publication and resume summaries. Include every accepted `shipper-state-final`
in chronological order, one `RUN_ID:1:ARTIFACT_ID:sha256:HEX` per line.
Omit the resume retry limit. Check each predecessor against the recovery
record and confirm that the final invocation completed the full plan. A
failed downstream install or release job can leave a successful train.

### Verify without writing to either service

Run this Bash block from the checkout root before each decision. Use a new
evidence directory for every pass so a failed check cannot reuse an old report.

```bash
set -euo pipefail
umask 077
export APPROVED_BINARY_SET="${SHIPPER_APPROVED_BINARY_SET:?}"
export WORKFLOW_REF WORKFLOW_SHA
pass="$(mktemp -d "${EVIDENCE_DIR:?}/finalization.XXXXXXXX")"
args=()
while IFS= read -r key || [[ -n "$key" ]]; do
  args+=(--checkpoint "$key")
done < "$EVIDENCE_DIR/checkpoints.txt"
rc=0
python3 -IB scripts/release/verify_finalization.py \
  --tag-oid "${RELEASE_TAG_OID:?}" --output "$pass/result" "${args[@]}" || rc=$?
report="$pass/result/finalization.json"
[[ "$rc" == 0 || "$rc" == 2 ]] && [[ -s "$report" ]] || exit 1
jq -e '{operation_id, identity, workflow, tag_oid, checkpoints, release}' "$report"
sha256sum "$report"
```

Exit 1 or a missing report means **stop**. Investigate changed refs, missing
or expired evidence, conflicting assets, or unavailable services. Exit 2
with a report identifies a missing operation. Exit 0 requires a published
release and a fresh public download of every reviewed file.

The verifier rechecks the producer, checkpoint digests, identity, token
minting and fallback use, journal prefix and cumulative attempts. It runs
the approved preflight validator and `shipper status --durable` against the
retained files. It derives the ordered packages and dependency edges again
from the approved checkout and compares them with the retained plan. It
checks all 13 unyanked sparse-index entries, resolves their exact versions
together, compares the checksums and installs the locked facade into a fresh
root. It checks the versions and checksums again after the install and asset
downloads. It records the version and hashes of the binary and six help outputs.
Confirm the owners and registry posture against the approved record separately.

### Complete only the missing operation

Inspect the new report and the release listing before acting. Compare the
notes and source against the approval. Independently record the exact
`REVIEWED_REPORT_SHA256` and `REVIEWED_OPERATION` from that review. Confirm
the protected approval is still current. Run the following Bash block in
the same shell. The read-only recheck must exit 0 with the same report,
source, producer attempts, checkpoint bytes, unyanked versions, unexpired
approved files, release ID, draft visibility and assets. An upload to a
published release is public immediately. Stop if the visibility changes
during review. Never replace a conflicting file. After each operation,
including a partial upload or a lost response, return to the read-only check
above. These reads cannot prevent a concurrent change. Keep other operators
and workflows quiescent until the new report is complete.

```bash
set -euo pipefail
repo=EffortlessMetrics/shipper
tag="v${APPROVED_VERSION:?}"
notes="RELEASE_NOTES_${tag}.md"
report="${pass:?}/result/finalization.json"
op="$(jq -er '.release.operation' "$report")"
[[ "$op" == "${REVIEWED_OPERATION:?}" ]]
python3 -IB scripts/release/verify_finalization.py \
  --tag-oid "${RELEASE_TAG_OID:?}" --output "$pass/result" "${args[@]}" \
  --recheck "${REVIEWED_REPORT_SHA256:?}" --operation "$op"
[[ "$(sha256sum "$report" | cut -d' ' -f1)" == "$REVIEWED_REPORT_SHA256" ]]
[[ "$(jq -er '.notes_sha256' "$report")" == "$(sha256sum "$notes" | cut -d' ' -f1)" ]]
case "$op" in
  create_draft)
    gh release create "$tag" --repo "$repo" --verify-tag --draft \
      --target "$APPROVED_SHA" --title "Shipper $tag" --notes-file "$notes"
    ;;
  upload_missing)
    jq -er '.release.missing[]' "$report" > "$pass/missing"
    files=()
    while IFS= read -r name; do
      [[ "$name" == shipper-* && "$name" != */* ]]
      file="$pass/result/assets/$name"
      sha="$(jq -er --arg name "$name" '.reviewed_assets[$name]' "$report")"
      [[ "$sha" == "$(sha256sum "$file" | cut -d' ' -f1)" ]]
      files+=("$file")
    done < "$pass/missing"
    gh release upload "$tag" --repo "$repo" "${files[@]}"
    ;;
  publish_draft)
    id="$(jq -er '.release.release_id' "$report")"
    [[ "$id" =~ ^[1-9][0-9]*$ ]]
    gh api --method PATCH "repos/$repo/releases/$id" -F draft=false
    ;;
  complete)
    printf 'Retain %s for the release record.\n' "$report"
    ;;
  *) exit 1 ;;
esac
```

If the push job attached `shipper-release-state.tar.gz`, the verifier also
compares its members with the final checkpoint. Keep raw recovery files
private during manual completion. Do not upload the checkpoint, its manifest
or additional diagnostics as release assets.

Retain the complete chain, plan, preflight, events, state, receipt,
reconciliation, sanitized auth evidence and policy, package and semver reports.
Keep each operation ID, provider artifact IDs and digests, approved manifest,
public file hashes and final install results with the release record. Report
only sanitized evidence in #477. After a final `complete` readback, hand
factual documentation updates and history backfill to #479.

## 11. Backfill release authority into swarm

Normal swarm development may resume only after the release-authority merge and any final release-only commits are present in `shipper-swarm` history.

At [public #479](https://github.com/EffortlessMetrics/shipper/issues/479),
include the reviewed public corrections and verified release facts. Check
both remotes and the current rules first. Use a fast-forward only when
swarm is still frozen and protection permits it. If a PR is required,
follow the [reviewed source-backfill path](status/SWARM_OPERATION.md#source-backfill-exception).
That procedure uses a swarm checkout with `origin` pointing to swarm and
`public` pointing to the public repository. Preserve both histories and
verify the merge settings before reopening development.

```bash
# From the public checkout, after approval for the backfill
set -euo pipefail
: "${SWARM_SHA:?}" "${FINAL_SOURCE_SHA:?}"

git fetch origin --prune --tags
git fetch swarm --prune --no-tags

test "$(git rev-parse refs/remotes/origin/main)" = "$FINAL_SOURCE_SHA"
test "$(git rev-parse refs/remotes/swarm/main)" = "$SWARM_SHA"
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$FINAL_SOURCE_SHA"
test "$(git ls-remote --exit-code swarm refs/heads/main | cut -f1)" = "$SWARM_SHA"
git merge-base --is-ancestor "$SWARM_SHA" "$FINAL_SOURCE_SHA"
git push --no-follow-tags swarm "$FINAL_SOURCE_SHA:refs/heads/main"
git fetch swarm --prune --no-tags
test "$(git ls-remote --exit-code swarm refs/heads/main | cut -f1)" = "$FINAL_SOURCE_SHA"
test "$(git rev-parse refs/remotes/swarm/main)" = "$FINAL_SOURCE_SHA"
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$FINAL_SOURCE_SHA"
```

Do not force push. If swarm advanced after freeze, use the source-backfill merge procedure in [SWARM_OPERATION.md](status/SWARM_OPERATION.md) instead of overwriting development commits.

Finally verify the ancestry count described in the operation policy and reopen normal swarm merges.

## Release no-go summary

Do not tag or publish when:

- the candidate is not merged swarm main;
- exact-head required proof is incomplete or belongs to another SHA;
- `cargo changelog-roundtrip` fails;
- 0.5.0 was rebatch-generated or history changed unintentionally;
- a substantive review or policy finding remains unresolved;
- promotion tree differs from the frozen swarm tree;
- rehearsal, binaries, interruption/resume, auth, or package evidence is failed or unavailable;
- release workflow is being invoked from swarm;
- credentials have moved into swarm or are exposed to untrusted code;
- the workspace version and tag name disagree, the annotated object changed
  or the tag does not directly target the approved commit,
- publication state is ambiguous and registry truth has not reconciled it.

The correct result of an incomplete checklist is **no release**, not an inferred pass.
