# Release preparation checklist

Copy this template to an [external working record](../release-runbook.md#1-open-the-release-record) for each candidate. Keep completed receipts outside the frozen tree. Fill every identity and evidence field with an exact value or mark it `BLOCKED`, `NOT RUN`, `NOT APPLICABLE`, or `SUPERSEDED` with a reason. Do not use `pending`, an in-progress job, an earlier head, or an uncited local recollection as proof.

This checklist coordinates two authorities:

- `EffortlessMetrics/shipper-swarm` prepares and freezes the source candidate.
- `EffortlessMetrics/shipper` rehearses, tags, publishes, and retains release-authority evidence.

Shell examples use Bash with `pipefail`. On Windows, run the equivalent PowerShell commands and record the same identities and results.

## Candidate identity

| Field | Value |
| --- | --- |
| Release version | `TBD` |
| Candidate owner | `TBD` |
| Preparation started | `TBD` |
| Swarm candidate PR or freeze record | `TBD` |
| Swarm candidate SHA | `TBD` |
| Swarm candidate tree | `TBD` |
| SHA-256 of frozen `Cargo.lock` | `TBD` |
| Package graph, versions and evidence manifest | `TBD` |
| Queue dispositions and merge pause announcement | `TBD` |
| Required swarm routed-Rust run | `TBD` |
| Swarm full/equivalent candidate proof | `TBD` |
| Promotion PR in `EffortlessMetrics/shipper` | `TBD` |
| Public base, topic head, topic tree and ordered parents | `TBD` |
| Promotion merge SHA | `TBD` |
| Actual landed ordered parents and ancestry checks | `TBD` |
| Promotion merge tree | `TBD` |
| Release-authority approved SHA | `TBD` |
| Release-authority approved tree | `TBD` |
| Approval record reference | `TBD` |
| Approval record identifier | `TBD` |
| Approved registry posture | `crates-io` |
| Approved auth posture | `TBD` |
| Approved preflight-authority policy | `require_proven` unless explicitly reviewed otherwise |
| Reviewed release notes | `RELEASE_NOTES_v<version>.md` |
| Release rehearsal run | `TBD` |
| Release workflow ref | `TBD` |
| Release workflow definition SHA | `TBD` |
| Binary matrix run | `TBD` |
| Interruption/resume proof | `TBD` |
| Tag | `TBD` |
| Annotated tag object | `TBD` |
| Direct tag target commit | `TBD` |
| Publish workflow run | `TBD` |
| Final `.shipper` artifact | `TBD` |
| GitHub Release | `TBD` |
| Post-release swarm backfill SHA | `TBD` |

## Evidence status vocabulary

Use only:

- `PASS` — completed successfully on the recorded exact identity.
- `BLOCKED` — cannot proceed; record the blocker and owner.
- `NOT RUN` — not yet executed and therefore unavailable as evidence.
- `NOT APPLICABLE` — deliberately outside this release; record why.
- `SUPERSEDED` — once valid for an earlier candidate, but not the current identity.

## A. Scope and freeze prerequisites

- [ ] The intended release version is selected deliberately and matches the public compatibility change.
- [ ] The workspace version is identical across the publishable train.
- [ ] The target release section exists in `CHANGELOG.md` and does not remain only under `[Unreleased]`.
- [ ] Every open swarm PR is merged, closed, or listed below as an explicit release exception.
- [ ] Every blocking issue is closed or listed below with a bounded release disposition.
- [ ] `shipper-swarm/main` is green after the last merged change.
- [ ] No normal swarm development PR will merge after the candidate SHA is frozen.
- [ ] The release workflow remains inert in `shipper-swarm`; no publish, tag, signing, or release credential has moved into swarm.

### Explicit exceptions

| Item | Disposition | Why release may proceed | Owner |
| --- | --- | --- | --- |
| `None` |  |  |  |

## B. Changie and changelog preparation

Changie is a maintainer-local authoring and rendering tool. It is not a GitHub Actions merge gate.

- [ ] `changie --version` reports exactly `v1.25.1`.
- [ ] `cargo changelog-roundtrip` passes before any release batch is written.
- [ ] Every `.changes/unreleased/*.yaml` fragment has a deliberate kind, audience, importance, and concise body.
- [ ] Fragment PR references are populated where known.
- [ ] Headline, detailed, and maintenance dispositions were reviewed editorially; the generated order is not accepted blindly.

### Pre-Changie boundary release

For `0.5.0` only:

- [ ] The development heading is `## [0.5.0] - Unreleased`. The public owner assigns the intended tag date after promotion in [#478](https://github.com/EffortlessMetrics/shipper/issues/478). Update both copies together and requalify the resulting source.
- [ ] `.changes/0.5.0.md` remains the opaque, verbatim owner of the 0.5.0-through-0.1.0 history.
- [ ] `0.5.0` was **not** batched or regenerated with Changie.
- [ ] `.changes/header.tpl.md` owns the title and `[Unreleased]` boundary exactly once.

### Future releases

For releases after `0.5.0`:

```bash
: "${VERSION:?set VERSION to the next release after 0.5.0}"
cargo changelog-roundtrip
changie batch "$VERSION"
# Review and edit .changes/$VERSION.md deliberately.
changie merge
cargo changelog-roundtrip
```

- [ ] `changie batch <version>` was run once for this release.
- [ ] `.changes/<version>.md` was reviewed and curated.
- [ ] `changie merge` produced the intended tracked changelog.
- [ ] `cargo changelog-roundtrip` passes after the writing merge.
- [ ] No release section or historical text was dropped, reordered, or silently rewritten.
- [ ] Remaining unreleased fragments are intentional next-release work, or the unreleased ledger is empty.

Synthetic configuration proof, which does not select a real release version:

```bash
changie batch 9999.0.0-baseline-proof --dry-run --allow-no-changes=true
```

- [ ] The synthetic batch dry-run succeeds with the retained baseline present.

## C. Swarm candidate proof

Run from a clean checkout of the proposed swarm candidate:

```bash
set -euo pipefail
: "${SWARM_SHA:?}" "${SWARM_TREE:?}"

test -z "$(git status --short)"
test "$(git rev-parse HEAD)" = "$SWARM_SHA"
test "$(git rev-parse HEAD^{tree})" = "$SWARM_TREE"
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

- [ ] Worktree is clean before and after the gate.
- [ ] `cargo fmt` passes.
- [ ] Full-target, all-feature Clippy passes with warnings denied.
- [ ] Workspace nextest passes.
- [ ] Documentation tests pass.
- [ ] All xtask targets and fixture tests pass.
- [ ] Package-surface and policy checks pass.
- [ ] Every publishable crate packages and verifies from its own `.crate` archive in an isolated Cargo target/temporary registry.
- [ ] Advisory documentation contracts have no unowned blocking finding.
- [ ] Changie round-trip passes locally with the pinned binary.
- [ ] `git diff --check` passes.
- [ ] The required `Shipper Rust Small Result` passes on the exact candidate SHA.
- [ ] No substantive automated-review thread remains unresolved.

### Bounded crates.io publish dry-run

Keep the isolated archive proof above. For the
[workspace dry run](../release-runbook.md#check-cargos-publish-dry-runs),
Cargo 1.95 can verify the 13 packages together before their new versions
are available on crates.io. Use a fresh path for both directories on each
run to prevent reuse of cached siblings. Record the exit status and package
versions.
Investigate any workspace failure, even if the archive check passed.

```bash
(
  check_dir=$(mktemp -d) || exit 1
  trap 'rm -rf -- "$check_dir"' EXIT
  CARGO_TARGET_DIR="$check_dir" CARGO_BUILD_BUILD_DIR="$check_dir" \
    cargo publish --workspace --dry-run --locked --registry crates-io
)
```

Check the five crates with no build or runtime dependencies on other
Shipper crates individually. The loop stops at the first failure.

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
and belong to the dependent train.

- [ ] All five individual dry runs pass.
- [ ] The generated Shipper plan contains exactly 13 publishable crates in topological dependency order.
- [ ] For any additional single-package failure attributed to an unpublished sibling, the missing version matches a planned dependency. No workspace failure is dismissed on that basis.
- [ ] The isolated archive check, dry runs, release rehearsal and live publication each have their own evidence and status.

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

On Windows, use `target/install-smoke/bin/shipper.exe`.

- [ ] Facade install succeeds from the candidate tree.
- [ ] Version and primary command help smokes succeed.

### Compatibility and retained proof

- [ ] Published 0.4 terminal plaintext evidence replays without upload; a
  separate tagged-writer interruption resumes initially and repeatedly in a
  mock registry with verifiable historical timing preserved.
- [ ] Durable status reads tagged-writer encrypted v1 state/receipt fixtures
  and rejects wrong passphrases and tampering; this is not encrypted resume.
- [ ] Execution with requested encryption refuses before changing evidence
  or doing registry work; the ordinary plaintext control succeeds.
- [ ] New artifacts rebuild every field claimed by the current event vocabulary.
- [ ] Sequential/parallel scheduler conformance evidence is current.
- [ ] Registry trust, redirect, resolved-address, and credential-authority evidence is current.
- [ ] Webhook/config diagnostic non-disclosure evidence is current.
- [ ] Semver checks against the published baseline cover all publishable crates, or the candidate record documents an exact non-product diff from a previously proved SHA.
  For fresh [0.5 API comparisons](../release-runbook.md#check-rust-api-changes),
  record checks run and skipped per crate, explain each finding and include
  affected consumer test results.

Evidence may be reused only when the record names the earlier SHA, the new SHA, and the complete diff boundary, and explains why that diff cannot affect the claim. The exact-head Rust gate is never reused.

## D. Freeze the swarm candidate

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

- [ ] `SWARM_SHA` is merged `shipper-swarm/main`, not a PR merge ref or branch-only commit.
- [ ] `SWARM_TREE` is recorded above.
- [ ] The external freeze record names this SHA, tree, lock digest, exact package graph and complete proof manifest.
- [ ] The owner approved this identity, all PRs have dispositions and the normal merge pause was announced.
- [ ] The changelog, release notes, migration notes, support tiers, and carry-over are final for this candidate.
- [ ] No later swarm commit is treated as part of the release without reopening this checklist and rerunning the candidate gate.

## E. History-preserving promotion into `shipper`

Run from an `EffortlessMetrics/shipper` checkout. The source repo must already be an ancestor of the frozen swarm candidate. If it is not, stop and complete a source-backfill into swarm first.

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

- [ ] `origin` is `EffortlessMetrics/shipper` and `swarm` is `EffortlessMetrics/shipper-swarm`.
- [ ] `origin/main` is an ancestor of the frozen `swarm/main` candidate.
- [ ] The sync branch starts from current `shipper/main`.
- [ ] The candidate is merged with `--no-ff`. The topic parents are the recorded public base first and exact frozen swarm SHA second.
- [ ] The [landed checks](../release-runbook.md#5-promote-the-candidate-into-shipper) prove that the public base, reviewed topic and frozen SHA are ancestors of the actual public main commit. Its tree equals `SWARM_TREE`. Record the actual parents, including any extra GitHub merge layer.
- [ ] Promotion tree equals the frozen swarm tree before any separately reviewed release-authority-only change.
- [ ] The promotion PR is merged with a **merge commit**, never squash or rebase.
- [ ] Promotion PR number, merge SHA, and tree are recorded above.
- [ ] Normal swarm development remains paused until the release-authority merge commit is backfilled.

Any conflict, content edit, or tree mismatch reopens candidate review. Do not resolve a promotion conflict as an incidental release-operator edit.

## F. Release-authority proof

The release workflow is intentionally inert in `shipper-swarm`. Run rehearsal and binary modes only in `EffortlessMetrics/shipper` after the promotion merge is on `shipper/main`.

Confirm repository and identity:

```bash
set -euo pipefail
test "$(gh repo view --json nameWithOwner -q .nameWithOwner)" = "EffortlessMetrics/shipper"
git fetch origin --prune --tags
checkout_status=$(git status --porcelain)
test -z "$checkout_status"
git switch --detach refs/remotes/origin/main
test "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" = "$(git rev-parse HEAD)"
test "$(git rev-parse HEAD)" = "$(git rev-parse refs/remotes/origin/main)"
RELEASE_SHA=$(git rev-parse HEAD)
RELEASE_TREE=$(git rev-parse HEAD^{tree})
```

- [ ] `RELEASE_SHA` is current merged `shipper/main`.
- [ ] Any release-authority-only change after promotion is separately reviewed and recorded.
- [ ] Repeat the full section C gate on the public checkout. Use `RELEASE_SHA` and `RELEASE_TREE` in its two identity checks. Preserve `SWARM_SHA` and `SWARM_TREE` for the freeze and ancestry record.
- [ ] `cargo changelog-roundtrip` passes in the release-authority checkout.
- [ ] Release credentials were not exposed to untrusted code or copied into swarm.

Record an immutable release-workflow ref and its definition SHA in the release
record. If the GitHub CLI accepts the approved commit as a workflow ref, use
`RELEASE_SHA`; otherwise use a protected release-preparation tag and record its
definition SHA before dispatching. In both cases the workflow definition,
event commit and approved source must resolve to the same commit. A protected
preparation tag must point at that commit.

The protected `release` environment in `EffortlessMetrics/shipper` must carry
the approved identity handoff as `SHIPPER_APPROVED_RELEASE_VERSION`,
`SHIPPER_APPROVED_RELEASE_SHA`, `SHIPPER_APPROVED_RELEASE_TREE`,
`SHIPPER_APPROVAL_RECORD_REF`, `SHIPPER_APPROVAL_RECORD_SHA`,
`SHIPPER_APPROVED_REGISTRY`, and `SHIPPER_APPROVED_AUTH_POSTURE`. These are
release metadata. Each must be a single nonblank line. Manual inputs can only
confirm those values. They cannot supply a missing approval or redirect the
checkout. The gate checks the definition and event before checkout, verifies
the checked-out SHA and tree, then compares the tracked files and lockfile
with the approved Git objects before running Cargo. The identity validator
ignores inherited Git directory and index settings. It checks the version,
13-package graph and reviewed release notes. Tag runs also check the tag,
its actual date, the changelog date and current main. The reversible proof,
publication, rehearsal, resume and GitHub Release jobs independently recheck
their own checkout before using it.

- [ ] Record the `plan_id` from an independent `shipper plan --registry crates-io --format json` at the approved source. Set the protected `SHIPPER_APPROVED_PREFLIGHT_PLAN_ID` from that record and use the same value as `APPROVED_PREFLIGHT_PLAN_ID` for local verification and finalization.

Record the same approval's preflight-authority policy as
`SHIPPER_APPROVED_PREFLIGHT_AUTHORITY`. The default is `require_proven`.
The explicit `public_owners_unverified` disposition permits only the exact
existing-crate authority gap described in the
[runbook](../release-runbook.md#6-prove-the-release-authority), with actual
passed queries, dry runs and matching proof package sets. It never changes a
`not_proven` report to `proven` or accepts another unknown or failed check.

Accept the identity-gate result only when the workflow definition and `xtask`
validator came from the recorded immutable `WORKFLOW_REF`/`WORKFLOW_SHA` pair;
the approved release SHA/tree and dispatch values are candidate data until
that trusted validator checks them.

Dispatch non-publishing proof on the exact SHA:

```bash
set -euo pipefail
: "${VERSION:?}"
: "${RELEASE_SHA:?}"
: "${RELEASE_TREE:?}"
: "${APPROVAL_RECORD_REF:?}"
: "${APPROVAL_RECORD_SHA:?}"
: "${APPROVED_AUTH_POSTURE:?}"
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

- [ ] The identity gate passes on the exact approved source and retains its sanitized record.
- [ ] The binaries run passes the reversible release proof gate on the same source SHA/tree before tagging. The gate runs again at tag time.
- [ ] No workspace `.shipper.toml` is present. Before authentication, `cargo xtask verify-release-plan` confirms the crates.io API, index and approved package set. The plan and identity digests must remain unchanged through preflight.
- [ ] Rehearsal passes on `RELEASE_SHA` using the approved authentication posture. Retain the plan, `preflight.json` and `preflight_workspace_verify.txt`.
- [ ] `cargo xtask verify-release-preflight` accepts the factual verdict under the recorded preflight-authority policy for all 13 existing crates at the approved version in plan order, with executed successful owners queries, a fresh workspace dry run and matching proof package sets. A completed CLI report alone is insufficient. Check trusted-publisher registration separately for each crate.
- [ ] For a version already visible on the registry, inspect retained state and follow approved recovery. Do not start another fresh train.
- [ ] Four-target binary matrix passes on `RELEASE_SHA` using matching operating-system runners.
- [ ] Binary builds use `--locked` and the approved tracked source and `Cargo.lock` remain unchanged.
- [ ] Every actual archive is extracted and its executable passes exact-version, primary-help, and offline tiny-workspace plan checks on its matching native host.
- [ ] The offline plan reports the expected package/version/dependencies, registry metadata, and no publication.
- [ ] Each retained `<archive>.smoke.json` binds target/host, actual toolchain, source SHA/tree, approved version, lockfile digest, archive/executable digests, and all three successful checks.
- [ ] `verify-binaries` independently validates every uploaded archive's source SHA/tree, target, retention metadata, checksum, executable payload, and matching successful native receipt; missing or skipped proof fails the gate.
- [ ] Synthetic regression fixtures are not counted as native Shipper qualification; all four actual release-candidate archives have current native evidence.
- [ ] Binary checksums and artifacts are retained and unexpired through publication.
- [ ] Follow [the archive approval procedure](../release-runbook.md#approve-the-retained-archives) on the exact authority commit. Retain the verified manifest outside the checkout. Review the six artifact IDs and digests, producing jobs, expiry times and all 16 file hashes against the selected binaries dispatch.
- [ ] An authorized reviewer records the exact run ID, attempt and manifest SHA-256. The protected release environment's `SHIPPER_APPROVED_BINARY_SET` matches that decision. No rerun or unavailable evidence supersedes it.
- [ ] Interruption/upload and download/resume evidence is current for the approved SHA or an explicitly unchanged execution tree.
- [ ] Auth evidence identifies Trusted Publishing, fallback configuration/use, and selected source without exposing token material.
- [ ] Rehearsal and binary-only runs cannot publish crates or create a GitHub Release.

## G. Tag authorization

Tagging is authorized only when every preceding blocking item is `PASS` and no no-go condition is present.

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

- [ ] Workspace version equals the intended tag.
- [ ] Approved SHA is still current `shipper/main`.
- [ ] Tag does not already exist.
- [ ] Tag points exactly to `RELEASE_SHA`.
- [ ] The tag push occurs only in `EffortlessMetrics/shipper`.
- [ ] Tag-time publication is gated by the approved identity, reversible proof, all four fresh native checks and successful staging of the separately approved dispatch archives. Rebuilds cannot replace the approved files.
- [ ] The GitHub Release is bound to `RELEASE_NOTES_v<version>.md`; generated notes are not its authority.
- [ ] After the crate uploads and before GitHub Release creation, verify each
  exact `name@<version>` is available and unyanked. The workflow checks the
  crates.io API fields `version.crate`, `version.num` and `version.yanked`.
  If the request fails, the sparse index must identify the requested crate
  and contain exactly one record for that version with `yanked: false`.
  Stop on a conflicting or malformed API response. Retain the checkpoint
  and investigate before retrying any release step. Record the public
  install smoke in Section I.
- [ ] Publish workflow run ID is recorded above.

## H. Publication train monitoring

Expected publish order is the topological 13-crate train recorded in the runbook and the generated plan. Monitor the retained `.shipper` state rather than inferring progress from Cargo output alone.

After each package:

- [ ] `events.jsonl` contains the durable transition.
- [ ] `state.json` agrees with the event-derived projection.
- [ ] Registry visibility is confirmed before the next dependent package.
- [ ] Receipt and auth evidence remain sanitized.
- [ ] The uploaded `.shipper` artifact is current enough to resume the train.

Stop the train when any of these occurs:

- event/state/receipt drift;
- `StillUnknown` reconciliation;
- missing or malformed release artifact;
- cross-authority credential or redirect violation;
- tag/workspace/SHA mismatch;
- package version or ownership mismatch;
- binary or release artifact mismatch;
- an unexpected repository, branch, or workflow identity;
- a new commit after approval that has not completed the checklist.

Do not blind-retry an ambiguous publish. Reconcile registry truth first. If the workflow is interrupted, use the retained `.shipper` artifact and the release workflow's `mode=resume` path. Resume requires `state.json`, the event/receipt evidence, and the matching `.shipper/release-identity.json`; it rejects a different source/version/tree/registry/auth posture. Record both the source artifact run and the resume run.

### Approve the immediate recovery checkpoint

1. Reconcile the latest interrupted run with the registry. Review its
   `shipper-state-final` archive, journal prefix, cumulative attempts and
   source identity. Stop on newer unresolved activity, a missing archive or
   uncertain uploads. An earlier run can share the same source and plan.
2. Record the producing run ID, attempt number, immutable artifact ID and
   SHA-256 of the **archive** in the independent release record. Compare the
   archive digest with GitHub and the producer's summary. Compare the run,
   attempt, workflow event, source and job with `auth-evidence.json`. Preserve
   this record outside the restored state.
3. The release authority sets the protected `release` environment variable
   `SHIPPER_APPROVED_RESUME_PREDECESSOR` to the reviewed value in the form
   `RUN_ID:ATTEMPT:ARTIFACT_ID:sha256:64_LOWERCASE_HEX_DIGITS:MAX_ATTEMPTS`.
   Append the explicitly approved cumulative per-crate limit to the producer's
   checkpoint string. This positive integer includes previous attempts and
   applies to every package. For a retryable failure at attempt 12, a reviewed
   ceiling of 13 allows one more attempt on that crate. Never increase the
   limit automatically. Set `artifact_run_id` to that same run ID in a new
   `mode=resume` dispatch. Publication and resume share one concurrency group.
   Do not rerun a publication or resume job or queue another continuation.
4. The job checks the approved run, attempt, workflow, repository, source,
   artifact ID and digest before download. It checks the paginated repository
   listing for a newer or simultaneous checkpoint on the same source, even
   when the old approval still matches. It rejects missing, expired or
   ambiguous evidence without choosing a replacement. It enforces archive
   integrity and checks the producer receipt and remaining retry budget. Before
   requesting a fresh token, it checks the original `plan.txt`, `preflight.json`
   and `preflight_workspace_verify.txt` against the approved checkout. If
   setup fails before Shipper starts the resume, no new
   checkpoint is created. A runner loss may prevent any upload. Treat partial
   evidence as an investigation record and stop.
5. Retire the approval after use. A second interruption needs a fresh review
   and the **new** checkpoint. The listing cannot establish what happened
   after a lost, deleted or never-uploaded checkpoint. Verify that the
   restored journal retains the full predecessor prefix and cumulative attempts.
   Successful resume still requires section I verification and finalization.

## I. Post-release verification and backfill

- [ ] All 13 crate versions are visible on crates.io.
- [ ] `cargo install shipper --version <version> --locked` succeeds from crates.io.
- [ ] Installed binary reports the expected version and primary help surfaces work.
- [ ] Download the four GitHub Release archives and all sidecars. Compare every file to the independently retained manifest with `reviewed_binaries.py verify` as in [the runbook](../release-runbook.md#10-verify-and-close-the-release). Check the complete asset listing and final state separately.
- [ ] Final `.shipper` state, event log, receipt, plan, preflight, and auth evidence are retained.
- [ ] Release readiness record is updated with tag, run IDs, artifacts, and any bounded carry-over.
- [ ] No credential value appears in logs or committed evidence.

Backfill the release-authority merge and any final release-only commits before normal swarm work resumes. Use this fast-forward only from the unchanged frozen SHA when the repository permits it. Otherwise use the [reviewed backfill procedure](../release-runbook.md#11-backfill-release-authority-into-swarm).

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

- [ ] The ancestry check passes before the fast-forward.
- [ ] Final public history is present in swarm by fast-forward or reviewed merge PR. Record the landed SHA, ancestry and settings. No force, squash or rebase was used.
- [ ] `git rev-list --left-right --count refs/remotes/origin/main...refs/remotes/swarm/main` reflects the expected synchronized shape.
- [ ] Normal swarm development is reopened only after the authority relationship is healthy.

If swarm advanced after the freeze, do not overwrite it. Use the documented source-backfill merge path instead.

## No-go conditions

A release is **not authorized** when any item below is true:

- the exact swarm candidate SHA is unknown or unmerged;
- required proof belongs to a different SHA without a documented evidence-reuse boundary;
- `cargo changelog-roundtrip` fails;
- 0.5.0 history was regenerated or historical prose changed unintentionally;
- unresolved release-blocking issue, review thread, or policy finding exists;
- swarm and release-authority trees differ unexpectedly at promotion;
- release workflow is being invoked from `shipper-swarm`;
- release credentials are missing, over-broadly exposed, or moved into swarm;
- rehearsal, binary, package, interruption/resume, or auth evidence is failed or unavailable;
- the tag name differs from the workspace version, the recorded annotation
  changed or its direct target differs from the approved commit,
- publication state is ambiguous and registry truth has not reconciled it;
- an approved SHA has been superseded by a later commit.

## Final authorization record

| Decision | Value |
| --- | --- |
| Publication authorized | `NO` |
| Authorized by | `TBD` |
| Authorized at | `TBD` |
| Exact approved SHA | `TBD` |
| Blocking exceptions | `None` |
| Notes |  |
