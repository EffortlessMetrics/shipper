"""Read the repository's static runner declarations and direct Rust layer imports.

Workflow syntax belongs to actionlint. This check admits the explicit hosted
labels and native matrix used here. It does not evaluate expressions. Likewise the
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
NATIVE_RUNNERS = {"ubuntu-24.04", "macos-15-intel", "macos-15", "windows-2025"}
# Match mapping keys rather than arbitrary mentions in a name or command.
RUNNER_KEY = re.compile(r"""^\s*(?:-\s+)?["']?(runs-on|runner)["']?\s*:""")
FLOW_COLLECTION = re.compile(
    r"""^\s*(?:-\s*)?(?:["']?[\w-]+["']?\s*:\s*)?(?:&[\w-]+\s+)?[\[{]"""
)
FLOW_RUNS_ON = re.compile(r"""[,{]\s*["']?runs-on["']?\s*:""")
# A flow-style strategy can contain an entire matrix on its first line.
MATRIX_START = re.compile(
    r"""^\s*(?:["']?matrix["']?\s*:|["']?strategy["']?\s*:\s*(?:&[\w-]+\s+)?\{)"""
)
FLOW_RUNNER = re.compile(r"""[,{]\s*["']?runner["']?\s*:""")


def declaration_line(line):
    # Keep literal hashes in quoted names, especially in a flow mapping
    # with several job fields. Comments cannot supply runner labels.
    for token in re.finditer(r"""'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|(?<!\S)#""", line):
        if token[0] == "#":
            return line[:token.start()].rstrip()
    return line.rstrip()


def runner_problems(name, text):
    """Require hosted runners everywhere and the authority guard on release jobs."""
    release = name == "release.yml"
    native = release or name == "native-candidate.yml"
    lines = [declaration_line(line) for line in text.splitlines()]
    job_start = 0
    runners = set()
    matrix_indent = None
    labels_indent = None
    for index, line in enumerate(lines):
        if not line:
            continue
        indent = len(line) - len(line.lstrip())
        if matrix_indent is not None and indent <= matrix_indent:
            matrix_indent = None
        if labels_indent is not None and indent <= labels_indent:
            labels_indent = None
        if MATRIX_START.match(line):
            matrix_indent = indent
        if re.match(r"^  [\w-]+:$", line):
            job_start = index
        if release and line.startswith("    runs-on:"):
            guard = "    if: >-\n      github.repository == 'EffortlessMetrics/shipper' &&\n"
            if guard not in "\n".join(lines[job_start:index]):
                yield index + 1, "release job missing release-authority guard"

        # Only the two native build matrices may select a runner indirectly.
        if FLOW_COLLECTION.match(line) and FLOW_RUNS_ON.search(line):
            yield index + 1, "use an explicit hosted runs-on declaration"
            continue
        # All four block entries can be present alongside an unchecked inline host.
        if matrix_indent is not None and FLOW_RUNNER.search(line):
            yield index + 1, "use an explicit block entry for matrix runners"
            continue
        key = RUNNER_KEY.match(line)
        if key and key[1] == "runs-on":
            if line == "    runs-on: ubuntu-24.04":
                continue
            if native and line == "    runs-on: ${{ matrix.runner }}":
                continue
            yield index + 1, "expected a GitHub-hosted runner"
        elif key and matrix_indent is not None:
            value = line.removeprefix("            runner: ")
            if native and value in NATIVE_RUNNERS:
                runners.add(value)
            else:
                yield index + 1, "unapproved matrix runner"
        elif matrix_indent is not None:
            # Also catch literal matrix label lists before a job consumes them.
            labels = re.match(r"""^\s*(?:-\s+)?["']?labels["']?\s*:\s*(.*)""", line)
            if labels:
                labels_indent = indent if not labels[1] else None
                value = labels[1]
            elif labels_indent is not None and line.lstrip().startswith("- "):
                value = line.strip()[2:]
            else:
                continue
            if re.search(r"(?<![\w-])self-hosted(?![\w-])", value, re.I):
                yield index + 1, "matrix labels must use GitHub-hosted runners"
    if native and runners != NATIVE_RUNNERS:
        yield 1, "incomplete native runner matrix"


def check(root, target):
    if target == "runners":
        directory = root / ".github/workflows"
        paths = sorted(p for p in directory.iterdir() if p.suffix in (".yml", ".yaml"))
        findings = [
            f"{path}:{line}: {message}"
            for path in paths
            for line, message in runner_problems(path.name, path.read_text(encoding="utf-8"))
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
            ("\n      - self-hosted\n      - linux\n      - x64\n      - rust-large", True),
            ("\n      group: em-ci-nano\n      labels: [self-hosted, linux, x64]", True),
            ("ubuntu-24.04", False),
            ("${{ matrix.runner }}", True),
            ("${{ inputs.runner }}", True),
            ("{group: private-builders}", True),
        ):
            probe.write_text(f"jobs:\n  probe:\n    runs-on: {runner}\n", encoding="utf-8")
            if bool(check(root, "runners")[1]) != expected:
                raise AssertionError(runner)
        hosted = """jobs:
  probe:
    name: Check self-hosted runner policy
    runs-on: ubuntu-24.04
    steps:
      - name: 'Explain {runs-on: self-hosted}'
        run: echo 'runner: self-hosted'
"""
        probe.write_text(hosted, encoding="utf-8")
        if check(root, "runners")[1]:
            raise AssertionError("display or shell text treated as runner configuration")
        probe.write_text("matrix:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n", encoding="utf-8")
        if not check(root, "runners")[1]:
            raise AssertionError("bare matrix block")
        for declaration, expected in (
            ("matrix:\n  include:\n    - runner: self-hosted", True),
            ("matrix:\n  include:\n    - {runner: self-hosted}", True),
            ("env: {runner: diagnostic}", False),
            ("probe: {runs-on: [self-hosted, linux, x64], steps: [{run: 'echo test'}]}", True),
            ("- runs-on: [self-hosted, linux, x64]", True),
            ("name: {runs-on: self-hosted, steps: []}", True),
            ("matrix:\n  labels: [self-hosted, linux, x64]", True),
            ("matrix:\n  labels:\n    - linux\n    - 'self-hosted'", True),
            ("matrix:\n  labels: [ubuntu-24.04]\n  name: Check self-hosted", False),
            ("- runs-on:\n    - self-hosted\n    - linux\n    - x64\n  name: rust-large", True),
            ("probe: {name: 'CI #1', runs-on: [self-hosted, linux, x64]}", True),
            ("runs-on:\n  - self-hosted\n  - linux\n  - x64 # rust-large", True),
            ("runs-on:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n  group: em-ci-nano", True),
            ("runs-on: {group: em-ci-nano, labels: [self-hosted, linux, x64]}", True),
        ):
            if bool(list(runner_problems(probe.name, declaration))) != expected:
                raise AssertionError(declaration)
        guard = "    if: >-\n      github.repository == 'EffortlessMetrics/shipper' &&\n      true\n"
        scoped = ("    runs-on:\n      group: em-ci-small\n"
                  "      labels: [self-hosted, linux, x64, em-ci, cx53, rust-large, trusted-pr]\n")
        linux = "    runs-on: ubuntu-24.04\n"
        valid = ("jobs:\n  release:\n" + guard + linux + "  build-binaries:\n" + guard
                 + "    runs-on: ${{ matrix.runner }}\n    strategy:\n      matrix:\n        include:\n"
                 + "".join(f"          - target: {image}\n            runner: {image}\n"
                           for image in sorted(NATIVE_RUNNERS)))
        for name in ("release.yml", "native-candidate.yml"):
            for extra in ("", "    env: {runner: diagnostic}\n", "    env:\n      runner: diagnostic\n"):
                if list(runner_problems(name, valid + extra)):
                    raise AssertionError((name, "hosted matrix with non-routing environment", extra))
        diagnostic = valid + "  diagnostic:\n    runs-on: ${{ matrix.runner }}\n"
        for name, changed in [
            ("ci.yml", valid),
            ("release.yml", valid + "  other:\n" + linux),
            ("release.yml", valid.replace(linux, scoped)),
            ("release.yml", valid.replace(linux, "    runs-on: self-hosted\n")),
            ("release.yml", valid.replace("EffortlessMetrics/shipper", "EffortlessMetrics/shipper-swarm")),
            ("release.yml", valid.replace("runner: macos-15-intel", "runner: macos-15")),
            ("release.yml", valid + "          - {target: x86_64-unknown-linux-gnu, runner: ubuntu-22.04}\n"),
            ("native-candidate.yml", valid + "          - &extra {target: 'CI #1', 'runner': self-hosted}\n"),
            ("native-candidate.yml", diagnostic + '    strategy:\n      matrix:\n        include: [{"runner": ubuntu-latest}]\n'),
            ("native-candidate.yml", diagnostic + "    strategy: {matrix: {include: [{runner: self-hosted}]}}\n"),
            ("native-candidate.yml", diagnostic + "    strategy:\n      matrix: {include: [{runner: self-hosted}]}\n"),
            ("release.yml", valid + "        labels: [self-hosted, linux, x64]\n"),
            ("native-candidate.yml", "      matrix:\n            runner: ${{ inputs.host }}"),
        ]:
            if not list(runner_problems(name, changed)):
                raise AssertionError((name, changed))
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
