"""Test a PR merge locally and prepare a review attachment. Never writes to GitHub."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET


REPO = "EffortlessMetrics/shipper-swarm"
RUST = "1.95.0"
RUST_COMMANDS = (
    "cargo fmt --all -- --check",
    "cargo check --workspace --locked --all-targets",
    "cargo clippy --workspace --locked --all-targets --all-features -- -D warnings",
    "cargo nextest run --workspace --locked --all-targets --all-features --profile ci",
    "cargo test --workspace --locked --doc",
    "cargo package --workspace --locked --exclude xtask",
    "cargo run -p shipper -- --help",
    "cargo run -p shipper -- plan --help",
    "cargo run -p shipper -- preflight --help",
)
POLICY_COMMANDS = tuple(
    f"cargo xtask check-{name} --mode blocking-allowlist"
    for name in ("file-policy", "generated", "executable-files", "dependency-surfaces",
                 "workflow-surfaces", "process-policy", "network-policy")
)
COMMANDS = RUST_COMMANDS + POLICY_COMMANDS
NEXTEST_LOG = f"{next(i for i, cmd in enumerate(COMMANDS, 1) if cmd.startswith('cargo nextest ')):02}.log"
MARKER = "<!-- shipper-queue-proof-v1 -->"
# GitHub also renders underscores as emphasis around a verdict.
VERDICTS = re.compile(r"(?<![a-z0-9])(?:REVIEW_CURRENT|CHANGES_REQUIRED|NOT_PROVEN|"
                      r"BLOCKED_BY_PREREQUISITE|SUPERSEDED_OR_CLOSE)(?![a-z0-9])", re.I)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def canonical(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), allow_nan=False)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def git(*args):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_NO_REPLACE_OBJECTS="1")
    return subprocess.check_output(["git", "-c", "core.fsmonitor=false", *args],
                                   text=True, env=env).strip()


def subject(number):
    require(type(number) is int and number > 0
            and Path(git("rev-parse", "--show-toplevel")).resolve() == Path.cwd(),
            "supply a PR number and run at the repository root")
    require(not git("status", "--porcelain", "--untracked-files=all"), "dirty working tree")
    parents = git("show", "-s", "--format=%P", "HEAD").split()
    require(len(parents) == 2, "check out the GitHub PR test merge with both parents")
    base, head = parents
    merge, tree = git("rev-parse", "HEAD", "HEAD^{tree}").split()
    # Use the existing raw-blob and index guard from the trusted tool checkout.
    # Git status alone misses skip-worktree, assume-unchanged and clean filters.
    guard = Path(__file__).resolve().parents[1] / "release/verify_binary.py"
    runpy.run_path(str(guard))["source_identity"](merge, tree)
    return dict(repository=REPO, pr=number, base=base, head=head, merge=merge, tree=tree,
                merge_base=git("merge-base", base, head))


def artifact(path):
    require(path.is_file() and not path.is_symlink(), f"missing artifact {path.name}")
    data = path.read_bytes()
    return {"bytes": len(data), "sha256": digest(data)}


def junit(path, log):
    report = artifact(path)
    root = ET.parse(path).getroot()
    cases = root.findall("testsuite/testcase")
    output = log.read_bytes()
    run_ids = re.findall(rb"^ *Nextest run ID ([0-9a-f-]{36}) with nextest profile: ci$", output, re.M)
    require(run_ids == [root.attrib["uuid"].encode()] and
            re.findall(rb"^ *Starting (\d+) tests? across ", output, re.M) == [str(len(cases)).encode()],
            "nextest log and JUnit do not describe the same run")
    require(root.tag == "testsuites" and cases and int(root.attrib["tests"]) == len(cases)
            and all(root.get(k) == "0" for k in ("errors", "failures", "skipped"))
            and not any(case.find(k) is not None for case in cases
                        for k in ("error", "failure", "skipped")), "incomplete nextest JUnit")
    return dict(report, passed=len(cases), run_id=root.attrib["uuid"])


def check_artifact(item):
    require(type(item["bytes"]) is int and item["bytes"] >= 0
            and re.fullmatch("[0-9a-f]{64}", item["sha256"]), "invalid artifact identity")
    require((item["bytes"] == 0) == (item["sha256"] == digest(b"")), "inconsistent artifact")


def validate(receipt, expected):
    require(set(receipt) == {"subject", "tools", "results", "junit"}
            and canonical(receipt["subject"]) == canonical(expected), "stale or wrong test merge")
    tools = receipt["tools"]
    require(set(tools) == {"rustc", "cargo", "nextest"}
            and tools["rustc"] == tools["cargo"] == RUST
            and re.fullmatch(r"\d+\.\d+\.\d+", tools["nextest"]), "unexpected toolchain")
    results = receipt["results"]
    require(isinstance(results, list) and len(results) == len(COMMANDS), "incomplete proof")
    for command, result in zip(COMMANDS, results):
        require(set(result) == {"command", "exit", "bytes", "sha256"}
                and result["command"] == command and type(result["exit"]) is int
                and result["exit"] == 0, f"missing or failed command {command}")
        check_artifact(result)
        require(result["bytes"] or command.startswith("cargo fmt "), f"empty output from {command}")
    report = receipt["junit"]
    check_artifact(report)
    require(set(report) == {"bytes", "sha256", "passed", "run_id"} and report["bytes"] > 0
            and re.fullmatch(r"[0-9a-f-]{36}", report["run_id"])
            and type(report["passed"]) is int and report["passed"] > 0, "missing test results")


def local_env():
    # No GitHub tokens, Cargo tokens, compiler wrappers or inherited test filters.
    keep = ("PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "TEMP", "TMP", "TMPDIR", "LANG",
            "CARGO_HOME", "CARGO_NET_OFFLINE", "CARGO_BUILD_JOBS", "RUSTUP_HOME")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(RUSTUP_TOOLCHAIN=RUST, CARGO_INCREMENTAL="0",
               CARGO_TERM_COLOR="never",
               CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0", RUSTFLAGS="-Dwarnings",
               INSTA_UPDATE="no", PROPTEST_CASES="16", PROPTEST_MAX_SHRINK_ITERS="1000",
               RUSTC_WRAPPER="", RUSTC_WORKSPACE_WRAPPER="", CARGO_BUILD_RUSTC_WRAPPER="",
               CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER="")
    compiler = subprocess.check_output(["rustup", "which", "rustc"], env=env, text=True).strip()
    require(Path(compiler).is_absolute(), "rustup did not resolve rustc")
    env.update(RUSTC=compiler, CARGO_BUILD_RUSTC=compiler)
    return env


def toolchain(env):
    tools = {}
    for name, argv in (("rustc", [env["RUSTC"], "-vV"]), ("cargo", ["cargo", "-vV"]),
                       ("nextest", ["cargo", "nextest", "--version"])):
        output = subprocess.check_output(argv, env=env, text=True)
        versions = re.findall(r"^release: (\S+)$", output, re.M)
        require(len(versions) == 1 and (name == "nextest" or versions == [RUST]),
                f"unexpected {name} release")
        tools[name] = versions[0]
    return tools


def build_env(env, target):
    # Cargo can reuse a newer binary built from another checkout. Both
    # final and intermediate build directories must belong to this proof.
    return dict(env, CARGO_TARGET_DIR=target, CARGO_BUILD_BUILD_DIR=target)


def run_checks(directory, env):
    results = []
    for index, command in enumerate(COMMANDS, 1):
        log = directory / f"{index:02}.log"
        print(f"[{index}/{len(COMMANDS)}] {command}", flush=True)
        with log.open("xb") as output:
            kwargs = dict(stdout=output, stderr=subprocess.STDOUT, check=True)
            if command.startswith("cargo package "):
                with tempfile.TemporaryDirectory(prefix="package-", dir=directory.resolve()) as isolated:
                    subprocess.run(command.split(), env=build_env(env, isolated), **kwargs)
            elif command.startswith("cargo nextest "):
                # Nextest stores JUnit under the workspace even for external builds.
                path = Path("target/nextest/ci/junit.xml")
                require(path.resolve() == Path.cwd() / path, "redirected nextest store")
                subprocess.run(command.split(), env=env, **kwargs)
                require(path.resolve() == Path.cwd() / path, "redirected nextest store")
                shutil.copyfile(path, directory / "junit.xml")
                junit(directory / "junit.xml", log)
            else:
                subprocess.run(command.split(), env=env, **kwargs)
        results.append(dict(command=command, exit=0, **artifact(log)))
    return results


def prove(number, directory):
    initial = subject(number)
    require(not directory.resolve().is_relative_to(Path.cwd()), "save proof outside the checkout")
    directory.mkdir(mode=0o700)
    env = local_env()
    tools = toolchain(env)
    with tempfile.TemporaryDirectory(prefix="build-", dir=directory.resolve()) as target:
        results = run_checks(directory, build_env(env, target))
    receipt = dict(subject=initial, tools=tools, results=results,
                   junit=junit(directory / "junit.xml", directory / NEXTEST_LOG))
    validate(receipt, subject(number))
    (directory / "receipt.json").write_text(canonical(receipt) + "\n", encoding="utf-8")


def render(receipt, reviewer):
    require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._/-]{1,79}", reviewer), "invalid reviewer ID")
    record = canonical(dict(proof=receipt, independent_reviewer=reviewer))
    return (f"{MARKER}\n<details><summary>Local proof reviewed by {reviewer} "
            f"({digest(record.encode())})</summary>\n\n~~~json\n{record}\n~~~\n</details>")


def reviewed_proof(body, expected):
    """Validate the retained attachment. The caller must authenticate the review itself."""
    body = body.replace("\r\n", "\n").rstrip()
    require(body.count(MARKER) == 1, "missing or ambiguous queue proof")
    narrative, block = body.split(MARKER)
    lines = narrative.rstrip().splitlines()
    require(len(lines) >= 2 and lines[-1] == "Candidate result: REVIEW_CURRENT"
            and VERDICTS.findall(narrative) == ["REVIEW_CURRENT"]
            and len(re.findall(r"candidate\s+result\s*:", narrative, re.I)) == 1,
            "end the review with one unambiguous REVIEW_CURRENT decision")
    record = json.loads(block.partition("\n~~~json\n")[2].partition("\n~~~\n")[0])
    validate(record["proof"], expected)
    require(MARKER + block == render(record["proof"], record["independent_reviewer"]),
            "altered review attachment")
    return record


def attachment(directory, reviewer):
    receipt = json.loads((directory / "receipt.json").read_bytes())
    validate(receipt, subject(receipt["subject"]["pr"]))
    for index, result in enumerate(receipt["results"], 1):
        require(result == dict(command=result["command"], exit=0,
                               **artifact(directory / f"{index:02}.log")), "log changed")
    require(receipt["junit"] == junit(directory / "junit.xml", directory / NEXTEST_LOG), "JUnit changed")
    return render(receipt, reviewer)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("prove", help="run checks in the exact PR merge worktree")
    run.add_argument("pr", type=int)
    run.add_argument("directory", type=Path, help="new directory outside the worktree")
    render_cmd = commands.add_parser("attach", help="check logs and print a Markdown review attachment")
    render_cmd.add_argument("directory", type=Path)
    render_cmd.add_argument("--reviewer", required=True, help="independent working-session reviewer ID")
    args = parser.parse_args()
    try:
        if args.command == "prove":
            prove(args.pr, args.directory)
            print(f"Local checks passed. Retain {args.directory} for independent review.")
        else:
            print(attachment(args.directory, args.reviewer))
    except subprocess.CalledProcessError as e:
        command = " ".join(e.cmd)
        log = (args.directory / f"{COMMANDS.index(command) + 1:02}.log"
               if command in COMMANDS else args.directory)
        parser.exit(1, f"NOT_PROVEN — {command} exited with {e.returncode}. Check {log}.\n")
    except (KeyError, OSError, TypeError, ValueError, ET.ParseError) as e:
        parser.exit(1, f"NOT_PROVEN — {e}. Check the source, toolchain and logs in {args.directory}.\n")


if __name__ == "__main__":
    main()
