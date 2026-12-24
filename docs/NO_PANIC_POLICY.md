# No-Panic Policy

Run the release check from the workspace root before opening a PR. The
[release workflow](../.github/workflows/release.yml) runs it in blocking
mode. The [baseline](../policy/no-panic-baseline.json) is frozen. A new
group of findings or a higher count in any group blocks the check.

## Commands

```sh
cargo xtask no-panic check --mode blocking
```

The default mode is blocking. Read the terminal output and
`target/policy/no-panic-report.json`. A completed scan writes the report
even when a finding blocks the command. Look at `summary.files_scanned`
and `summary.production_sites` for the size of the scan and the number of
matching sites before grouping. The counts in the baseline describe its
last generation.

For an advisory report, run one of the following commands.

```sh
cargo xtask no-panic check --mode advisory
cargo xtask policy-report
```

Advisory mode reports violations and exits successfully on a complete
scan. Both modes fail if Git cannot list the sources, the selection is
empty, or any selected file cannot be read or parsed. The baseline must
use schema `1.0` and include an `entries` list with one positive count
per unique group. Fix the input and rerun.
An earlier report can remain on disk after an incomplete scan.

## Investigate a finding

1. Follow `path:line` in the output to the first current match in the
   group. In JSON, `first_line` gives that location. For new groups, `count`
   gives the number of matches. For count changes, compare `baseline` and
   `current`. Check every occurrence of the snippet. A later occurrence
   can be the one that changed.
2. Prefer a checked operation and an explicit error where the input can
   be invalid. For a fixed-size array, a pattern can express its layout.
   Preserve the original error, recovery and evidence behavior.
3. Add a regression test for the boundary. Run the affected crate tests
   and the blocking command again.

A match calls for inspection. It does not establish that a runtime panic
was reproduced. An invariant comment cannot exempt a production
`expect` or `unreachable!`. Keep test helpers under the project's
test-only conventions. Moving production code into an excluded path
would hide the finding.

## Scope

Git supplies tracked paths under each `crates/*/src/` directory. The
scanner reads their current working-tree contents. Stage new files and
both sides of renames before checking. This command shows the candidate
paths before test exclusions, including `src/lib.rs`, `src/main.rs`,
sibling modules and nested modules.

```sh
git ls-files -- ':(glob)crates/*/src/**/*.rs'
```

- Directories named `tests`, `benches` or `examples` and files named
  `tests.rs` or ending in `_tests.rs` are excluded. The scanner parses
  files independently. A `#[cfg(test)]` on an external module declaration
  does not classify the separate file.
- The visitor skips findings inside test-only modules, implementations
  and functions, including `#[test]`, `#[bench]` and `#[cfg(test)]`.
  `all(unix, test)` requires a test build. `any(test, feature = "x")`
  can also run in production and stays in scope.
- The private `xtask` crate, build scripts outside `src`, untracked
  files and dependency sources are outside this check.

## Panic-Family Shapes Tracked

| Family | Syntax |
|---|---|
| `unwrap`, `expect` | Method calls named `.unwrap()` or `.expect(...)` |
| `panic` | `panic!`, `panic_any!` and direct path calls ending in `panic_any(...)` |
| `unreachable`, `todo`, `unimplemented` | Corresponding macro invocations, including statements |
| `index` | Index and range expressions such as `values[i]` and `bytes[..end]`, even for fixed-size arrays |

The [implementation](../xtask/src/no_panic.rs) uses Rust syntax from
`syn`. It does not expand macros, inspect their argument tokens, resolve
aliases, infer types or prove bounds. A call inside `vec![...]` can be
invisible. Methods such as `unwrap_or_else` are distinct from `unwrap`.
A passing check covers the syntax above and cannot guarantee panic-free
execution.

## Matching Key

Each group combines the source path, family, selector kind, callee and
trimmed source snippet. The checker compares the number of occurrences
of each group with its recorded count. Identical snippets can share a
group. Line numbers help locate code and do not determine identity.
Resolving one group cannot offset a new group or a count increase
elsewhere.

## Baseline maintenance

`cargo xtask no-panic baseline` rewrites the tracked JSON file. Reserve
it for a reviewed reduction in existing findings. It checks the same scan
against the current baseline before writing and refuses new groups or
count increases. A missing baseline can be initialized only from a clean
scan. Review the diff and rerun the blocking check after a refresh.

Reviewers should compare the baseline to the base branch as well. The
command reads the local file, so it cannot detect an unreviewed manual
increase in that file.

## Critical paths

Pay particular attention to the [publish engine](../crates/shipper-core/src/engine/),
[reconciliation](../crates/shipper-core/src/engine/reconcile.rs),
[state and events](../crates/shipper-core/src/state/),
[registry checks](../crates/shipper-registry/),
[output sanitization](../crates/shipper-output-sanitizer/) and
[encrypted state](../crates/shipper-encrypt/).
