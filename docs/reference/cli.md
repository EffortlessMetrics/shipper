# CLI reference

**Canonical source:** `shipper --help` and `shipper <subcommand> --help`. Help
snapshots are the executable command-surface authority; this page organizes the
stable operator contracts around that surface.

This page is a topical map, not an exhaustive flag listing. For exhaustive flags, use `--help`.

## First-run command chain

Use the `shipper` facade binary for the user-facing workflow:

```bash
shipper doctor
shipper plan
shipper status
shipper preflight --preflight-only
```

`doctor` catches local setup blockers, `plan` shows what would publish,
`status` compares local versions to the registry, and `preflight` gives the
release-readiness verdict. Check that verdict for the matching plan. In 0.5,
`failed` and `not_proven` assessments can also exit `0`.

If Git can identify a repository but cannot read its working tree,
`doctor` shows `git_dirty: unknown`. In JSON, check the summary's
`unknown_checks` for `git context`. Only an explicit `git.dirty: false`
means Git reported a clean tree. Run `git status --porcelain` in the
selected workspace, resolve the error and run `shipper doctor` again.

`status` is read-only. Its help shows only controls that affect inspection;
publish and resume controls remain accepted for command-line compatibility but
are intentionally omitted from that help surface.

The planning-only `plan-yank` and `fix-forward` commands follow the same rule:
their help focuses on receipt and planning inputs, not controls for executing a
publish or retrying one.

For CI, internal developer portals, or agent consumers, `shipper doctor`,
`shipper plan`, `shipper status`, `shipper preflight`, `shipper publish`,
and `shipper resume` support `--format json`. `publish` and `resume` emit
command-owned JSON envelopes with artifact paths and nested release receipt
evidence for each targeted registry.

