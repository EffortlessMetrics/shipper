# Understanding `finishability` — especially `not_proven`

`shipper preflight` reports what it could establish about the selected release
inputs without uploading packages. A completed assessment can exit zero with
any of the three verdicts. The verdict and the named evidence govern the next
decision; command success alone is not publication approval.

## The three states

| Verdict | Meaning |
|---|---|
| `proven` | Required checks have supporting proof and no check failed. This is not a release authorization or a guarantee of a later registry result. |
| `not_proven` | No completed check established failure, but at least one required proof is absent. |
| `failed` | A completed check found a blocker, such as a failed Cargo dry run. |

Prerequisite errors, including Git or strict-credential/query errors, can stop
the command before a complete report exists. A CI gate must reject command
errors, malformed output and mismatched plan identities as well as an
unaccepted verdict.

## A successful owners query does not prove publishing authority

The crates.io owners endpoint is public metadata. Reading it successfully does
not identify the presented token's actor or scopes. Existing membership,
token presence, trusted-publisher registration, successful token minting and
authority to publish every selected crate are separate facts.

The report therefore separates `owners_query_status` from
`ownership_verified`. A query may be `passed` while authority stays unverified.
Empty and unrelated owner lists do not justify a positive authority claim.
Strict mode requires a usable credential and rejects query errors; it does not
change what the public endpoint can prove. Current public-owners preflights
remain `not_proven` even when all their queries and dry runs succeed.

## A skipped check is not an executed pass

`dry_run_status` records `passed`, `failed`, `skipped`, `not_applicable` or
`unknown`. Missing historical evidence is `unknown`. The compatibility
`dry_run_passed` field is true only when the check actually passed.

Policies that skip verification can be useful for an explicitly chosen
operation, but they cannot manufacture evidence for a release gate that
requires verification. A failed dry run remains `failed` even when another
prerequisite is unknown.

## First publication remains an explicit decision

A new crate has no existing owners record. A successful local dry run and a
registry observation that the version is absent do not prove first-publication
authority. The honest result is `not_proven`.

When **every** selected package is new and its dry run actually passed, the
typed next action allows deliberate review and confirmation of a first
publication or alternate-registry rehearsal. Preserve the same manifest,
packages, configuration, registry and state-directory selection. Settle the
release authorization and credential registration before an irreversible
operation. A mixed selection or skipped verification does not satisfy this
special case.

An alternate-registry rehearsal adds evidence about that rehearsal. It does
not prove production credential scope or future crates.io visibility, and it
does not silently upgrade `not_proven` to `proven`.

## Existing-crate gaps and release policy

For an existing crate, inspect the named missing proof. Correct real credential
or query errors and rerun the same preflight. Repeating a successful public
owners query cannot establish a token scope that the endpoint does not expose.

The [canonical Actions example](../how-to/run-in-github-actions.md#minimal-workflow)
requires `proven` by default. A release owner can separately review the narrow
`public_owners_unverified` policy for existing crates. It accepts only the
specific ownership gap with actual passed owners queries and workspace dry
runs, a detected token, and matching plan/package identities. It rejects new
crates, published versions, skipped or missing verification, unrelated gaps and
all failures. This policy accepts a stated limitation; it does not change the
report's verdict or claim the missing proof exists.

Shipper's own release binds that policy to its approved source and protected
release record. A report cannot approve itself. See the
[release runbook](../release-runbook.md#6-prove-the-release-authority).

## Reading the next action

| Observation | Action |
|---|---|
| Required prerequisites proved | Complete the separate release approval before an operation. |
| All packages new and actual dry runs passed | Review the first-publication limitation, rehearse where appropriate, and obtain authorization. |
| Existing-crate authority unknown | Investigate the named gap and use only an explicitly approved release policy. |
| Verification skipped or missing | Run the required check; do not count the skip as success. |
| A check failed or the command errored | Fix the blocker and repeat the selected assessment. |

The CLI serializes this distinction in `shipper.preflight.v1.outcome` and
renders the same typed next action in human output. It intentionally omits an
executable command when reconstructing one would lose manifest, package,
configuration, registry or rehearsal selection.

## See also

- [MISSION.md](../../MISSION.md) — publishing that is safe to start and rerun
- [Why three states](why-shipper.md#why-finishability-has-three-states)
- [Preflight checks](../preflight.md) — check scope, factual statuses and CI integration
- [Alternate-registry rehearsal](../how-to/rehearse-against-an-alt-registry.md)
