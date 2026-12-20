# Non-Rust File Policy

This document describes the policy for non-Rust files in the `shipper` repository. The authoritative allowlists are in `policy/`; this document explains the rationale and operating rules.

## Goals

1. Make every non-Rust file present by deliberate receipt, not by accident.
2. Provide specific policies for high-risk surfaces (workflows, executables, generated files, network-touching scripts).
3. Preserve visibility into the release workflow's shell behavior and Trusted Publishing OIDC handling.
4. Prevent opaque `**` globs from hiding security-sensitive changes.

## Non-Rust Surfaces in `shipper`

| Surface | Location | Policy file |
|---|---|---|
| GitHub Actions workflows | `.yml` and `.yaml` files under `.github/workflows/` | `policy/workflow-allowlist.toml` |
| Dependabot config | `.github/dependabot.yml` | `policy/workflow-allowlist.toml` |
| Codecov config | `codecov.yml` | `policy/non-rust-allowlist.toml` |
| Cargo manifests and tracked lockfiles | Workspace, crates, `xtask`, `fuzz` and `fixtures/embedding` | `policy/dependency-surface-allowlist.toml` |
| Toolchain file | `rust-toolchain.toml` | `policy/non-rust-allowlist.toml` |
| Clippy config | `clippy.toml` | `policy/non-rust-allowlist.toml` |
| Documentation | `README.md`, `CHANGELOG.md`, `docs/**` | `policy/non-rust-allowlist.toml` |
| BDD features | `features/**` | `policy/non-rust-allowlist.toml` |
| CI templates | `templates/**` | `policy/non-rust-allowlist.toml` |
| Snapshot files | `**/*.snap` | `policy/generated-allowlist.toml` |
| Release snippets | `RELEASE_*.md` | `policy/non-rust-allowlist.toml` |
| Agent docs | `AGENTS.md`, `GEMINI.md`, `CLAUDE.md` | `policy/non-rust-allowlist.toml` |

## Workflow Policy (High Risk)

The release workflow (`.github/workflows/release.yml`) is operationally critical. It:

- Builds `shipper` from source.
- Runs `shipper plan`, `preflight`, `publish`, and `resume`.
- Mints and consumes Trusted Publishing (OIDC) tokens.
- Uploads `.shipper/` state artifacts.
- Verifies registry visibility.
- Builds and uploads binary release artifacts.

Changes to the release workflow must be reviewed with extra scrutiny. The `policy/workflow-allowlist.toml` must not use a blanket `.github/**` allow — each workflow must be listed explicitly with the process/network behavior it enables.

### Process Behavior

The `policy/process-allowlist.toml` receipts which shell commands and subprocesses each workflow is permitted to invoke. Each profile carries a non-empty `name`, `owner`, and `reason`. Its `created` and `review_after` values must be exact `YYYY-MM-DD` calendar dates, and `review_after` cannot be before `created`. The release workflow's permitted processes include: `cargo`, `rustup`, `shipper`, `gh`, `tar`, `sha256sum`.

### Network Behavior

The `policy/network-allowlist.toml` applies the same lifecycle metadata to the external endpoints each workflow may contact. The release workflow's permitted endpoints include: `crates.io`, `static.crates.io`, GitHub Actions OIDC endpoint, GitHub API.

These checks inspect recognized command names in `run:` blocks and literal HTTP(S) hostnames. An allowed hostname also covers its subdomains. Allowing `api.example.org` does not allow `example.org` or `other.example.org`. Review action internals, scripts and computed destinations separately. The workflow, process and network checks stop if a workflow they need to read is missing or invalid UTF-8.

Process and network checkers fail closed on duplicate profile names and invalid lifecycle metadata. They reconcile orphan profiles only against tracked workflow files, excluding Dependabot configuration and removed workflow receipts. Their mode behavior is:

| Finding | `advisory` | `blocking-allowlist` | `blocking-strict` |
|---|---|---|---|
| Unknown command or endpoint | report | block | block |
| Missing or invalid profile metadata | report | block | block |
| Stale or orphan profile | report | report | block |

