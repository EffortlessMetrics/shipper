# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.0] - Unreleased

0.5.0 is Shipper's evidence and recovery release. It makes interrupted and
ambiguous publishes easier to inspect and resume, gives operators consistent
human and JSON guidance, and strengthens registry, credential, and release
boundaries. This is a pre-release description: it does not claim that 0.5.0
crates, binaries, a tag, or a GitHub Release have been published.

Consumers of the Rust API and of `events.jsonl`, `state.json`, or
`receipt.json` should read the compatibility notes below and the
[0.5.0 migration guide](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/docs/release/0.5.0-migration.md).

### Added

- **Durable upload and recovery evidence.** `PackageUploaded` records the
  checkpoint between a successful Cargo upload and registry visibility.
  Pending reconciliation and per-attempt evidence are projected into state,
  while `events.jsonl` remains authoritative. Resume can continue from the
  durable checkpoint instead of blindly uploading again.
- **Typed operator outcomes.** Plan, preflight, doctor, status, publish, and
  resume now share typed next-action and safety semantics across human and JSON
  output. Completed publish and resume commands report `execution_result` and
  evidence-based rerun or resume guidance. Secret-safe JSON errors cover
  failures that occur before a receipt can be finalized.
- **Fail-closed durable status.** `shipper status --durable` reads local
  evidence without probing publication status and emits the versioned
  `shipper.status.durable.v1` JSON envelope. Cargo metadata can still resolve
  dependencies during workspace discovery. On Linux, an exact
  boot, PID namespace, PID, and process-start identity can affirm a live
  publisher; missing, legacy, cross-host, unsupported, or contradictory
  evidence remains unknown.
- **Registry policy evidence.** Per-registry destination policy is carried by
  `RuntimeOptions.registry_policies`, and sanitized `RegistryPolicyApplied`
  events record the applied posture.

### Changed

- **One package-execution authority.** Sequential and parallel publishing use
  the same event-first package transitions, readiness kernel, retry/backoff,
  resume-skip behavior, timeout ceiling, and reporter ordering. The existing
  `parallel.per_package_timeout` configuration key remains the compatibility
  source for the shared per-package timeout for one migration cycle.
- **Events remain the durable authority.** Attempt history rebuilds from the
  event log, `PackageAttempted` records `max_attempts`, and finalization checks
  event, state, reconciliation, and receipt agreement. Disagreement fails
  closed instead of being hidden by a newer summary.
- **Encrypted inspection and SDK helpers, not encrypted execution.** Explicit
  SDK writes use versioned PBKDF2-HMAC-SHA256 v2 at 600,000 iterations.
  Durable status uses SDK loaders to read encrypted v1 state and receipts at
  their original 100,000-iteration cost. Tagged-writer fixtures verified
  these reads and refusal of wrong passphrases or tampered artifacts.
  Execution commands refuse an encryption request instead of writing
  plaintext; this does not add encrypted publish or resume.
- **Verified plaintext replay and resume from 0.4.** Qualification replayed
  the published 0.4 terminal journal without uploading. In a separate loopback
  test, 0.5 resumed a fresh interrupted journal from the tagged 0.4 writer.
  Mixed 0.4/0.5 journals preserve verifiable 0.4 Cargo completion timestamps;
  missing evidence remains unknown.
- **Registry and ownership refusal happens earlier.** Registry destinations
  require validated scheme, authority, host-family, private-network, and
  rehearsal posture. Strict ownership requires a local token before Shipper
  starts its registry probes. Conflicting multi-registry selectors
  are rejected before durable evidence is read; singular `--registry` remains
  supported.
- **Configuration validates on load.** Ordinary `.shipper.toml` loading now
  rejects invalid values such as `output.lines = 0` at the configuration
  boundary. Remove any configured `retry.per_error` classes, including
  empty class tables. These previously had no effect. Use the global
  retry settings.
- **Direct and plan-based yank execution.** `shipper yank --crate NAME
  --version VERSION --reason TEXT` uses its own version argument.
  `shipper yank --plan PATH` executes reviewed entries in order. Yanks
  and remediation execution require one matching registry, text output
  and exclusive state ownership.
- **Operator guidance is explicit.** `doctor` reports readiness, check counts,
  unevaluated checks, and the first safe next action. Plan and preflight state
  that no publication occurred. Non-watch status reports a typed transient
  view, while durable status remains a separate evidence-backed mode.
- **First-run help stays focused.** Advanced release-execution flags remain
  parseable for compatibility but are hidden from first-run root, plan, and
  doctor help where they would obscure the primary journey.

### Fixed

- **Ambiguous outcomes stop safely.** `StillUnknown` remains one parseable JSON
  error with matching human guidance and reconciliation evidence; it is never
  converted into a retry or resume recommendation without the required
  authoritative predicates.
- **Resume fidelity across modes.** Uploaded and pending-reconciliation
  checkpoints, attempt history, terminal resume skips, prior-level state, and
  receipt entries now agree across sequential and parallel execution. Parallel
  fallback paths also emit the matching `PackagePublished` event before state
  advances, preserving the events-as-truth invariant.