Workspace configuration and CLI registry overrides are resolved before package
eligibility, dependency order, and plan ID are computed. A package restricted by
`publish = ["private-reg"]` is included only when that registry is the effective
target. Each publish or resume target gets its own plan. The
[plan ID](../architecture.md#plan) covers the registry API base and the
ordered package names and versions. Verify the checkout and the archive
separately. Source changes can leave the plan ID unchanged.

`plan` and `preflight` inspect one target at a time and each emit one JSON
document. To inspect an entry from `[[registries.registries]]`, select it with
`shipper plan --registries private-reg` or
`shipper preflight --preflight-only --registries private-reg`. Repeat for each target before a
multi-registry publish. These two commands reject selectors resolving to more
than one registry before Shipper's execution probes, verification, or state/event
writes. Workspace discovery still runs Cargo metadata first; dependency resolution
can contact registries and create or update `Cargo.lock`. `status` and `doctor`
retain their multiple-registry reports. Doctor attributes a graph failure to its
registry when diagnosing multiple targets; a metadata discovery failure remains
one workspace-wide finding.

For `publish` and `resume`, `--resume-from` must name a package in every selected
registry's plan. Shipper validates every target before starting the first one.

### Containment target and paths

`yank` and `remediate` support a single registry, selected by `--registry` or
the legacy `[registry]` configuration; the CLI flag takes precedence. Without
either, the target is `crates-io`. These commands reject `--registries` and
`--all-registries` before workspace discovery. A `yank --plan` or
`remediate --execute-plan` artifact must name the same effective registry;
a mismatch stops before Cargo mutation calls or evidence writes.

Every containment call passes `cargo yank --registry <name>` explicitly,
including `crates-io`, so Cargo's configured default cannot change the target.
Check Cargo's registry mapping for that name. A URL cannot redirect Cargo.
Each reviewed plan runs its recorded steps in order until the first failure.
Use `--mark-compromised` only for a direct yank. It conflicts with `--plan`.

**Upgrading scripts.** Remove `--package`, `--api-base`, `--registries` and
`--all-registries` from `yank`, `plan-yank`, `fix-forward`, `remediate` and
`clean` invocations. Each now returns usage error 2 before discovery for
these combinations. A filter could previously hide dependents during
planning or leave every action in scope. `clean` also refuses `--registry`.
Choose an inactive `--state-dir` explicitly and archive the directory first.
A relative path resolves from the workspace root. Cleanup visits the selected
directory and all its immediate subdirectories.

**Graph inputs.** `plan-yank --starting-crate` and `remediate --dry-run`
require the receipt's registry and the original workspace. If the receipt
identifies a Git commit, Shipper must observe it in the selected checkout.
The graph includes the receipt packages and their workspace dependencies,
including intermediate packages absent from a partial receipt. A missing,
duplicate or changed receipt package prevents generation. A prior review
file can still exist after a refusal. Check the exit status before using it.

The receipt does not store dependency edges. Compare the checkout, local
changes, normal and build path dependencies and affected versions with the
original release. Without recorded Git identity the command cannot check
the release commit. Even a matching commit cannot prove a clean tree or
cover dependencies outside the workspace graph.

**Receipt-only operations.** With no starting crate, `plan-yank` reads
receipt order. `fix-forward` uses the same order. A supplied `--registry`
must match the receipt. Neither these operations, cleanup, direct yanks nor
execution of a reviewed plan require an unrelated member to be publishable.
They still need Cargo to locate the workspace and resolve configuration.

Cargo executes in the selected workspace root. Default and relative
`--state-dir` paths resolve from that root, including when `--manifest-path`
selects a workspace from another directory; absolute state paths retain their
meaning. Events and `--mark-compromised` receipt amendments use that same
effective state directory. Explicit plan-file arguments remain paths relative
to the caller unless absolute; guarded remediation still requires the artifact
to be the configured state directory's `remediation-plan.json`.

When `--from-receipt` is omitted, `plan-yank` and `fix-forward` read
`receipt.json` from that same workspace-resolved state directory. An explicit
`--from-receipt` remains relative to the caller unless it is absolute.

### Containment evidence failures

Direct yanks, yank-plan execution and remediation execution take the same
directory-wide lock as publishing for the selected state directory. They
hold it through the Cargo calls and evidence updates. A competing owner
or retained lock record from any workspace key blocks execution before any yank.
Check the holder and preserve the evidence. Read-only plans and dry runs
do not require this ownership.

Use separate state directories for unrelated release evidence. Different
workspace roots sharing an absolute `--state-dir` path share ownership of
that directory; serialization does not make another plan's retained evidence
valid for the current plan. Stop older writers before upgrading a shared
directory; concurrent mixed-version writing is unsupported.

Before starting a yank, Shipper prepares the event-log destination. A requested
`--mark-compromised` amendment also requires a readable receipt for the selected
registry with the matching package entry. A failed preparation returns nonzero
before any Cargo yank.

Preparation cannot guarantee that later writes will succeed. If Cargo runs but
its `PackageYanked` event cannot be appended, Shipper stops the remaining plan
and returns nonzero, including under `--quiet`. The diagnostic distinguishes
Cargo's observed result from missing local evidence. Reconcile registry truth
and retained evidence before any further yank; do not automatically rerun the
command on this error.

If Cargo reports success and its event is recorded but the requested receipt
amendment fails, the command also returns nonzero. Repair the receipt using the
retained event and registry evidence; repeating the yank does not repair the
local marker. The receipt registry and package entry are checked again after the
effect; a receipt replaced for another registry is preserved and not amended.

`yank` and `remediate --execute-plan` support `--format text` only. They reject
`--format json` with usage exit `2` before workspace discovery, evidence writes,
or Cargo. Use [the containment guide](../how-to/remediate-a-compromised-release.md)
to choose between the two JSON plans. The numbered text is review material.
Neither execution command prompts for confirmation.

## Commands at a glance

| Command | What it does | Writes state? |
|---|---|---|
| `shipper plan` | Compute and print the deterministic publish order | No |
| `shipper preflight` | Run safety checks without publishing | Uses a separate session log when publication evidence exists, otherwise appends to the journal |
| `shipper preflight --preflight-only` | Run a standalone assessment | Writes a separate session event log |
| `shipper publish` | Publish missing workspace versions; skip already-published `name@version` pairs | Yes |
| `shipper resume` | Continue from the last persisted state | Yes |
| `shipper rehearse` | Publish the plan to an alternate registry and verify it there | Yes (`rehearsal.json`, events) |
| `shipper status` | Compare local versions to the registry; `--watch` and `--durable` are separate local-evidence modes | No |
| `shipper doctor` | Environment / auth / connectivity diagnostics | No retained state (disposable directory-access probe) |
| `shipper inspect-events` | View the event log | No |
| `shipper inspect-receipt` | View the end-of-run receipt | No |
| `shipper clean` | Clean run evidence in the state directory and every immediate subdirectory. Retain sparse-index data and guard files. | Yes (destructive) |
| `shipper yank` | Yank one version or execute a reviewed plan for one registry | Yes (events; registry-mutating) |
| `shipper plan-yank` | Generate a reverse-topological yank plan from a receipt | No (prints the plan) |
| `shipper fix-forward` | Generate a supersession plan from a receipt marked compromised | No (prints the plan) |
| `shipper remediate` | Generate or execute a receipt-driven remediation plan | Yes (`remediation-plan.json`; `--execute-plan` yanks) |
| `shipper config init` | Create a default `.shipper.toml`; refuse an existing output path | No |
| `shipper config validate` | Validate an existing config | No |
| `shipper completion <shell>` | [Generate and load a shell completion script](../how-to/install-shell-completions.md) | No |
| `shipper ci <platform>` | Print [GitHub Actions steps](../how-to/run-in-github-actions.md) or a [GitLab, CircleCI or Azure release job](../how-to/run-in-ci.md) | No |

`config init` and `config validate` use `.shipper.toml` in the current
directory by default. To work on a separate file, use the same path for
both commands. Shipper creates only the file. Create its parent directory
first if you choose a nested path.

```sh
shipper config init --output "release settings.toml"
shipper config validate --path "release settings.toml"
```

Both commands accept `-q` / `--quiet` to omit the success message.
Initialization still creates the file and refuses to overwrite an existing
path, even with `--force`. Failures exit nonzero and print diagnostics to
stderr, including in quiet mode.

`shipper rehearse` requires the rehearsal catalog entry to have a different
name and a distinct normalized API/index authority from the live target. It
also rejects `crates.io` and every `.crates.io` host regardless of URL path or
port. Use `--registries rehearsal --rehearsal-registry rehearsal` to select an
entry named `rehearsal`; declaring `[[registries.registries]]` alone does not
change the command's selected registry. This is a configured-identity guard, not proof of
DNS, resolved-address, account, namespace, or administrative isolation.

### Output and side effects

Requested reports and generated files printed to the terminal go to stdout.
Diagnostics go to stderr. A successful read or diagnostic report can describe
an unsuccessful release. Check the recorded outcome before acting. Workspace
discovery can ask Cargo to resolve dependencies or update a lockfile even
when Shipper leaves its own evidence unchanged.

If a pipeline closes or its destination fills up, discard the partial
output. Check Shipper's own exit code, even if the last pipeline stage
succeeded. In Bash, `set -o pipefail` helps surface these failures.
A report write failure exits 1 for `doctor`, `plan`, `preflight`, `status`
(including `--durable`), `ci`, `completion`, `plan-yank`, `fix-forward`,
`remediate --dry-run`, `clean` and the config commands. Redirected preflight
reports use plain text. Set a nonempty `NO_COLOR` to disable preflight
verdict colors on a terminal.
Look for the diagnostic on stderr. It can follow a successful local change.

- After `config init`, validate the file at the reported path.
- After `remediate --dry-run`, inspect the saved `remediation-plan.json`.
- After `clean`, inspect the state directory. Files already removed stay
  removed. An inaccessible state directory is an error. Both `clean` and
  `doctor` treat an unresolved directory link as a blocker, even when the
  path ends in a slash.

The `e2e_expanded operator_output` cases exercise these failure paths.

Successful `yank`, `yank --plan` and `remediate --execute-plan` use stderr
for progress and completion. With `--quiet`, both streams can be empty on
success. Check the exit status and the `PackageYanked` events in
`events.jsonl`. After any failure, reconcile the registry before acting.

| Command | Inputs and output | What to check next | Executable coverage in `shipper-cli` |
|---|---|---|---|
| `--version` | No workspace or state. Plain text on stdout even with `--quiet` or `--format json`. | [Include build details](#check-the-installed-version) when reporting a problem. | `e2e_expanded version_output` |
| `doctor` | Tools, configuration and registry probes. Text or JSON. | Resolve missing prerequisites. An owners lookup alone cannot prove publish authority. | `e2e_doctor` |
| `rehearse` | A distinct configured target. Real uploads, a text result and `rehearsal.json`. | Check the selected endpoint, event and rehearsal result before any live run. | `e2e_rehearse` |
| `inspect-events` | Plaintext journal and audit files. Text labels or JSON Lines. | Check the exit status for completeness and consult the journal for publish history. | `e2e_expanded retained_inspection` |
| `inspect-receipt` | A plaintext receipt. Text or one JSON object. | Compare the result and package rows with the journal. A missing receipt cannot rule out an upload. | `e2e_expanded retained_inspection` |
| `clean` | Inactive state directory and its immediate subdirectories. Prints the file actions in text or JSON. | Archive evidence first. `--keep-receipt` also keeps reconciliation. Any current rehearsal receipt becomes history. An active guard, incomplete cleanup or linked evidence file blocks removal. | `e2e_resume clean_cleanup_incomplete` |
| `config init`, `config validate` | A local path. Text confirmation, silent success with `-q`. | Use a new output path, then validate the same file. No checkout required. | `e2e_expanded config` |
| `completion`, `ci` | A shell or CI provider. The script or YAML goes to stdout even in quiet mode. | Review the generated output before installing it. Redirect to a new file to avoid replacing an existing one. | `e2e_expanded completion`, `e2e_publish ci_providers`, `e2e_publish ci_github_actions` |
| `plan-yank`, `fix-forward` | A receipt and workspace. Print review text or JSON without registry changes. | Compare the target, order and versions. A suggested `-next` version is a placeholder. | `e2e_expanded containment_help_examples` |
| `remediate --dry-run` | A receipt, package, version and reason. Writes `remediation-plan.json` and prints text or JSON. | Review that exact file in the selected state directory. | `e2e_expanded remediate_dry_run` |
| `yank`, `remediate --execute-plan` | One registry, exclusive state ownership and approval from the operator. Text only. | A nonzero exit can follow a registry change. Reconcile `events.jsonl` and remote facts before acting. | `e2e_expanded containment_context` |

Run a table entry with `cargo test --locked -p shipper-cli --test <suite> <filter>`,
omitting the filter for a whole suite. The [exit codes](#exit-codes) distinguish
usage errors and partial execution.

### Offline evidence inspection

With an explicit absolute `--state-dir`, `inspect-events` and
`inspect-receipt` read plaintext files without loading Cargo metadata,
configuration or registry state. They report unavailable workspace
correlation on stderr. Relative and default paths still require a workspace.
Use [the archive guide](../how-to/inspect-state-and-receipts.md#inspect-a-downloaded-archive)
for file selection and handling partial output. Only the matching checkout
can supply the plan for `status --durable`.

Both commands return exit code `1` on a failed stdout write, including a
closed pipe or a full destination. The error goes to stderr even with
`--quiet`. Treat any partial output as incomplete. `inspect-receipt` adds
status colors only on a terminal and honors a nonempty `NO_COLOR`.

## Check the installed version

Use `shipper --version` for the package version on one line.
`shipper --version --verbose` also prints the CLI source commit, build
profile and Rust compiler version. A checkout build uses the local Git
revision. A packaged build uses the short commit recorded by Cargo when
available. Incomplete, dirty or unreadable package metadata yields
`unknown`, even if the crate lives inside another Git repository.
These details help reproduce a problem. They do not verify a release.
If stdout cannot accept the version output, the command reports the write
error on stderr and exits with code 1.

## Most-used flags

### Global

Global options can appear before or after the command. Supply each
single-value option once. A wrapper that sets `--manifest-path`, `--config`,
`--state-dir` or a policy option must leave that option out of the forwarded
arguments. Repeating it across the command exits with usage code `2` before
workspace discovery.

- `--package <name>` — repeat to select several workspace members and their
  required workspace dependencies. Shipper combines both sides of the command.
  For example, `shipper --package core-lib plan --package cli` selects the same
  plan as `shipper plan --package core-lib --package cli`. Each selected name
  must be publishable on every requested target.
- `--config <path>` — path to a custom `.shipper.toml`
- `--manifest-path <path>` — path to the workspace `Cargo.toml`
- `--registry <name>` — Cargo registry name (default `crates-io`). Shipper passes
  the selected name explicitly to Cargo for publishing, dry runs, rehearsal
  installs and yanks. Neither `registry.default` nor `CARGO_REGISTRY_DEFAULT`
  can change that selection. Blank names fail during planning.
- `--api-base <url>` — override the API used by Shipper for checks. Cargo
  resolves the upload destination from the registry name and its own
  configuration. Changing this URL alone cannot redirect Cargo. Repeating the
  API for the same target preserves the configured sparse index.
- `--registries <names>` — select a comma-separated list of distinct catalog
  entries. Empty entries and unknown custom names fail before execution. The
  built-in `crates-io` target is also available by name.
- `--all-registries` — select every entry in a nonempty catalog. Omit
  `--registries` and `--registry` when using this flag. For plan, preflight,
  status, doctor, publish and resume, use either a catalog selector or
  single-target options (`--registry`, `--api-base`). Mixing the two fails
  even when the flags appear on opposite sides of the command. Specify each
  destination option only once, including `--rehearsal-registry`.
- `--state-dir <path>` — directory for `.shipper/` state
- `--format <text|json>` — output format for structured commands
- `--verbose`, `-q/--quiet` — verbosity controls

### Publish safety

- `--policy <safe|balanced|fast>` — verification posture
- `--readiness-method <api|index|both>` — [visibility checks](../readiness.md) after upload. With readiness enabled, `index` and `both` also check the index alongside the API before pending or retryable uploads.
- `--max-attempts <N>` — cumulative retry ceiling per crate across the initial
  publish and later resume segments (default 6). A resume whose retained
  attempt count already meets the requested ceiling is rejected before state,
  events, a Cargo publish attempt, or registry traffic changes; the diagnostic
  reports the minimum larger ceiling that can permit another attempt, or stops
  for investigation if the supported ceiling range is exhausted.
- `--base-delay <duration>` sets the starting delay. `--max-delay <duration>`
  caps the calculated delay before jitter and registry guidance.
- `--retry-jitter <fraction>` controls how much to randomize the retry delay.
  Use a finite number from `0.0` (no variation) through `1.0` (up to 100% either way).
  The [retry settings](../configuration.md#retry) in the file must also be valid.
- `--readiness-timeout <duration>` and `--readiness-poll <duration>` control
  registry visibility waits. Legacy `--verify-timeout` and `--verify-poll`
  still parse but have no effect on this wait.
- `--rehearsal-registry <name>` normally requires a passing receipt for
  that plan and registry. Run [the rehearsal](../how-to/rehearse-against-an-alt-registry.md)
  separately. Preserve `rehearsal.json` and `events.jsonl` together. With
  rehearsal events present, the latest run must be complete and agree with
  the receipt. A later interrupted run invalidates an earlier pass. Use
  regular files for both artifacts. When selecting multiple live registries,
  provide matching evidence in each registry's state directory. The CLI
  checks all required rehearsals before starting the first target.
- `--smoke-install <crate>` on `rehearse` asks Cargo to install a binary
  package from staging after all uploads. Before starting, [configure the
  staging index](../how-to/rehearse-against-an-alt-registry.md#configure-the-two-targets)
  in Cargo home or the environment. This install ignores workspace Cargo
  configuration. Use the package name even when its executable has a
  different name. The CLI stops before uploads if the package is absent
  from the plan or has no binary target. Cargo must install at least one
  matching executable. Shipper does not run it.
  On `publish` or `resume` the same option requires a passing v2 rehearsal
  receipt and matching install evidence in the latest journal. A v1
  receipt can still establish a basic rehearsal. The option requires a rehearsal
  registry and conflicts with `--skip-rehearsal`. No live install runs.
- `--skip-rehearsal` explicitly bypasses the receipt check. It does not create
  a passing receipt. The bypass warning goes to stderr in ordinary text mode.
  `--quiet` and JSON execution suppress it. Check the invocation and retained
  evidence before relying on a rehearsal.

### Preflight

- `--verify-mode <workspace|package|none>` — dry-run granularity
- `--preflight-only` — record the assessment in a separate
  `preflight-only-<session>.events.jsonl` file. Use this for a standalone
  check before a fresh run. The generated GitHub Actions publish step
  stops if it finds an existing `events.jsonl`.
- `--allow-dirty` — permit a dirty git working tree
- `--skip-ownership-check` — skip the public owners query. If you also
  select `--strict-ownership` under `safe`, you still need a registry token.
- `--strict-ownership` — under `safe`, require a registry token and fail
  preflight if an applicable owners query fails. The `balanced` and `fast`
  policies disable both checks.

A successful owners query can leave `ownership_verified` false and
`finishability` at `not_proven`, even when the command exits 0. Check the
[preflight report](../preflight.md#7-ownership-verification) and confirm
publish permission separately.

### Resume

If `state.json` is missing, preserve the evidence directory. A retained
execution event, receipt or reconciliation report can outlive the state
file. Run `shipper status --durable` against the same directory and recover
the matching checkpoint before retrying. A missing receipt alone does not
mean that no upload occurred. Check `shipper inspect-events` for attempts.

For multiple registries, inspect each directory separately. Keep the original
checkout and package selection. Use a configuration with a single
`[registry]` matching the target's name, API, index and policy. The singular
`--registry` flag alone does not load these settings from the catalog.
For example, for a run with `--state-dir release` and a target named
`private-reg`, use its matching configuration file.

```sh
shipper status --durable --config private-reg.toml \
  --registry private-reg --state-dir release/private-reg --format json
```

Read `outcome.status` and the next action even on exit 0. An empty directory
for one target says nothing about the other targets.

- `--force-resume` — allow a different plan ID on the same registry. The saved Cargo registry name, API base and effective index must still match. This override can cause duplicate publish attempts.
- `--resume-from <crate>` — select where resume begins. Sequential mode starts
  at the named package and continues through later plan entries. Parallel mode
  selects the target's whole dependency level and later levels, so an earlier
  same-level sibling can block retry-budget admission.

`--resume-from` changes the execution scope, not the meaning of release success.
Completion still covers the entire release plan. If an earlier package remains
pending, failed, uploaded, or ambiguous, an otherwise completed invocation returns
`partial_failure` (exit `2`) and retains that package's recovery posture. Omitting
an earlier package does not check its registry visibility or authorize a retry.
An earlier package with retained published or skipped evidence can contribute to
whole-plan success without being executed again.

A confirmed absence with a retained retry has an additional constraint.
Shipper refuses a scope that would leave this recovery behind, including
a changed plan supplied with `--force-resume`. Restore the original plan,
remove `--resume-from` and check that the attempt limit covers the next try.
A refused scope leaves the journal and receipt untouched.

A changed plan must keep every unfinished package from the saved state.
For a completed version removed from the plan, Shipper records a resume
skip and keeps the earlier history. On an admitted change it updates the
state projection and any verified reconciliation report to match. Earlier
attempts still count. A previous receipt for unfinished work moves to
[receipt history](state-files.md#receipt-history) before the next run starts.

When pending or retryable work was omitted by `--resume-from`, publish and resume
guidance identifies the first omitted unfinished package and tells you to remove
`--resume-from` from the next resume invocation. Keep the same workspace,
manifest, configuration, registry, and state directory while expanding the scope
to include that work. Reconciliation, uploaded-package visibility, and permanent
failure blockers still take precedence over a recommendation to resume.

The receipt's `packages` remain the packages handled by this invocation; Shipper
does not fabricate receipt entries, attempt history, or timestamps for an omitted
prefix. Human output identifies those omitted packages and their durable states.
The publish/resume JSON envelope's package rows and counts cover the full plan,
while its nested `receipt.packages` preserves the invocation scope. Completion
progress and webhook totals also use the full plan. Durable status rejects a
success claim if any planned package lacks successful terminal evidence.

Runtime finalization checks receipt membership against the invocation's selected
scope. Historical events do not record that selection: the same terminal-skip
event can describe an omitted predecessor or a selected package. Durable status
therefore cannot detect every deletion of a leading selected receipt entry. It
rejects an entirely empty receipt for a nonempty plan and still requires
whole-plan completion evidence.

When every package in a matching, nonempty plan is already published or
skipped, the engine can finalize the run without resolving registry hosts.
A repeat `resume` still checks the workspace and retained evidence, writes
skip events and a new receipt, and can send configured notifications. Use
`status --durable` for read-only inspection. A package awaiting visibility
still needs a registry connection, even after Cargo reports a successful upload.

Completed resume output ends with one typed operator outcome. Human output
renders `Result`, `Safe to resume`, `Next`, and retained `Evidence`; JSON adds
the same object at `shipper.resume.v1.outcome` while preserving the existing
top-level fields. Ambiguous registry truth stops for reconciliation, uploaded
work waits for registry visibility, permanent failures require repair, and
only durable pending or retryable work recommends resume. A completed
success can report `safe_to_resume.value = true` with `none_complete`.
There is no remaining work. Retain the evidence and stop.

With multiple registries, `shipper resume --format json` writes one JSON
document per completed target to stdout, in order. Read it as a stream of
JSON values. A later refusal can leave earlier documents on stdout.

For an error returned by the resume engine, parse stderr as one
`shipper.resume.error.v1` document. It contains no receipt or progress
banners. Check `category`, `safe_to_resume.value`, `next_action` and
`evidence`. Earlier argument, configuration and planning failures can use
text. Check the exit code even if stdout or stderr is unavailable.

| Category | Recovery decision |
|---|---|
| `no_state` | Check the selected workspace, registry and state directory. Another target may have published. |
| `state_conflict` | Preserve the directory. Check the original plan, lock, state, journal and any required rehearsal. |
| `cleanup_incomplete` | Confirm the publisher and its children have stopped before repair. |
| `interrupted` | Check durable status with the same inputs before continuing. |
| `registry_unreachable`, `ambiguous`, `resume_failed` | Restore visibility and compare the registry with retained evidence. An upload may already have succeeded. |
| `recoverable_stop` | The registry confirmed absence after an attempt. Only matching state, events and reconciliation permit a controlled resume. |
| `retry_budget_exhausted` | This invocation could not start another attempt. Check the cumulative ceiling below. |
| `report_failed` | Execution returned a receipt. [Check the saved result](../failure-modes.md#recover-from-a-lost-report). |

The human diagnostic gives the same safety decision and next action. A
commandless action requires a decision using the original release inputs.
Never treat a missing state file or an error as permission to publish.

JSON publish and resume still send configured webhooks. They suppress
background delivery warnings on stderr. Check the receiver and the
[webhook delivery summary](webhook-delivery.md) in the target's state
directory. A missing acknowledgment never warrants another package upload.

A controlled NotPublished stop can remain safe to resume while a particular
resume invocation is rejected because its cumulative `--max-attempts` ceiling
is exhausted. Human stderr reports the package and current, requested, and
minimum usable attempt counts. JSON stderr emits the same fields in
`shipper.resume.error.v1`, with `safe_to_resume`, a typed next action, and the
unchanged retained evidence paths. Check that evidence before increasing
the ceiling. A rejected command preserves the controlled stop. Conflicting
upload records or a plan that omits unfinished work block retry advice.
Resolve the conflict or restore the original plan before trying again.

Resume's plan guard compares the stored and recomputed `plan_id`. That ID is a
hash of the registry API base and ordered package names/versions. It does not
prove source bytes, workspace path, or run identity; restore and independently
verify the intended checkout before recovery.

### Status modes

The three status modes have independent contracts:

| Mode | Reads | Schema | Live publication-status probes |
|---|---|---|---|
| `shipper status` | workspace plan and registry observations | `shipper.status.v1` | yes |
| `shipper status --watch` | local state and events | `shipper.status.watch.v1` | no |
| `shipper status --durable` | local events/state/receipt/reconciliation plus lock evidence | `shipper.status.durable.v1` | no |

`--watch` and `--durable` conflict. Durable mode also rejects the multi-registry
selectors because it must not guess which segregated state directory represents
the run. Use the [matching single-registry configuration and state directory](../how-to/run-in-github-actions.md#exit-codes).
The singular `--registry` flag changes the name without looking up endpoints
in the multi-registry list. All three modes run Cargo metadata during discovery.
Durable status reports one of `no_evidence`, `terminal`, `interrupted`,
`ambiguous`, `identity_mismatch`, `live`, `unknown`, or
`evidence_disagreement`. Check `outcome.safe_to_resume.value` and
`outcome.next_action.kind` together. A `terminal` result describes a finalized
invocation. A partial failure can still have pending work. An unfinished run
needs evidence that its publisher has stopped before status can recommend
resume. Each package must have evidence compatible with its next operation.
A retry that requires a controlled stop must retain its matching stop marker.
Durable status reads this evidence without acquiring
writer ownership or changing the retained files. If Shipper cannot load the
run evidence, such as a malformed events file, it exits with code `1`,
leaves stdout empty and writes a diagnostic to stderr. A malformed lock
record alone leaves publisher liveness uncertain. For an otherwise consistent
unfinished run, durable status returns `unknown` and recommends
`inspect_events`. Confirm the publisher has stopped before resuming.

If Cargo accepted an upload and the registry has yet to show the version,
the publish summary can report `wait_for_registry`. With matching upload
evidence, `status --durable` can then recommend `resume`. For that package
Shipper checks visibility and preserves the original Cargo attempt. It
does not submit it again. A missing version or an unavailable registry
leaves the upload pending verification. Other packages can still need a
first upload or a retry. Check the whole plan before resuming with the
original manifest, registry and state directory.

An `Uploaded` state alone cannot prove Cargo accepted the upload. Neither
an older acceptance nor a resume marker that repeats a saved decision
can settle a newer attempt. Proof that Cargo never started applies only
to the named attempt. An ambiguous upload needs a conclusive registry
result before a retry. Once a journal contains current-format events, a
later attempt without a retry limit cannot claim the historical format.
Keep the original files and investigate these conflicts before retrying.

Shipper also withholds resume advice for unfinished packages outside
the plan, conflicting identities, or an unfinished run whose publisher
may still be live. Encrypted evidence is
available for [inspection only](state-files.md). Preserve the encrypted
files and use a workflow that meets your encryption requirements.

Durable status checks each crate version’s ordered reconciliation outcomes
against the event log.
The last appended outcome for each `name@version` determines whether that
version still has an unresolved `still_unknown` result. A later `published`
or `not_published` for the same version resolves that uncertainty. Preserve
the earlier records. An unresolved outcome for another crate or version
still requires reconciliation. A mismatched package identity or an operator
action that contradicts its recorded outcome yields `evidence_disagreement`.

### Parallel

- `--parallel`, `--max-concurrent <N>` — parallelize within dependency levels
- `--per-package-timeout <duration>` — per-package timeout in parallel mode

## Policy matrix

| Policy | Preflight dry run | Ownership checks | Readiness polling |
|---|---|---|---|
| `safe` (default) | Configured verify mode | Enabled unless explicitly skipped | Configured method if enabled |
| `balanced` | Configured verify mode | Skipped | Configured method if enabled |
| `fast` | Skipped | Skipped | Disabled |

Verification defaults to `workspace`. Readiness defaults to `api`. Choosing
`safe` alone does not select `both` or require strict ownership. Choose
`--readiness-method both` and `--strict-ownership` explicitly when required.
`--no-verify` skips dry-run verification and `--no-readiness` disables polling.

## Shared operator outcome vocabulary

Each primary command owns its typed outcome and compatibility-frozen fields.
Where a command supports both human and JSON output, the two views preserve the
same command-owned decision without implying one uniform cross-command schema.
Depending on what that command can actually establish, the outcome may carry:

- a typed result/status;
- failure class or finishability where the command can establish it;
- `safe_to_rerun` or `safe_to_resume`, including the reason rather than a bare
  Boolean;
- one typed next action and its reason;
- plan/package/registry identity that the command actually observed; and
- paths to evidence the command actually retained.

`doctor` summarizes passed, failed, skipped, and unknown checks, then chooses a
reason-bearing next action. Its state-directory check rejects files and blocking
parent components, reports missing or unobservable paths as unproven, and tests
effective access only in an existing directory. See
[state-path diagnostics](state-files.md#doctor-state-path-diagnostics) for the
probe and JSON observations. `preflight` reports `PROVEN`, `NOT PROVEN`, or
`FAILED`; no label alone authorizes a live publish, so follow its typed next
action and the release-authority process. `publish`, `resume`, and durable
status render their human guidance from the same private outcome object used by
their JSON envelope. Non-watch status deliberately does not claim durable
evidence or rerun safety; plan likewise cannot invent execution evidence.
Human/JSON parity is semantic within each command, not byte-for-byte prose
identity or a shared wire shape.

## Exit codes

For canonical command-level behavior, `shipper --help` remains authoritative.
The table below documents the stable CI contract surfaces for idempotent
workspace publishing and recovery.

| Command | Scenario | Exit |
|---|---|---:|
| `shipper` | No subcommand, first-run guidance only | `2` |
| `shipper publish` | All package versions already exist | `0` |
| `shipper publish` | Mixed skipped-existing and successful publishes | `0` |
| `shipper publish` | Finalized permanent failure | `2` |
| `shipper publish` | Finalized retry budget exhaustion | `2` |
| `shipper publish` | Controlled `NotPublished` stop before finalization | `1` |
| `shipper publish` | Ambiguous cargo result reconciled to published | `0` |
| `shipper publish` | Ambiguous cargo result remains `StillUnknown` before receipt finalization | `1` |
| `shipper resume` | All packages already terminal | `0` |
| `shipper resume` | Plan/state mismatch | `1` unless the mismatch permits an explicit override |
| `shipper publish`, `resume`, `rehearse` | Failed to deliver a final report, including after a successful upload | `1` |
| `shipper status` | Mixed registry state read succeeds | `0` |
| `shipper status` | Registry/query failure | `1` |
| `shipper status --durable` | Valid local evidence posture, including fail-closed classified outcomes | `0` |
| `shipper status --durable` | Cannot load run evidence, such as an invalid events file | `1` |

With no command, `shipper` writes a short getting-started guide to stderr
and exits 2. A disconnected diagnostic stream preserves that status.
It also leaves `inspect-events` and `inspect-receipt` free to return
their reports on stdout. Check the exit code for incomplete output.

Non-watch `status` is a read-only registry observation. Its additive
`shipper.status.v1.outcome` reports `all_published`, `partially_published`,
`not_published`, or `no_publishable_packages`, states that no publication was
performed, and provides one commandless `none_complete`, `preflight`, or
`plan` posture. Human output renders the same Result and Next reason after the
existing plan and package lines. Because this command does not load durable
run evidence, it does not claim that publish or resume is safe and does not
invent state, event, or receipt evidence. Registry/query failures keep their
existing non-zero error path and do not emit a completed outcome.
Package observations are planned separately for each effective registry, so a
crate restricted with Cargo's `package.publish` allowlist is queried only for
registries that may receive it. Each registry row carries its authoritative
`plan_id`; the legacy top-level `plan_id` identifies the first effective
registry and remains in its existing field position. Consequently,
`all_published` means every registry-eligible selected version is visible in
its effective target registry or registries; it does not claim that ineligible
packages were queried everywhere.

### The publish / resume exit vocabulary

Read the exit code together with the current invocation's output.

| Code | Meaning | What CI should do |
|---:|---|---|
| `0` | All targeted packages were published or skipped | Check that the intended plan and targets ran |
| `1` | Operational error, including a controlled stop or a lost report after finalization | Inspect the error, state and events before choosing any recovery action |
| `2` | Reported `partial_failure` or a usage error | Distinguish the two from current output and follow the evidence for each target |

A finalized plan with any unfinished package reports `partial_failure`,
even if every package failed. The current finalizer never emits
`complete_failure`. Clap can return `2` for invalid arguments without
running the engine. Bare `shipper` also returns `2` after printing first-run
guidance. Files from an earlier invocation can still exist.

In `shipper.publish.v1`, the `outcome` field reflects full-plan progress and
receipt membership. Terminal success is `none_complete`,
retryable unfinished work is `resume`, permanent failure is
`resolve_blockers`, an uploaded package awaiting visibility is
`wait_for_registry`, and an ambiguous outcome whose registry truth remains
unknown is `reconcile` without a fabricated command. Human output renders
`Result`, `Safe to rerun`, `Next`, and `Evidence` from that same typed outcome.

Exit-1 failures while building the `publish` plan or returned by the publish
engine before receipt finalization do not emit a partial `shipper.publish.v1`
document. With `--format json`, those two wrapped boundaries write a
`shipper.publish.error.v1` envelope to stderr and emit no result on stdout
for that target. A generic early error has a redacted category and summary,
`safe_to_rerun.value: null`, no command and an empty evidence list.
Admission conflicts, interruption and cleanup holds can instead report
`false` and identify retained evidence. Human output includes the redacted
error chain and recovery guidance. Configuration and option errors outside
these boundaries keep their existing error output.

`StillUnknown` also has an evidence-backed recovery posture. Although the engine stops before finalizing a receipt, it has already
persisted authoritative reconciliation evidence. Structured output therefore
emits one uncontaminated `shipper.publish.error.v1` document with category
`ambiguous`, `safe_to_rerun.value: false`, a commandless `reconcile` action,
and the resolved `state.json`, `events.jsonl`, and `reconciliation.json` paths.
Human output derives the same posture from that evidence. No receipt is
claimed, and exit code `1` is unchanged.

A controlled `NotPublished` retry-budget stop has its own early-error
posture. It emits category `recoverable_stop`, retains the same
three evidence paths, and keeps `safe_to_rerun.value: false` with the reason
`do not rerun publish; retained evidence authorizes controlled resume`.
Only when the complete retained state, event, and reconciliation evidence is
consistent does its commandless next action become `resume`; this does not
authorize a direct `publish` rerun. If that evidence is missing, malformed,
incomplete, or inconsistent, the next action is `inspect_events` and recovery
safety remains unproven. A controlled stop exits `1` without finalizing
a receipt for the affected registry.

For completed JSON results, check `outcome.safe_to_rerun.value` (publish)
or `outcome.safe_to_resume.value` (resume) and `outcome.next_action`. The
legacy top-level `safe_to_resume` can be true even while an upload awaits
visibility. Follow the typed `wait_for_registry` action in that case.
Early error envelopes expose their own top-level guidance. Inspect the
referenced evidence before retrying. An exit code alone cannot authorize
another upload. Keep the same registry, state directory and readiness
settings, including any explicit `--readiness-method`.

The default state directory is `<workspace_root>/.shipper/`, relative to the
workspace selected by `--manifest-path`. An absolute `--state-dir` selects a
different location. With multiple registries, inspect each
`<state_dir>/<registry-name>/` subdirectory. When all targets finalize, the exit
code reflects the worst result. Shipper emits each registry's output as it
finishes. A later error can exit `1` after an earlier registry has already
produced stdout and a receipt. Check each registry before resuming.

### If the final report cannot be written

A closed pipe or full destination can cause exit 1 **after uploads**. Keep
the state directory, discard incomplete output and check the registry.
A reporting failure changes neither a saved receipt nor the upload history.
If stderr was redirected to the same broken pipe, there may be no diagnostic.

- When execution returns a receipt but writing the report fails,
  `publish --format json` and `resume --format json` send an error envelope
  to stderr with category `report_failed`. The safety flag is false. The
  diagnostic identifies the registry, recorded result and evidence paths.
  Treat `status: failed` as the command status. Compare the receipt with
  the registry to determine which packages are visible.
- With multiple targets, earlier documents can be complete and the last
  one truncated. Shipper stops before starting the next target. In text
  mode a failed registry heading stops *before* that target runs.
- For `rehearse`, check `rehearsal.json`, `events.jsonl` and staging.
  A skipped rehearsal produces no new receipt.

See [recover from a lost report](../failure-modes.md#recover-from-a-lost-report).

## See also

- [Tutorial: First publish](../tutorials/first-publish.md)
- [How-to: Run in GitHub Actions](../how-to/run-in-github-actions.md)
- [`.shipper.toml` reference](../configuration.md)
- [Failure modes](../failure-modes.md)
