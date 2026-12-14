"""Read the repository's static runner declarations and direct Rust layer imports.

Workflow syntax belongs to actionlint. This check covers the literal label
forms used here, not expression evaluation or arbitrary YAML. Likewise the
layer rule checks explicit use paths, not a complete Rust import graph.
"""
import argparse
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory


FORBIDDEN = {
    "ops": ("engine", "plan", "state", "runtime"),
    "runtime": ("engine", "plan", "state"),
    "state": ("engine", "plan"),
    "plan": ("engine",),
}
CAPACITY = {
    "em-ci", "ci-nano", "policy-nano", "workflow-nano", "rust-tiny", "rust-medium",
    "rust-large", "rust-16gb", "cx23", "cx33", "cx43", "cx53", "cpx42",
}


def declaration_line(line):
    # Keep literal hashes in quoted names, especially in a flow mapping
    # with several job fields. Comments cannot supply runner labels.
    for token in re.finditer(r"""'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|(?<!\S)#""", line):
        if token[0] == "#":
            return line[:token.start()].rstrip()
    return line.rstrip()


def bare_runners(text):
    """Report the literal forms checked by the runner policy."""
    lines = [declaration_line(line) for line in text.splitlines()]
    scoped_through = -1
    for index, line in enumerate(lines):
        # Check inline lists anywhere a key may appear, including flow
        # mappings and matrix entries with more than one runs-on key.
        if re.search(r"""(?:^|[\s,{])["']?runs-on["']?\s*:\s*\[[^\]]*\bself-hosted\b""", line, re.I):
            yield index + 1
            continue
        match = re.match(r"""^(\s*(?:-\s+)?)["']?runs-on["']?\s*:\s*(.*)$""", line)
        if not match:
            if index <= scoped_through:
                continue
            # A literal label list can also be defined in a matrix and
            # consumed through an expression. Preserve the block-list check.
            first = re.match(r"""^(\s*)-\s+["']?self-hosted["']?$""", line)
            if first:
                labels = {"self-hosted"}
                for item in lines[index + 1:]:
                    if not item:
                        continue
                    if not item.startswith(first[1] + "- "):
                        break
                    labels.add(item.strip()[1:].strip(" '\""))
                if {"linux", "x64"} <= labels and not labels & CAPACITY:
                    yield index + 1
            continue
        prefix, value = match.groups()
        # A list item such as "- runs-on:" has sibling keys aligned with
        # the start of runs-on, not the start of the dash.
        indent = " " * len(prefix)
        # Bound the search to this declaration. An adjacent job cannot
        # supply a missing capacity label.
        nested = []
        for offset, other in enumerate(lines[index + 1:], index + 1):
            if not other:
                continue
            if not other.startswith(indent + " ") and not other.startswith(indent + "- "):
                break
            nested.append(other.strip())
            scoped_through = offset
        declaration = " ".join([value, *nested])
        tokens = set(re.findall(r"[\w-]+", declaration.lower()))
        if "self-hosted" not in tokens:
            continue
        # Keep the ban on inline runs-on lists. Scoped jobs here use a mapping.
        if value.startswith("[") or not (
            re.search(r"""(?:^|[\s,{])["']?group["']?\s*:\s*["']?em-ci-""", declaration)
            or (value == "" and tokens & CAPACITY)
        ):
            yield index + 1


def check(root, target):
    if target == "runners":
        directory = root / ".github/workflows"
        paths = sorted(p for p in directory.iterdir() if p.suffix in (".yml", ".yaml"))
        findings = [
            f"{path}:{line}: bare self-hosted runner"
            for path in paths
            for line in bare_runners(path.read_text(encoding="utf-8"))
        ]
    else:
        directory = root / "crates/shipper-core/src" / target
        paths = sorted(directory.rglob("*.rs"))
        pattern = re.compile(r"\buse\s+crate::(?:" + "|".join(FORBIDDEN[target]) + r")::")
        findings = [
            f"{path}:{line}: {source.strip()}"
            for path in paths
            for line, source in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
            if pattern.search(source)
        ]
    if not paths:
        raise ValueError(f"No input files for {directory}")
    return len(paths), findings


def test():
    with TemporaryDirectory() as temp:
        root = Path(temp)
        workflows = root / ".github/workflows"
        workflows.mkdir(parents=True)
        probe = workflows / "probe.yaml"
        for runner, expected in (
            ("self-hosted", True),
            ("'self-hosted' # comment", True),
            ("[self-hosted, linux, x64]", True),
            ("\n      - linux\n      - x64\n      - self-hosted\n    name: em-ci", True),
            ("\n      - self-hosted\n      - linux\n      - x64\n      - rust-large", False),
            ("\n      group: em-ci-nano\n      labels: [self-hosted, linux, x64]", False),
            ("ubuntu-24.04", False),
        ):
            probe.write_text(f"jobs:\n  probe:\n    runs-on: {runner}\n", encoding="utf-8")
            if bool(check(root, "runners")[1]) != expected:
                raise AssertionError(runner)
        probe.write_text("matrix:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n", encoding="utf-8")
        if not check(root, "runners")[1]:
            raise AssertionError("bare matrix block")
        for declaration, expected in (
            ("probe: {runs-on: [self-hosted, linux, x64], steps: [{run: 'echo test'}]}", True),
            ("- runs-on: [self-hosted, linux, x64]", True),
            ("- runs-on:\n    - self-hosted\n    - linux\n    - x64\n  name: rust-large", True),
            ("probe: {name: 'CI #1', runs-on: [self-hosted, linux, x64]}", True),
            ("runs-on:\n  - self-hosted\n  - linux\n  - x64 # rust-large", True),
            ("runs-on:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n  group: em-ci-nano", False),
            ("runs-on: {group: em-ci-nano, labels: [self-hosted, linux, x64]}", False),
        ):
            if bool(list(bare_runners(declaration))) != expected:
                raise AssertionError(declaration)
        for layer, forbidden in FORBIDDEN.items():
            directory = root / "crates/shipper-core/src" / layer / "nested"
            directory.mkdir(parents=True)
            for imported in (*FORBIDDEN, "engine"):
                source = directory / "mod.rs"
                source.write_text(f"use crate::{imported}::Item;\n", encoding="utf-8")
                if bool(check(root, layer)[1]) != (imported in forbidden):
                    raise AssertionError((layer, imported))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=["runners", *FORBIDDEN])
    parser.add_argument("--test", action="store_true")
    args = parser.parse_args()
    if args.test:
        test()
    count, problems = check(Path("."), args.target)
    print(f"Checked {count} {args.target} source files")
    for problem in problems:
        print(problem, file=sys.stderr)
    sys.exit(1 if problems else 0)
