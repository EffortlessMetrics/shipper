# Allowlist review on 20 December 2026

This record covers [the audit in #618](https://github.com/EffortlessMetrics/shipper-swarm/pull/618).
The [CI guide](../ci/test-evidence-lanes.md) describes the subsequent
move to GitHub-hosted runners. That change retired the routing script
and its file entry.

Of 99 entries across seven ledgers, 74 were past their review date.
We reviewed the matching files, commands and workflow permissions,
preserved the owners and original creation dates, and left the 25 current
entries unchanged. Release approval remains separate.

| Ledger | Reviewed | Total | Evidence and decision |
|---|---:|---:|---|
| [General files](../../policy/non-rust-allowlist.toml) | 50 | 68 | Compared the Git inventory with each selector. Narrowed broad patterns and separated plans by owner. Checked active instructions, examples, tooling and historical records. |
| [Generated files](../../policy/generated-allowlist.toml) | 3 | 3 | Found 819 Insta snapshots, two ripr badges and one no-panic baseline. Scoped the patterns to the tracked generators and replaced bulk snapshot acceptance with generation followed by individual review. |
| [Executables](../../policy/executable-allowlist.toml) | 1 | 2 | Checked the executable bit and both workflow callers. The Bash wrapper runs the Python runner guard and its fixtures. The embedding check was already current. |
| [Dependencies](../../policy/dependency-surface-allowlist.toml) | 5 | 7 | Inspected 17 files under the five due entries, including the root manifest and lock, 13 public manifests, xtask and fuzz. The two standalone embedding files were already current. |
| [Workflows](../../policy/workflow-allowlist.toml) | 11 | 13 | Checked ten due workflows and Dependabot. Reviewed the triggers, runners, checkout, actions, permissions, artifacts and profile references across all twelve workflows. |
| [Processes](../../policy/process-allowlist.toml) | 2 | 4 | Compared CI and release profiles with the commands and helper scripts. The native and cross-run recovery profiles were already current. |
| [Network](../../policy/network-allowlist.toml) | 2 | 2 | Reviewed literal HTTP(S) hosts and the roles of GitHub, Rust distribution, crates.io and Codecov. Kept the allowed endpoints and checked subdomain boundaries. |

## What changed

- The general ledger now covers TOML policy files. The generated ledger
  alone owns the no-panic JSON. The plan index, template and two 0.5.0 plans
  have a separate selector from the twelve historical and lane plans.
  The build-readiness audit retains its named owner. The Git inventory
  matches exactly one file selector per tracked non-Rust path.
- The reviewed templates include GitLab alongside Azure, CircleCI and
  GitHub. Cargo and nextest settings, logo formats, archived Factory records,
  Changie files and regression inputs have narrower selectors. Check actual
  matches when adding a pattern. In the current matcher `*` can span a
  directory separator.
- At review time the Rust route looked for an idle CX43, CPX42, then CX53.
  Trusted hosted fallback included degraded routing and lack of capacity.
  The required result checked the selected producer. Both workflow linters,
  source guards, normalization tests and the rejection fixtures for manual
  full CI and interruption routing passed.
- All ten release jobs require `EffortlessMetrics/shipper`. Only the publish,
  rehearse and resume jobs request OIDC. Only `create-release` requests
  repository contents write access. This review changed no workflow, command
  list, endpoint list, enforcement mode, exception or protected environment.

## Verification and limits

The [full policy sequence](../POLICY_ALLOWLISTS.md#full-policy-report)
and the [strict checks](../POLICY_ALLOWLISTS.md#review-due-entries) reported
no outstanding entries after review. The proposal command found no unlisted
paths. The workspace tests ran with snapshot updates disabled. We checked
the existing baseline and badge definitions without regenerating artifacts.

The workspace, embedding and local fuzz resolutions each contained Jiff
and Awhile after the [timestamp and duration migrations](../release/0.5.0-migration.md#use-jiff-for-timestamps).
Cargo Audit 0.23.0 with warnings denied found no warnings or vulnerabilities
against RustSec revision [`c5d0516f`](https://github.com/RustSec/advisory-db/commit/c5d0516f42507460e57f18636b3dccc07e4344cb).
Repeat the audit with current data when dependencies or advisories change.

The static scans recognize selected shell commands and literal HTTP(S)
hosts. Review tools invoked through Cargo, installed actions and scripts
separately. For example, the runner guard verifies the jactionlint download
and runs the local source guard. The coverage workflow uploads to Codecov
only with a report and a configured token. The release workflow uses
`gh` for reads and a separate action to create the release. This source
review cannot attest to runtime traffic or production credentials.

## Next reviews at the time of the audit

- **20 March 2027** covers 55 entries after 90 days. These include CI and
  release workflows, profiles, dependencies, generated outputs, executable
  scripts, security guidance, active automation and maintainer tooling.
- **20 June 2027** covers 19 entries after six calendar months. These cover
  general documentation, historical plans and release records, artwork,
  specifications and saved regression cases.

Other entries keep their independent schedules. The earliest of those is
28 January 2027. Recheck a changed surface when it changes, even if its
next scheduled date is later.