## Generated Files

[The generated file ledger](../policy/generated-allowlist.toml) records the generator and regeneration command for snapshots, the no-panic baseline and badge JSON. The count in `check-generated` is the number of distinct tracked files matching at least one entry. New kinds of generated files need an explicit entry. Review regenerated changes before committing them. GitHub's [generated file attributes](../.gitattributes) cover the baseline and badges.

## Executable Files

Shell scripts and executable files must be listed in `policy/executable-allowlist.toml` with the reason they are executable. No file should become executable without a policy receipt.

## Dependency Surfaces

Review edits to Cargo manifests and tracked lockfiles for changes to dependency sources, checksums, versions and enabled features. The [dependency ledger](../policy/dependency-surface-allowlist.toml) covers the root, workspace members and the separate embedding and fuzz projects. The fuzz lockfile is generated locally.

## Commands

Start from the workspace root. To investigate a new non-Rust file, stage the
file so that Git lists it, then run the inventory and proposal commands.

```sh
cargo xtask non-rust inventory
cargo xtask non-rust propose
```

Inspect `target/policy/non-rust-proposal.md` and
`target/policy/non-rust-proposed-allowlist.toml`. The proposal lists the same unreceipted
paths as `check-file-policy`. Files covered by a dedicated ledger are
excluded. For a new workflow, generated artifact, executable or dependency
file, edit the corresponding ledger. For other files, replace each
placeholder before copying the entry into the general allowlist.
The proposal writes only under `target/policy/` and preserves the last
file-policy report.

```sh
cargo xtask check-file-policy --mode blocking-allowlist
```

Read `target/policy/file-policy-report.md` for the result. Use the
[full policy sequence](POLICY_ALLOWLISTS.md#full-policy-report) to run
the dedicated checks in CI order.

## Rollout

The file-policy work is decomposed into a 12-PR ladder of small, separately reviewable changes rather than one large policy-infrastructure PR. The full tracker, with issue numbers and current disposition, lives in [docs/policy/NON_RUST_ROLLOUT.md](policy/NON_RUST_ROLLOUT.md).

In short:

1. **PRs 1–3** are docs and ledger scaffolding. No checker, no enforcement.
2. **PR 4** adds an `xtask` skeleton and `cargo xtask non-rust inventory`.
3. **PRs 5–9** add the checker subcommands and the unified report. All run in advisory mode initially.
4. **PR 10** wires the advisory checks into CI as a `Policy (advisory)` job and uploads the aggregated report from `target/policy/` as a `policy-reports` artifact. The job never blocks merge.
5. **PR 11** promotes file/generated/executable/dependency/workflow checks to `blocking-allowlist`. The CI job is renamed from `Policy (advisory)` to `Policy`, and an unreceipted non-Rust file fails the merge. Process and network stay at advisory.
6. **PR 12** promotes process and network checks to `blocking-allowlist`. The process detector is refined to only consider the first word of each shell command inside `run:` blocks, so build-target names like `shipper` no longer false-positive. **The full file-policy rollout is now complete.**

`blocking-strict` mode fails on unused entries, stale review dates, and process/network orphan profiles. It remains a deliberate local ratchet rather than a CI requirement; CI uses `blocking-allowlist` so lifecycle hygiene cannot unexpectedly stop merges.

## Receipts, not burn-down

The allowlists do not mean "approved forever." They mean **known surface, owner, reason, and current disposition.** A receipt with an explicit owner and a reason that says *why* the file exists is acceptable even when the long-term plan is to remove the file.

Valid `reason` values include:

- A durable explanation of why the surface exists (e.g., "Codecov status and reporting configuration").
- **"Scheduled to be converted to Rust/xtask"** when the current file exists for legacy compatibility or migration staging. Pair this reason with an `expires` date so the receipt does not silently outlive its rationale.

This rule keeps the policy goal — visibility and ownership — separate from any individual cleanup deadline. Non-Rust is allowed; non-Rust is never invisible.