- **Recovery respects active publishers.** Publish, resume and cleanup take
  an exclusive operating system lock. Elapsed time alone cannot authorize
  replacing a lock. Shipper checks the retained run under that lock before
  it starts new work.
- **Shipper checks for an existing version before retrying.** With
  `index` or `both` checks enabled, pending uploads and retries require
  the API and sparse index to agree on absence, including after backoff.
  Either can confirm publication. Index records must match the crate name
  and version. A temporary outage pauses the attempt and preserves prior
  retry evidence. The API-only precheck retains its warning behavior.
- **Scoped retries preserve recovery evidence.** Shipper refuses a scope
  that would omit a controlled retry. When resuming unfinished work, it
  retains the prior receipt separately so a new stop can be inspected.
- **Incomplete cleanup blocks further publication.** If Shipper cannot
  confirm Cargo process cleanup, it preserves the evidence and stops
  further work in that state directory.
- **Cargo follows the selected registry.** Shipper passes the registry name
  to Cargo even when targeting crates.io. Rehearsals require a separate
  registry. Publish and resume reject changes to the retained registry name,
  API or effective index, including with `--force-resume`.
- **Registry edge cases fail closed.** Explicit loopback trust is honored,
  strict ownership without a token stops before work, and sparse-index path
  derivation is total for Unicode crate names while preserving ASCII mappings
  and public signatures.
- **Operator errors and internal failure paths are safer.** Multi-line
  `Error:`/`Caused by:` rendering is restored, parallel lock poisoning is
  handled without production panics, and the governed production no-panic
  baseline is empty.

### Security

- Raised the minimum versions of `serde_json` to 1.0.157 and `url` to 2.5.9
  for parser security fixes. Updated Tokio and rustix for I/O safety and
  replaced yanked Serde and pin-project-lite versions in locked builds.
- Cargo credentials file parse errors retain the path and line number without
  displaying the source line. `AuthInfo` debug output omits token values and
  token masking handles multibyte characters.
- Updated `h2` to 0.4.16 to address the excessive empty/small HTTP/2 DATA-frame
  denial-of-service condition tracked as RUSTSEC-2026-0258.
- Updated `serde_with` to 3.22.0 as defense in depth against oversized
  collection size hints. Shipper does not use the affected duplicate-key or
  duplicate-value adapters and was not exposed through them.
- Updated `quinn-proto` from 0.11.14 to 0.11.15 for its upstream security
  fix. The subsequent dependency refresh pins 0.11.19.
- Blank OIDC request values are reported as unavailable without credential
  material. Registry, webhook, process, receipt, and diagnostic paths preserve
  bounded secret redaction.

### Maintainer and release preparation

- Added a repository-owned staged-index pre-commit contract for Changie
  fragments. The 0.5.0-and-earlier changelog remains an opaque retained
  baseline: use exactly Changie v1.25.1, keep `CHANGELOG.md` and
  `.changes/0.5.0.md` synchronized, and never run `changie batch 0.5.0`.
- Workflow-authority checks now reconcile exact owned exceptions and fail
  closed on unexcepted, expired, drifted, unused, or invalid entries. The
  retired Factory Droid workflows remain restoration history, not a live
  review lane.
- The release workflow checks the protected source approval, the actual
  checkout and the structured preflight verdict before fresh publication.
  Recovery requires approval of the immediate predecessor run, attempt,
  artifact ID, digest and cumulative attempt limit. A second interruption
  needs a new approval for the latest checkpoint.
- The release job attaches the four archives reviewed during rehearsal.
  It checks their retained bytes before publication and again before
  attaching them. The tag build runs independently. See the
  [release checklist](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/docs/release/release-preparation-checklist.md).
- Routed Rust-small CI, reviewed-note identity, approved-source checks,
  binary-before-publish ordering, resume identity, and release permission
  boundaries are recorded as preparation controls. Green preparation evidence
  is not tag, signing, deployment, or publication authorization.

### Compatibility summary

- **Rust source:** the additive public `RuntimeOptions.registry_policies` field
  requires downstream struct literals to initialize it; exhaustive matches on
  public event enums must account for new variants such as `PackageUploaded`.
- **Durable artifacts:** pre-0.5 artifacts remain readable within the tested
  contract. Older Shipper versions are not promised to understand every new
  0.5 event, state, receipt, or command-envelope field.
- **CLI and CI.** Preflight can exit `0` with a `failed` or `not_proven`
  assessment. Require a proven verdict. Publish and resume return `2` for
  a finalized partial result even if every package failed. Clap usage
  errors also exit `2`. Operational errors and controlled stops exit `1`.
  Check the current JSON outcome before choosing a recovery action.
- **CLI embedders.** Propagate the `ExitCode` returned by `shipper_cli::run()`
  to preserve partial results in wrappers.
- **Support boundary:** raw inspect-event JSONL and direct versioned receipt
  serialization remain evidence drilldowns governed by the existing recorder
  contract. They are not a new command-owned aggregate JSON schema or footer.

