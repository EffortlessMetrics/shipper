# Product Overview

> Steering doc: orientation for contributors and AI assistants. For mission/vision/beliefs see [../MISSION.md](../MISSION.md). For the nine-competency scorecard and sequencing see [../ROADMAP.md](../ROADMAP.md). For per-release detail see [../CHANGELOG.md](../CHANGELOG.md).

## What Shipper is

Shipper is a publishing reliability layer for Rust workspaces. It wraps `cargo publish` with the workflow that production releases need: a deterministic plan, pre-flight proof, retry absorption, ambiguity reconciliation against registry truth, persistent state for recovery, and operator-grade evidence.

It is intentionally narrow. Cargo packages and uploads; Shipper owns everything between *"I want to release"* and *"all crates are live, here is the audit trail."* Version decisions, changelog generation, tags, and GitHub releases are deliberately out of scope — pair Shipper with [cargo-release](https://github.com/crate-ci/cargo-release) or [release-plz](https://github.com/MarcoIeni/release-plz) for those.

## Who it is for

Workspace maintainers who publish **multiple interdependent crates** as a coherent release, run that release **through CI**, treat publishing as **serious and audited**, and need recovery to be **mechanical rather than heroic**. Solo authors of single crates are already well-served by `cargo publish` directly; their workflow is fine. Ours is what happens when the workflow has consequences.

The full audience definition lives in [../MISSION.md](../MISSION.md#audience).

## Product shape

Three crates define the product interface.

| Crate | Role | What it owns |
|---|---|---|
| **`shipper`** | Install face | Install with `cargo install shipper --locked`. The binary calls `shipper_cli::run_process()` and forwards its exit code. The library re-exports selected `shipper-core` modules. |
| **`shipper-cli`** | CLI adapter | Clap parsing, dispatch, help and progress. [CLI wrappers](release/0.5.0-migration.md#propagate-the-return-code-in-cli-wrappers) call `run()`, propagate its `ExitCode` and use `report_error()` on failure. |
| **`shipper-core`** | Engine library | Plan, preflight, publish, resume, reconcile, rehearsal, remediate, state/events/receipts. For an embedding example with no CLI dependencies, use the [standalone consumer](../fixtures/embedding/README.md). |

The 13 publishable crates share one release version. The workspace also contains the private `xtask` tool. Engine internals (`shipper-types`, `shipper-registry`, `shipper-cargo-failure`, `shipper-retry`, `shipper-sparse-index`, `shipper-output-sanitizer`, `shipper-config`, `shipper-duration`, `shipper-encrypt`, `shipper-webhook`) live as peer library crates. See [structure.md](structure.md) for the full crate map and module layout.

## What Shipper does today

The [roadmap](../ROADMAP.md#nine-competencies-the-implementation-ledger) tracks nine competencies. These examples describe the development source. Check the [support tiers](status/SUPPORT_TIERS.md) for the scope of each claim.

- **Prove** — Review the [ordered package versions and registry API base](architecture.md#plan). Check the matching [preflight verdict](preflight.md). Stop on `failed` or `not_proven` and review the gaps with the release owner. Even after a `proven` result, [rehearsal](how-to/rehearse-against-an-alt-registry.md) uploads real packages and requires separate staging approval. Verify the source, archive and publication approval independently.
- **Survive** — Preserve the event journal, state and receipts together. Use [durable status](how-to/inspect-a-stalled-run.md) to assess an interruption before resuming.
- **Reconcile** — Check exact versions against the registry after ambiguous Cargo outcomes. An inconclusive observation blocks automatic retry.
- **Narrate** — structured retry/backoff events and live CLI narration so operators can see what the engine is waiting on and why.
- **Remediate** — receipt-driven dry-run artifacts, reverse-topological yank planning, fix-forward planning, and guarded fake-Cargo execution of reviewed plans. Live crates.io yank/fix-forward execution remains deliberately unpromoted.
- **Harden** — Trusted Publishing (OIDC) prerequisites and release auth evidence are first-class; the default remains planned/advisory until release evidence proves the short-lived-token path for the full crate set.
- **Profile** — The crates.io profile estimates pacing and supplies a retry floor for a rate-limited first publication. The estimate cannot reserve capacity or guarantee an upload time.
- **Ergonomics** — Start with [doctor and plan](tutorials/getting-started-5-minutes.md). Check the installed version before following candidate instructions.
- **Integrate** — Use the [library without the CLI](../fixtures/embedding/README.md) or consume versioned reports. [Webhook delivery](reference/webhook-delivery.md) is best effort. A missing notification cannot establish whether a package reached the registry.

For per-capability status and sequencing, see [../ROADMAP.md](../ROADMAP.md). For what changed when, see [../CHANGELOG.md](../CHANGELOG.md).

## Non-goals

Shipper does **not** decide versions, generate changelogs, create git tags, create GitHub releases, manage crates.io team membership, or update dependencies. See [../MISSION.md](../MISSION.md#what-we-are-not) for the full list and the tools that do own each of those.

Shipper targets Rust → cargo-protocol registries. Alternative registries (Cloudsmith, kellnr, self-hosted) are in scope as they appear; other ecosystems are not.

## Compared to alternatives

| Tool | Use case | Relationship to Shipper |
|---|---|---|
| `cargo publish -p X` | Single crate upload | Shipper is the workflow wrapper around this primitive |
| `cargo publish --workspace` (Cargo 1.90+) | Multi-package upload | Same primitive; Shipper adds plan/preflight/state/reconcile/evidence on top |
| [cargo-release](https://github.com/crate-ci/cargo-release) | Version bump + tag + publish | Shipper covers the publish; cargo-release covers the versioning |
| [release-plz](https://github.com/MarcoIeni/release-plz) | PR-based automated releases | Drives cargo-release; can equally drive Shipper |
| `cargo workspaces publish` | Workspace publishing | Shipper adds preflight/state/resume/reconcile/evidence |

Shipper is what you reach for **after** version-decision and tag-creation are done, when the actual upload needs to be safe, resumable, and auditable.

## Where to go from here

| If you are… | Start here |
|---|---|
| A new user | [../README.md](../README.md) → [tutorials](tutorials) |
| An operator setting up CI | [release-runbook.md](release-runbook.md), [configuration.md](configuration.md) |
| An embedder | [`shipper-core`](../crates/shipper-core/README.md) → [structure.md](structure.md) |
| A contributor | [../MISSION.md](../MISSION.md) → [../ROADMAP.md](../ROADMAP.md) → [../CONTRIBUTING.md](../CONTRIBUTING.md) |
| Auditing receipts or events | [INVARIANTS.md](INVARIANTS.md) |
| An AI assistant | [../CLAUDE.md](../CLAUDE.md) or [../GEMINI.md](../GEMINI.md) |