See [release notes](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/RELEASE_NOTES_v0.5.0.md), the
[migration guide](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/docs/release/0.5.0-migration.md), and the
[evidence ledger](https://github.com/EffortlessMetrics/shipper-swarm/blob/main/docs/release/0.5.0-change-ledger.md) for the prioritized
story, upgrade details, exact source identities, and bounded proof.

## [0.4.0] - 2026-05-20

Stable release of Shipper's 0.4.0 release-closure line.

Shipper is now an idempotent, evidence-backed publishing tool for Rust
workspaces whose versions are already chosen. It plans the publish graph,
proves what can be proven before publish, publishes missing `name@version`
pairs in dependency order, skips versions already present on the registry,
reconciles ambiguous Cargo outcomes against registry truth, resumes from
durable state, and leaves artifacts that operators, CI systems, and agents can
inspect.

### Added

- **Idempotent workspace publish.** `shipper publish` now treats registry
  `name@version` truth as the safety boundary: already-published package
  versions are skipped explicitly, mixed existing/missing workspaces publish
  only missing versions, and publish output records package states and artifact
  paths.
- **Decision-grade planning and preflight.** `shipper plan` and
  `shipper preflight` now surface publish order, skipped packages, proof state,
  proof gaps, registry pacing estimates, auth posture, and evidence paths so
  operators can understand whether a release is safe before the irreversible
  step.
- **Versioned JSON evidence surfaces.** `plan`, `preflight`, `status`,
  `status --watch`, `doctor`, `publish`, and `resume` expose stable
  machine-readable output for CI, internal developer portals, and agent
  workflows. `publish` and `resume` emit command-owned envelopes with package
  summaries, safety state, artifact paths, and nested receipt evidence.
- **Registry-truth reconciliation.** Ambiguous Cargo publish outcomes reconcile
  against registry truth before retrying. Shipper distinguishes `Published`,
  `NotPublished`, and `StillUnknown` outcomes and avoids blind duplicate publish
  attempts.
- **Registry-aware pacing.** Shipper models crates.io pacing, honors
  Retry-After-style retry floors, and exposes preflight estimates for minimum
  registry pacing time. Long waits are treated as explainable release state,
  not silent CI hangs.
- **Release black-box recorder.** Publish state, append-only events, receipts,
  reconciliation evidence, attempt history, wait/retry/readiness scheduling
  events, finalization drift checks, event following, and state rebuild support
  are part of the evidence-backed release surface.
- **Interruption and resume proof.** Shipper has both synthetic resume coverage
  and live-runner interruption rehearsal evidence proving artifact handoff and
  safe resume against fake Cargo and a mock registry.
- **Release auth evidence.** Release workflow auth evidence records observed
  Trusted Publishing context, token-mint outcome, fallback configuration/use,
  selected token source, and token-sanitized receipt/event state. Token values
  are intentionally omitted from durable artifacts.
- **Receipt-driven remediation surfaces.** Shipper includes bounded
  remediation primitives: yank planning, fix-forward planning, remediation
  dry-run artifacts, and guarded fake-Cargo execution of reviewed remediation
  plans.
- **Source-of-truth and support-tier stack.** Proposals, specs, ADRs, plans,
  active goals, support tiers, doc-contract checks, policy ledgers, and
  policy-report output form the claim-to-proof map for release work.

### Changed

- **`shipper` is the install facade.** Most users install `shipper`; the
  `shipper-cli` crate owns CLI adapter behavior, and `shipper-core` is the
  clap-free engine/library surface for embedders.
- **README and crate docs present Shipper as release-closure infrastructure.**
  The docs emphasize idempotent workspace publish, evidence artifacts, safe
  retry/resume, registry reconciliation, and bounded remediation rather than
  generic release automation.
- **Doctor output is more actionable.** `shipper doctor` emits
  remediation-oriented findings with status, severity, evidence, next actions,
  and documentation links for common operator blockers.
- **Common CLI failures include next-action hints.** Plan/package selection,
  manifest, auth, registry, dirty-git, state, ambiguous-publish, and rate-limit
  paths point operators toward the next useful command instead of only
  surfacing raw lower-level errors.
- **Release workflow dogfoods the install facade.** The release workflow
  installs Shipper through the supported facade path, records auth evidence,
  runs plan/preflight/publish through Shipper, uploads `.shipper/` artifacts,
  and verifies the full public crate surface.
- **Policy rails are part of release readiness.** Package-surface checks,
  file/process/network policy, doc-contract checks, no-panic tracking, ripr
  advisory evidence, and release-readiness artifacts are integrated into the
  release process.

### Fixed

- **Topological publish order.** Publish planning uses the workspace dependency
  DAG so crates publish in dependency order instead of alphabetical or
  manifest-discovery order.
- **Schema-version parsing.** Schema tags are parsed strictly as
  `shipper.<surface>.v<N>` so ambiguous or adversarial tags are rejected instead
  of silently accepted.
- **Output token redaction.** Evidence sanitization handles multiple token
  shapes, preserves safe trailing context, avoids similarly named false
  positives, and remains idempotent across repeated redaction passes.
- **Cargo failure classification.** Retryable-pattern matching avoids substring
  accidents such as matching `500`, `dns`, or `tls` inside unrelated words.
- **Publish/resume finalization boundaries.** Publish helper refactors keep
  terminal completion, webhook metrics, resume gating, and
  uploaded/nonterminal states consistent across sequential and parallel paths.
- **Release workflow crate verification.** Final crates.io verification covers
  the full public crate surface, including `shipper-core`.

### Security and evidence hardening

- Token values are not stored in human output, JSON output, events, receipts,
  workflow logs, policy reports, or remediation artifacts.
- Operator-supplied remediation reason text is omitted from durable remediation
  artifacts and represented by placeholders where needed.
- Release auth evidence distinguishes Trusted Publishing, fallback secret, and
  unknown/missing auth paths without claiming crates.io-side registration proof
  from repo files alone.
- Trusted Publishing remains a planned/advisory default until release evidence
  proves the short-lived-token path is the normal path for the published crate
  set.

### Documentation

- Added and updated docs for idempotent workspace publishing, GitHub Actions
  usage, recovery from interruption, state/receipt inspection,
  source-of-truth claims, JSON evidence contracts, auth evidence, and
  receipt-driven remediation.
- Added first-run and install guidance around `cargo install shipper`.
- Updated support tiers so README/product claims cannot exceed proof commands
  or artifacts.

### Carry-over

- **Trusted Publishing default:** still planned/advisory until crates.io-side
  registration and short-lived-token release proof exist for the full published
  crate set.
- **Live crates.io remediation execution:** not promoted beyond bounded
  dry-run/fake-Cargo proof surfaces in this release.
- **Signing and provenance:** receipt signing, SBOM generation, and SLSA-style
  provenance remain future work.
- **Alternative registry profiles:** crates.io is the proof-backed profile in
  this release; additional registries remain follow-up work.
- **Deeper CI routing and mutation expansion:** broader mutation coverage and
  further CI cost routing remain future work.
- **Release proof:** the stable 0.4.0 readiness proof must be refreshed after
  this release-note polish and before tagging.

## [0.4.0-rc.1] - 2026-05-12

This is the first release candidate of the **0.4.0** line. The line bumps MSRV from 1.92 to 1.95 (and therefore takes a minor-version step per semver), threads the Rust 1.95 lint floor and Clippy ratchets through the workspace, lands an exact no-panic baseline + check + release CI gate, adopts the external `ripr` static-exposure tool as an advisory PR lane, sets up policy receipts for every non-Rust surface, and stabilises a long-standing macOS test flake. See the per-area entries below for citations.

### Changed

- **MSRV raised from 1.92 to 1.95.** `[workspace.package] rust-version` updated to `"1.95"`. `rust-toolchain.toml` pins the toolchain to `1.95.0` (minimal profile + rustfmt + clippy). `clippy.toml` sets `msrv = "1.95"`, cognitive-complexity threshold 40, too-many-arguments threshold 8. All CI MSRV references (ci.yml, coverage.yml, release.yml) updated. Documentation and badge updated accordingly.

- **`shipper` crate:** the `shipper-cli` dependency is now behind a default `cli` feature. `cargo install shipper` and the `shipper` binary still work unchanged (the feature is on by default). Library consumers that only want the curated `shipper-core` re-export can opt out with `shipper = { version = "...", default-features = false }`, which drops the `clap` graph. `shipper-core` remains the canonical lean embedding surface.

- **Clippy 1.94/1.95 ratchets activated** ([#191](https://github.com/EffortlessMetrics/shipper/issues/191)). Eight lints moved from `[[planned]]` to `[[active]]` in `policy/clippy-lints.toml` and added to `[workspace.lints.clippy]`: `same_length_and_capacity` (deny), `manual_ilog2`, `decimal_bitwise_operands`, `needless_type_cast`, `manual_checked_ops`, `manual_take`, `unnecessary_trailing_comma`, `disallowed_fields` (deny). All eight had zero workspace fallout at activation. `duration_suboptimal_units` (1.95) stays in `[[planned]]` with measured fallout of 204 sites across 20 files, pending a focused cleanup PR. `manual_pop_if` was listed in the original #191 plan but is not a real clippy lint — `[workspace.lints.rust] unknown_lints = "deny"` rejected it via E0602; the omission is recorded in the ledger.

### Added

- **No-panic baseline detector** ([#187](https://github.com/EffortlessMetrics/shipper/issues/187), PR 8a). `cargo xtask no-panic baseline` walks every tracked production source file (`crates/*/src/**/*.rs`, excluding `tests/`/`benches/`/`examples/` dirs, `tests.rs`/`*_tests.rs` files, and `#[cfg(test)]`/`#[test]` subtrees), classifies every panic-family call site (unwrap, expect, panic, unreachable, todo, unimplemented, index) via `syn`, groups by exact identity (path, family, selector_kind, selector_callee, snippet), and writes the count-keyed result to `policy/no-panic-baseline.json`. The baseline is marked `linguist-generated=true` via `.gitattributes` and receipted in `policy/generated-allowlist.toml`. Current production surface: **59 sites across 28 grouped entries** in 25 files — dominantly `.lock().unwrap()` patterns in `engine/parallel/`, a handful of `serde_json::Value` indexings, and a few plan-side `expect("pkg exists")` invariants.

- **No-panic check + release CI gate** ([#187](https://github.com/EffortlessMetrics/shipper/issues/187), PR 8b). `cargo xtask no-panic check` re-runs the detector, compares the fresh result against `policy/no-panic-baseline.json` keyed by `(path, family, selector_kind, selector_callee, snippet)`, and fails on new entries or count increases. Resolved entries and count decreases are reported as good news but never fail. `--mode advisory` writes a report without bailing (used by `cargo xtask policy-report`, now an eighth area in the unified report). `--mode blocking` (the CLI default) bails non-zero on violations. A new `policy-gate` job in `release.yml` runs `no-panic check --mode blocking` and `check-lint-policy` before `publish-crates-io`, so a tag push cannot publish if either ledger has drifted. Detector ships with 15 unit tests covering the `#[test]`/`#[bench]`/`#[cfg(test)]`/`#[cfg(any(test, ...))]`/`#[cfg(all(..., test))]`/`#[cfg(not(test))]` classifications and the `tests.rs`/`*_tests.rs`/`tests/`/`benches/`/`examples/` filename and directory exclusions. The `cfg(not(test))` case was a regression caught during PR 8b implementation — the naive "any mention of `test` anywhere in the cfg" heuristic would misclassify production-only code as test. Closes #187.

- **Ripr advisory PR lane** ([#182](https://github.com/EffortlessMetrics/shipper/issues/182), thin adoption). Adopts the external [EffortlessMetrics/ripr](https://github.com/EffortlessMetrics/ripr) CLI (`crates.io/crates/ripr` 0.5.0) as a never-blocking PR-time exposure lane. New files: `ripr.toml` at the workspace root (canonical `ripr init` schema with one Shipper override pointing suppressions at `policy/`), `policy/ripr-suppressions.toml` (empty receipt ledger; ripr's required `[[suppression]]` fields plus Shipper's `created`/`review_after` conventions), `.github/workflows/ripr.yml` (advisory job: installs ripr pinned, runs `cargo xtask ripr-pr`, uploads `target/ripr/` artifact, `continue-on-error: true`), `xtask/src/ripr.rs` (thin wrapper that shells out to `ripr pilot --root .` and exits advisory-success when `ripr` is missing locally), and `docs/ci/ripr.md` updated to current ripr terminology (static mutation-exposure analysis, not "reachable mutants not covered"). Shipper consumes ripr; Shipper does not embed RIPR analysis. Mutation-workflow scoping (the second half of #182) stays deferred — `mutation.yml` is still weekly/manual only.

- **Ripr wrapper: `--base` flag + `target/policy/ripr-report.{md,json}` projection** ([#182](https://github.com/EffortlessMetrics/shipper/issues/182), follow-up). `cargo xtask ripr-pr` now accepts `--base <ref>` (defaults to `origin/main`); the flag is forward-looking for the eventual switch from `ripr pilot` to `ripr check --base <ref>`. After ripr writes its native outputs, the wrapper projects `target/ripr/pilot/pilot-summary.md` and `pilot-summary.json` into `target/policy/ripr-report.{md,json}` so the artifact sits alongside other policy reports. The `pilot-summary.json` source is deliberate: it is the ~13 KB compact summary, versus `repo-exposure.json` (~53 MB on the Shipper workspace) and `agent-seam-packets.json` (~34 MB) which are too heavy to republish as a policy artifact. `.github/workflows/ripr.yml` updates its upload glob to `target/ripr/` + `target/policy/ripr-report.*`.

- **Ripr repo-scoped badges** ([#182](https://github.com/EffortlessMetrics/shipper/issues/182), PR 2). Public README badges for `ripr` and `ripr+` are now committed as Shields endpoint JSON under `badges/`. Per upstream ripr policy, README badges are **repo-scoped**, not diff-scoped — a diff badge would read `0` on `main` simply because no diff exists, not because the repo is clean. `cargo xtask repo-ripr-badge-artifacts` runs `ripr check --root . --mode ready --format repo-exposure-json`, extracts `metrics.headline_eligible` (count of repo seams the configured `[severity.seams]` policy treats as non-off), maps the count to a Shields color via `0 -> brightgreen`, `1..=99 -> yellowgreen`, `100..=999 -> orange`, `1000+ -> red`, and writes `badges/ripr.json` + `badges/ripr-plus.json`. Both badges currently project the same count; differentiating `ripr+` to also include test-efficiency findings is upstream territory and deferred. Badges are receipted in `policy/generated-allowlist.toml` and marked `linguist-generated=true` in `.gitattributes`. Refresh cadence is intentionally manual: run the command locally and commit the regenerated badges in their own PR. Initial Shipper count: 2,711 (red).

- **Mutation testing PR-time lane** ([#182](https://github.com/EffortlessMetrics/shipper/issues/182), PR 3). `.github/workflows/mutation.yml` gains a second job, `mutants-pr`, that runs only on PRs carrying the `mutation` or `full-ci` label — explicitly off the default PR hot path. The job invokes `cargo xtask mutants-pr --changed --base origin/<PR-base>`, a new xtask wrapper that computes `git diff <base>...HEAD --name-only -- '*.rs'` (excluding `tests/`/`benches/`), then runs `cargo mutants --no-shuffle --file <each>` against only those files. `--dry-run` maps to `cargo mutants --list` for local shape inspection. If `cargo-mutants` is missing locally the wrapper exits advisory-success; CI installs it before invoking. The pre-existing weekly job stays unchanged (still covers `shipper-duration` / `shipper-types` / `shipper-config`) — expanding it to the full trust-critical surface is too expensive for a 60-minute job and is its own future rollout step. `docs/ci/test-evidence-lanes.md` updated to reflect the new lane.

### Documentation

- **CI lane policy audit** ([#189](https://github.com/EffortlessMetrics/shipper/issues/189), docs-first). `docs/ci/test-evidence-lanes.md` rewritten to reflect the actual current state of `.github/workflows/`: complete workflow inventory (10 workflows, ~28 jobs), per-job lane assignment for `ci.yml`, wall-clock budget on the PR critical path (~24–28 min observed), full release-proof job table for `release.yml`, and an explicit "Routing Changes Deferred to Follow-Up PRs" section enumerating concrete movements (release-build to release-only, path-filtered `fuzz-smoke`, split `cross-platform` so Linux-only is every-PR) and why they are NOT in #189. The doc previously elided several jobs (`fuzz-smoke`, `cross-platform`, `release-build`, `crypto-proptests-heavy`, `policy-gate`) and conflated `lint` into separate `fmt`/`clippy` rows; both are corrected. No workflow files changed — coverage-removing routing decisions deserve their own focused PRs.

### Fixed

- **First no-panic burn-down: three indexing sites in `shipper-core`** ([#190](https://github.com/EffortlessMetrics/shipper/issues/190)). Refactored three safe-by-construction indexing operations to their idiomatic Rust equivalents, removing them from the no-panic baseline: `is_valid_package_name` in `ops/cargo/mod.rs` (replaced the `name.is_empty()` + `chars: Vec<char>` + `chars[0]` dance with `chars.next()` returning `Option<char>`); `normalize_version` in `runtime/environment/mod.rs` (replaced `.collect::<Vec<_>>()` + `.len() >= 2` + `[1]` with `.nth(1)`); `chunk_by_max_concurrent` in `plan/chunking/mod.rs` (replaced the manual index/while loop with `slice::chunks(batch_size)`). All three were already provably safe — the panic surface was statically unreachable — but the new forms make that obvious and remove the entries from `policy/no-panic-baseline.json`. Baseline: 28 → 25 entries, 59 → 55 production sites, `index` family 7 → 3. `cargo xtask no-panic check` correctly reported `resolved=3` against the prior baseline, validating the check loop end-to-end. The issue's chosen target (`shipper-duration`) had zero production debt — all 53 sites flagged in the issue body were in test code, already excluded from the baseline — so the burn-down moved into `shipper-core` where the real debt lives.

### Carry-over to follow

These items are planned for the 0.4.0 line but did not land in rc.1:

- Mutation-workflow crate-list expansion to the full trust-critical surface (today the weekly job only covers `shipper-duration` / `shipper-types` / `shipper-config`).
- `duration_suboptimal_units` clippy lint activation (204-site cleanup; deferred from #191).
- `engine/parallel/` `.lock().unwrap()` Mutex-poisoning posture (~35 sites; tracked in the no-panic baseline).
- CI lane routing changes documented as deferred in [`docs/ci/test-evidence-lanes.md`](docs/ci/test-evidence-lanes.md#routing-changes-deferred-to-follow-up-prs).
- Final release dry-run proof against the actual tag-push pipeline.

## [0.3.0-rc.2] - 2026-04-18

Nine-competency roadmap ([#109](https://github.com/EffortlessMetrics/shipper/issues/109)) landed end-to-end on `main` since `v0.3.0-rc.1`: **Prove**, **Survive**, **Reconcile**, **Narrate**, **Remediate**, **Harden** (Trusted Publishing), **Ergonomics** (three-crate split), plus consistency enforcement and operator-trust docs.

### Added

#### Reconcile ([#99](https://github.com/EffortlessMetrics/shipper/issues/99))

- **Ambiguous-publish reconciliation against registry truth.** When `cargo publish` exits ambiguously, Shipper now polls the registry (sparse index + API per config) instead of blind-retrying. Outcomes: `Published` (skip retry), `NotPublished` (safe retry), `StillUnknown` (halt for operator). Cargo stdout is demoted to a fast-path hint; registry is authoritative. Resume-path reconciles `Ambiguous` state before re-entering the retry loop.
- **Events:** `PublishReconciling { method }`, `PublishReconciled { outcome }`.
- **State:** `PackageState::Ambiguous { message }` persists across resume.
- **BDD scenarios** for all three outcomes (Published, NotPublished, StillUnknown) plus resume-from-Ambiguous.

#### Prove ([#97](https://github.com/EffortlessMetrics/shipper/issues/97))

- **`shipper rehearse`** — phase-2 preflight: publish every crate to a non-crates.io rehearsal registry, verify visibility, then optionally smoke-install before live dispatch. `engine::run_rehearsal` is the programmatic entry point.
- **Hard gate:** `run_publish` can require a passing rehearsal receipt before dispatching to production (configurable).
- **Smoke-install** step validates the rehearsal artifact actually resolves and builds as a dependency.

#### Remediate ([#98](https://github.com/EffortlessMetrics/shipper/issues/98))

- **`shipper yank <crate>@<version>`** — receipt-driven yank with event emission (`PackageYanked`).
- **`shipper plan-yank`** — generates a reverse-topological containment plan from a receipt; `--starting-crate` supports graph-mode containment; `--plan <file>` executes a saved plan.
- **`--mark-compromised`** and **`shipper fix-forward`** — plan a minimal repair for a partial release; receipt schema carries `compromised_at`, `compromised_by`, `superseded_by` fields.

#### Harden ([#96](https://github.com/EffortlessMetrics/shipper/issues/96))

- **Trusted Publishing (OIDC)** for crates.io: first-class support in the publish flow and CI templates. Tokens are no longer the only supported path.

#### Narrate ([#91](https://github.com/EffortlessMetrics/shipper/issues/91))

- **Retry visibility** — structured `RetryBackoff` events and live CLI narration so operators can see what the engine is waiting on and why.

#### Survive ([#94](https://github.com/EffortlessMetrics/shipper/issues/94))

- **crates.io-aware backoff** — registry-aware rate-limit detection uses `crate_exists` to distinguish new-crate throttling from transient failures.

#### Recover ([#90](https://github.com/EffortlessMetrics/shipper/issues/90))

- **Synthetic rehearsal test** and **operator rehearsal playbook** proving interruption-resume behavior for preflight, backoff, and partial-publish phases.

### Changed

#### Packaging — three-crate product shape ([#95](https://github.com/EffortlessMetrics/shipper/issues/95))

- **`shipper-core`** (new) — engine library with no CLI dependencies. Stable embedding surface: `plan`, `preflight`, `publish`, `resume`, `reconcile`, `rehearsal`, `remediate`, state/events/receipts, policy/readiness.
- **`shipper-cli`** — promoted from placeholder to real CLI adapter. Owns `clap` parsing, subcommand dispatch, help text, progress rendering. Exposes `pub fn run() -> anyhow::Result<()>` as the embedding entry point.
- **`shipper`** — shrunk to install façade. 3-line binary forwarding to `shipper_cli::run()`, plus a library re-exporting a curated subset of `shipper-core`. **This is the recommended install path:** `cargo install shipper --locked`.
- **Backward compatibility:** `cargo install shipper-cli --locked` still works; the old `shipper-cli` binary forwards to the same `run()`.

#### Consistency ([#93](https://github.com/EffortlessMetrics/shipper/issues/93))

- **Events-as-truth invariant** now enforced at end-of-run. `events.jsonl` is authoritative; `state.json` is a projection; `receipt.json` is a summary. Drift is detected and reported via `StateEventDriftDetected`.

#### Preflight ([#92](https://github.com/EffortlessMetrics/shipper/issues/92))

- **Workspace-verify event** slimmed; ANSI stripped from captured output; full verify log written to a sidecar file rather than inline events.

### Fixed

- **Resume:** `PackageSkipped` event now emits correctly when resume finds a package already in terminal state.

### Documentation

- **Operator-trust pack:** `not_proven` explainer, stalled-run triage, state-files cheat sheet.
- **Roadmap aligned** with mission/steering docs; Diátaxis reorganization (tutorials, how-to, reference, explanation).
- **Docs demote cargo stdout to hint**; registry truth is authoritative for safety-critical decisions.
- Three-crate split reflected across README, runbook, examples, CI templates, `docs/structure.md`, `docs/architecture.md`, GEMINI.md, Copilot instructions.

### Install

```bash
# New recommended path
cargo install shipper --locked

# Backward-compatible (same code path)
cargo install shipper-cli --locked
```

Embedders who want a clap-free library surface should depend on `shipper-core` directly.

## [0.3.0-rc.1] - 2026-02-27

### Added

- **Multi-Registry Publishing**: Publish crates to multiple registries in a single command (`--all-registries` or `--registries name1,name2`).
- **Sparse Index Caching**: High-performance ETag-based disk caching for Cargo sparse index fragments, significantly accelerating readiness polling and reducing bandwidth.
- **Selective Resume**: New `--resume-from <package>` flag to start publishing from a specific crate in the plan.
- **Enhanced Diagnostics**: Substantially improved `shipper doctor` with network reachability checks, permission validation, and git context detection.
- **Deep Dry-Run Visibility**: Preflight reports now capture and display detailed stdout/stderr from cargo dry-run failures.
- **Global Quiet Mode**: New global `--quiet` flag for cleaner CI/CD logs.
- **Shell Completions**: Support for generating shell completion scripts via `shipper completion <shell>`.
- **New CI Templates**: Added Azure DevOps and CircleCI workflow snippets (`shipper ci azure-devops`, `shipper ci circleci`).

### Changed

- **Granular Locking**: Moved from global file locking to workspace-aware locking using path hashing, allowing parallel publishes of different workspaces.
- **Atomic State Operations**: Improved robustness of lock and state file writes using atomic filesystem operations.
- **CI Progress Reporting**: Optimized progress reporter to emit one-line status updates in non-TTY environments.
- **Expanded Error Classification**: Added dozens of new patterns to `shipper-cargo-failure` for more accurate retryable vs. permanent detection.
- **Config Schema Tracking**: Added `schema_version` validation to `.shipper.toml` for future migration support.

### Fixed

- Fixed flaky BDD publish tests by introducing more robust mock server synchronization.
- Fixed race conditions in lock acquisition.
- Resolved clippy warnings across the workspace.

## [0.2.0] - 2026-02-14

### Added

#### Four Pillars of Publishing Reliability

- **Evidence Capture**: Every publish operation now captures detailed evidence including stdout, stderr, exit codes, and timestamps for debugging and auditing purposes.
- **Event Logging**: Comprehensive event log (`events.jsonl`) records every step of the publishing process with timestamps for complete audit trails.
- **Readiness Checks**: Configurable readiness verification ensures published crates are actually available on the registry before proceeding.
- **Publish Policies**: Three built-in policies control verification behavior (safe, balanced, fast) allowing users to choose the right balance of safety and speed.

#### New CLI Commands

- `shipper inspect-events` - View detailed event log with timestamps and evidence
- `shipper inspect-receipt` - View detailed receipt with captured evidence
- `shipper ci github-actions` - Print GitHub Actions workflow snippet
- `shipper ci gitlab` - Print GitLab CI workflow snippet
- `shipper clean` - Clean state files (state.json, receipt.json, events.jsonl)
- `shipper config init` - Generate a default `.shipper.toml` configuration file
- `shipper config validate` - Validate a configuration file

#### New CLI Flags

- `--config <path>` - Path to a custom `.shipper.toml` configuration file
- `--policy <policy>` - Publish policy: safe (verify+strict), balanced (verify when needed), fast (no verify)
- `--verify-mode <mode>` - Verify mode: workspace (default), package (per-crate), none (no verify)
- `--readiness-method <method>` - Readiness check method: api (default, fast), index (slower, more accurate), both (slowest, most reliable)
- `--readiness-timeout <duration>` - How long to wait for registry visibility during readiness checks (default: 5m)
- `--readiness-poll <duration>` - Poll interval for readiness checks (default: 2s)
- `--no-readiness` - Disable readiness checks (for advanced users)
- `--output-lines <number>` - Number of output lines to capture for evidence (default: 50)
- `--format <format>` - Output format: text (default) or json
- `--force` - Force override of existing locks (use with caution)
- `--lock-timeout <duration>` - Lock timeout duration (default: 1h)

#### New State Files

- `events.jsonl` - Line-delimited JSON event log for debugging and auditing

#### New Features

- Configuration file support (`.shipper.toml`) with `config init` and `config validate` subcommands
- Lock file mechanism to prevent concurrent publish operations
- Configurable evidence capture with adjustable output line limits
- JSON output format for CI/CD integration
- Readiness verification with multiple methods (API, index, combined)
- Publish policies for different safety levels
- Enhanced receipt format with embedded evidence
- Schema versioning for state, plan, and receipt files

#### Parallel Publishing

- **Parallel publishing**: Packages at the same dependency level can now be published concurrently with `--parallel`
- New CLI flags: `--parallel`, `--max-concurrent <N>`, `--per-package-timeout <duration>`
- Configurable via `[parallel]` section in `.shipper.toml`

### Changed

- Improved error messages with context and evidence references
- Enhanced state file format with additional metadata
- Better handling of registry API rate limits
- Improved retry logic with exponential backoff and jitter

### Fixed

- Fixed potential race conditions in state file handling
- Improved handling of ambiguous failures where upload may have succeeded
- Better error recovery for network timeouts
- Fixed issues with resume when workspace configuration changes

### Breaking Changes

- The state file format has changed. Previous versions of shipper cannot resume from v0.2 state files.
- The receipt file format has been enhanced with additional evidence fields.
- Default readiness timeout increased from 2m to 5m for more reliable verification.

### Migration Guide from v0.1.0

If you're upgrading from v0.1.0:

1. **Clean old state files**: Run `shipper clean` before upgrading to remove old state files.
2. **Update CI workflows**: The new `shipper ci` command can generate updated workflow snippets.
3. **Review readiness settings**: The default readiness timeout has increased; adjust if needed.
4. **Test publish policies**: Try the different policy modes to find the best fit for your workflow.

## [0.1.0] - 2025-01-15

### Added

- Initial release
- Basic publish planning and execution
- Preflight checks (git cleanliness, publishability, registry reachability)
- Optional ownership/permissions verification
- Retry/backoff for retryable failures
- Registry API verification before declaring success
- Resumable execution with state persistence
- Status command to compare local versions to registry
- Doctor command for environment and auth diagnostics
