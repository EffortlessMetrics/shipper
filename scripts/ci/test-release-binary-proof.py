"""Nonpublishing regression proof for the actual release binary workflow steps.

A tiny native Rust protocol fixture tests the smoke helper's refusal paths.
Cross-platform aggregate receipts/headers are explicitly synthetic protocol
fixtures, not evidence that Shipper ran on those platforms. Release qualification
must execute each actual Shipper archive on its matching native runner.
"""

import argparse
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release.yml"
VERSION = "0.5.0"
TOOLCHAIN = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
TARGETS = {
    "x86_64-unknown-linux-gnu": ("tar.gz", "Linux", "x86_64", "shipper"),
    "x86_64-apple-darwin": ("tar.gz", "Darwin", "x86_64", "shipper"),
    "aarch64-apple-darwin": ("tar.gz", "Darwin", "aarch64", "shipper"),
    "x86_64-pc-windows-msvc": ("zip", "Windows", "x86_64", "shipper.exe"),
}
RUNNERS = {
    "x86_64-unknown-linux-gnu": "ubuntu-24.04",
    "x86_64-apple-darwin": "macos-15-intel",
    "aarch64-apple-darwin": "macos-15",
    "x86_64-pc-windows-msvc": "windows-2025",
}


class ReleaseRunners(unittest.TestCase):
    def test_release_uses_hosted_runners_for_every_job(self):
        jobs = WORKFLOW.read_text(encoding="utf-8").split("\njobs:\n", 1)[1]
        blocks = re.findall(r"(?ms)^  ([\w-]+):(.*?)(?=^  [\w-]+:|\Z)", jobs)
        self.assertCountEqual([name for name, _ in blocks], [
            "release-identity-gate", "build-binaries", "verify-binaries",
            "msrv-gate", "policy-gate", "release-proof-gate", "publish-crates-io",
            "create-release", "release-rehearse", "release-resume",
        ])
        for name, block in blocks:
            with self.subTest(job=name):
                runner = "${{ matrix.runner }}" if name == "build-binaries" else "ubuntu-24.04"
                self.assertEqual(re.findall(r"^    runs-on:(.*)$", block, re.M), [" " + runner])
                if name == "build-binaries":
                    pairs = re.findall(r"^          - target: (.+)\n            runner: (.+)$", block, re.M)
                    self.assertCountEqual(pairs, RUNNERS.items())


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def checked(args, *, cwd, env):
    return subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, check=True, timeout=45).stdout.strip()


def workflow_step(name, workflow=None):
    text = (workflow or WORKFLOW).read_text(encoding="utf-8")
    match = re.search(r"^      - (?:&[a-z_]+\n        )?name: " + re.escape(name) + r"\n(?P<body>.*?)(?=^      - |^  [a-z]|\Z)", text, re.M | re.S)
    if match is None:
        raise AssertionError(f"missing workflow step: {name}")
    block = re.search(r"^        run: \|\n(?P<script>(?:^          .*\n|^\n)+)", match["body"], re.M)
    if block is None:
        raise AssertionError(f"missing Bash run block: {name}")
    return "\n".join(line[10:] if line.startswith("          ") else line for line in block["script"].splitlines())


def native_fixture_source():
    # This program deliberately implements only a synthetic probe protocol. It
    # is never presented as the production CLI or a native target qualification.
    return r'''
use std::{env, path::Path, process};
fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let case = env::var("SMOKE_FIXTURE_CASE").unwrap_or_default();
    if args == ["--version"] {
        println!("shipper {}", if case == "wrong-version" { "0.0.1" } else { "0.5.0" });
    } else if args == ["--help"] {
        println!("{}", if case == "bad-help" { "incomplete" } else { "Usage: shipper plan publish resume" });
    } else if args.iter().any(|arg| arg == "plan") {
        assert_eq!(env::var("CARGO_NET_OFFLINE").unwrap(), "true");
        assert_eq!(std::fs::read_dir(env::var("CARGO_HOME").unwrap()).unwrap().count(), 0);
        let manifest = &args[args.iter().position(|arg| arg == "--manifest-path").unwrap() + 1];
        let root = Path::new(manifest).parent().unwrap().display().to_string();
        let name = if case == "wrong-package" { "unexpected-package" } else { "shipper-packaged-smoke-fixture" };
        let registry = if case == "wrong-registry" { "other-registry" } else { "crates-io" };
        let published = case == "published";
        let report = format!(r#"{{"schema_version":"shipper.plan.v1","outcome":{{"status":"planned","publication_performed":{published}}},"plan_id":"{}","workspace_root":{root:?},"publishable_count":1,"skipped_count":0,"packages":[{{"name":{name:?},"version":"0.0.0","dependencies":[],"manifest_path":{manifest:?}}}],"registry":{{"name":{registry:?},"api_base":"https://crates.io"}}}}"#, "a".repeat(64));
        let report = match case.as_str() {
            "duplicate" => report.replace(r#""status":"planned""#, r#""status":"failed","status":"planned""#),
            "boolean-count" => report.replace(r#""publishable_count":1"#, r#""publishable_count":true"#),
            "float-count" => report.replace(r#""skipped_count":0"#, r#""skipped_count":0.0"#),
            "numeric-id" => report.replace(&format!("{:?}", "a".repeat(64)), &"1".repeat(64)),
            _ => report,
        };
        println!("{report}");
    } else {
        process::exit(99);
    }
}
'''


def synthetic_header(target):
    data = bytearray(128)
    if target.endswith("linux-gnu"):
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<H", data, 18, 62)
    elif target.endswith("apple-darwin"):
        data[:4] = b"\xcf\xfa\xed\xfe"
        struct.pack_into("<I", data, 4, 0x0100000C if target.startswith("aarch64") else 0x01000007)
    else:
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 60, 64)
        data[64:68] = b"PE\0\0"
        struct.pack_into("<H", data, 68, 0x8664)
        struct.pack_into("<H", data, 88, 0x20B)
    return bytes(data)


def make_archive(path, target, data, *, mode=0o755, member=None, symlink=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    name = member or TARGETS[target][3]
    if TARGETS[target][0] == "zip":
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr(name, data)
    else:
        with tarfile.open(path, "w:gz") as archive:
            entry = tarfile.TarInfo(name)
            entry.mode = mode
            entry.size = len(data)
            if symlink:
                entry.type = tarfile.SYMTYPE
                entry.linkname = "/bin/true"
                entry.size = 0
            archive.addfile(entry, None if symlink else io.BytesIO(data))


class PythonSetup(unittest.TestCase):
    def test_candidate_and_release_share_the_pinned_python_setup(self):
        candidate = (ROOT / ".github/workflows/native-candidate.yml").read_text(encoding="utf-8")
        release = WORKFLOW.read_text(encoding="utf-8")

        def setup(workflow, anchor, owner, consumers):
            # The verifier may itself be behind a YAML alias. Require setup
            # immediately after checkout, before even the first source check.
            self.assertEqual(workflow.count("actions/setup-python@"), 1)
            for job in (owner, *consumers):
                with self.subTest(job=job):
                    block = workflow.split(f"\n  {job}:\n", 1)[1]
                    block = re.split(r"^  [\w-]+:", block, maxsplit=1, flags=re.M)[0]
                    # A bare python on a persistent runner can inherit
                    # PYTHONHOME and fail before the verifier even starts.
                    modes = {
                        "native": ("source", "smoke"),
                        "aggregate": ("aggregate",),
                        "release-identity-gate": ("source",),
                        "build-binaries": ("smoke",),
                        "verify-binaries": ("aggregate",),
                    }.get(job, ())
                    helper = "scripts/release/verify_binary.py"
                    self.assertEqual(
                        [line.split()[:4] for line in block.splitlines() if helper in line],
                        [["python", "-IB", helper, mode] for mode in modes],
                    )
                    steps = re.split(r"^      - ", block.split("\n    steps:\n", 1)[1], flags=re.M)[1:]
                    first = 1 if job == "release-identity-gate" else 0
                    self.assertRegex(steps[first], r"^(?:uses: actions/checkout@|[&*]native_checkout)")
                    step = steps[first + 1].strip()
                    if job == owner:
                        self.assertRegex(step, (
                            rf"\A&{anchor}\n"
                            r"        uses: actions/setup-python@[0-9a-f]{40}(?: # [^\n]+)?\n"
                            r"        with:\n"
                            r"          python-version: '3\.12'\Z"
                        ))
                    else:
                        self.assertEqual(step, f"*{anchor}")
            return re.findall(r"actions/setup-python@([0-9a-f]{40})", workflow)

        native = setup(candidate, "native_python", "native", ("aggregate", "windows-diagnostic"))
        public = setup(release, "source_python", "release-identity-gate", (
            "build-binaries", "verify-binaries", "release-proof-gate", "publish-crates-io",
            "create-release", "release-rehearse", "release-resume",
        ))
        self.assertEqual(native, public)


def fixture_compiler_info(repo, env):
    try:
        return checked(["rustc", "-vV"], cwd=repo, env=env)
    except (FileNotFoundError, subprocess.CalledProcessError) as error:
        detail = error.stderr.strip() if isinstance(error, subprocess.CalledProcessError) else str(error)
        raise RuntimeError(
            "Could not run rustc for the release fixture. Check PATH and, with rustup, "
            f"install the pin using `rustup toolchain install {TOOLCHAIN}`.\n{detail}"
        ) from error


class FixtureSetup(unittest.TestCase):
    @unittest.skipUnless(os.name == "posix", "POSIX executable lookup")
    def test_missing_rustc_reports_install_command(self):
        with tempfile.TemporaryDirectory() as empty:
            with self.assertRaises(RuntimeError) as failure:
                fixture_compiler_info(empty, {"PATH": empty})
        self.assertIsInstance(failure.exception.__cause__, FileNotFoundError)
        self.assertIn(f"rustup toolchain install {TOOLCHAIN}", str(failure.exception))


class BinaryProof(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.storage = tempfile.TemporaryDirectory(prefix="shipper-binary-proof-tests-")
        cls.addClassCleanup(cls.storage.cleanup)
        cls.repo = Path(cls.storage.name)
        cls.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        # A parent such as `cargo +stable test` exports its rustup selection.
        # Build and inspect the synthetic archive with the checkout's release pin.
        cls.env.update(
            GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
            RUSTUP_TOOLCHAIN=TOOLCHAIN, RUSTUP_AUTO_INSTALL="0",
        )
        checked(["git", "init", "--quiet"], cwd=cls.repo, env=cls.env)
        for key, value in {"user.name": "Release proof fixture", "user.email": "fixture@example.invalid",
                           "commit.gpgsign": "false", "tag.gpgsign": "false"}.items():
            checked(["git", "config", key, value], cwd=cls.repo, env=cls.env)
        (cls.repo / "Cargo.lock").write_text("version = 4\n", encoding="utf-8")
        helper = cls.repo / "scripts/release/verify_binary.py"
        helper.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / "scripts/release/verify_binary.py", helper)
        shutil.copyfile(ROOT / "scripts/release/reviewed_binaries.py", helper.with_name("reviewed_binaries.py"))
        shutil.copyfile(ROOT / "rust-toolchain.toml", cls.repo / "rust-toolchain.toml")
        checked(["git", "add", "Cargo.lock", "rust-toolchain.toml", "scripts"], cwd=cls.repo, env=cls.env)
        checked(["git", "commit", "--quiet", "-m", "bounded source fixture"], cwd=cls.repo, env=cls.env)
        cls.sha = checked(["git", "rev-parse", "HEAD"], cwd=cls.repo, env=cls.env)
        cls.tree = checked(["git", "rev-parse", "HEAD^{tree}"], cwd=cls.repo, env=cls.env)
        cls.env.update(APPROVED_SHA=cls.sha, APPROVED_TREE=cls.tree, APPROVED_VERSION=VERSION)
        cls.lock_digest = sha256((cls.repo / "Cargo.lock").read_bytes())
        rustc = fixture_compiler_info(cls.repo, cls.env)
        cls.native_target = next(line.removeprefix("host: ") for line in rustc.splitlines() if line.startswith("host: "))
        if cls.native_target not in TARGETS:
            raise RuntimeError(f"native fixture requires a release target host, observed {cls.native_target}")
        source = cls.repo / "protocol-fixture.rs"
        source.write_text(native_fixture_source(), encoding="utf-8")
        executable = cls.repo / TARGETS[cls.native_target][3]
        checked(["rustc", "--edition=2021", str(source), "-o", str(executable)], cwd=cls.repo, env=cls.env)
        cls.native_data = executable.read_bytes()

    def setUp(self):
        self.artifacts = self.repo / "artifacts"
        shutil.rmtree(self.artifacts, ignore_errors=True)
        self.output = self.repo / "result.json"
        self.output.unlink(missing_ok=True)
        for path in self.repo.glob("shipper-*"):
            if path.is_file():
                path.unlink()

    def archive_path(self, target, *, aggregate=False):
        directory = self.artifacts / f"shipper-{target}" if aggregate else self.repo
        return directory / f"shipper-{target}.{TARGETS[target][0]}"

    def run_helper(self, mode, *args, env=None):
        return subprocess.run([sys.executable, "scripts/release/verify_binary.py", mode,
                               "--approved-sha", self.sha, "--approved-tree", self.tree,
                               "--approved-version", VERSION, "--output", str(self.output), *args],
                              cwd=self.repo, env=env or self.env, capture_output=True, text=True, timeout=60)

    def smoke(self, data=None, *, env=None, **archive_options):
        archive = self.archive_path(self.native_target)
        make_archive(archive, self.native_target, self.native_data if data is None else data, **archive_options)
        return self.run_helper("smoke", "--target", self.native_target, "--archive", str(archive), env=env)

    def assert_pass(self, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def assert_refused(self, result, diagnostic):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(diagnostic, result.stderr)
        self.assertFalse(self.output.exists(), "failed proof must not emit a success receipt")

    def receipt(self, target, archive, data):
        return {
            "schema_version": "shipper.release_binary_smoke.v1", "result": "success", "target": target,
            "source_sha": self.sha, "source_tree": self.tree, "approved_version": VERSION,
            "lockfile_sha256": self.lock_digest, "artifact": archive.name,
            "archive_sha256": sha256(archive.read_bytes()), "executable_sha256": sha256(data),
            "host": {"system": TARGETS[target][1], "machine": TARGETS[target][2]},
            "toolchain": {"rustc_verbose": f"rustc {TOOLCHAIN} (fixture)\nhost: {target}\nrelease: {TOOLCHAIN}",
                          "cargo": f"cargo {TOOLCHAIN} (fixture)"},
            "checks": {
                "version": {"result": "success", "exit_code": 0, "stdout": f"shipper {VERSION}"},
                "help": {"result": "success", "exit_code": 0, "stdout_sha256": "a" * 64},
                "plan": {"result": "success", "exit_code": 0, "cargo_offline": True, "schema_version": "shipper.plan.v1",
                         "publication_performed": False, "package": {"name": "shipper-packaged-smoke-fixture", "version": "0.0.0", "dependencies": []},
                         "registry": {"name": "crates-io", "api_base": "https://crates.io"}, "plan_id": "b" * 64, "stdout_sha256": "c" * 64},
            },
        }

    def write_receipt(self, archive, receipt):
        path = archive.with_name(archive.name + ".smoke.json")
        path.write_text(json.dumps(receipt), encoding="utf-8")
        return path

    def aggregate_fixtures(self, *, plaintext=False):
        result = {}
        for target in TARGETS:
            archive = self.archive_path(target, aggregate=True)
            data = b"ordinary text, not a release executable\n" if plaintext else synthetic_header(target)
            if plaintext:
                archive.parent.mkdir(parents=True)
                archive.write_bytes(data)
            else:
                make_archive(archive, target, data)
            receipt = self.receipt(target, archive, data)
            self.write_receipt(archive, receipt)
            metadata = {"schema_version": "shipper.release_binary.v1", "source_sha": self.sha, "source_tree": self.tree,
                        "target": target, "artifact": archive.name, "runner": "synthetic fixture", "retention_days": 7}
            archive.with_name(archive.name + ".metadata.json").write_text(json.dumps(metadata), encoding="utf-8")
            archive.with_name(archive.name + ".sha256").write_text(f"{sha256(archive.read_bytes())}  {archive.name}\n", encoding="utf-8")
            result[target] = (archive, receipt)
        return result

    def aggregate(self):
        return self.run_helper("aggregate", "--artifacts", str(self.artifacts))

    def run_workflow(self, name):
        script = workflow_step(name).replace("${{ matrix.target }}", self.native_target).replace("${{ matrix.archive }}", TARGETS[self.native_target][0])
        return subprocess.run(["bash", "-euo", "pipefail", "-c", script], cwd=self.repo, env=self.env,
                              capture_output=True, text=True, timeout=60)

    def candidate_step(self, name, *, prefix="", **values):
        script = workflow_step(name, ROOT / ".github/workflows/native-candidate.yml")
        env = dict(self.env, SOURCE_SHA=self.sha, SOURCE_TREE=self.tree, VERSION=VERSION,
                   GITHUB_JOB="native", GITHUB_REF="refs/heads/main",
                   GITHUB_SHA=self.sha, GITHUB_WORKFLOW_SHA=self.sha, TARGET=self.native_target,
                   ARCHIVE=self.archive_path(self.native_target).name)
        env.update(values)
        return subprocess.run(["bash", "-c", prefix + script], cwd=self.repo, env=env,
                              capture_output=True, text=True, timeout=60)

    def test_candidate_is_manual_read_only_and_limited_to_swarm_main(self):
        workflow = (ROOT / ".github/workflows/native-candidate.yml").read_text(encoding="utf-8")
        trigger = workflow.split("\non:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"^  ([^ ]+):", trigger, re.M), ["workflow_dispatch"])
        self.assertIn("\npermissions:\n  contents: read\n", workflow)
        for forbidden in ("secrets.", "environment:", ": write", "cargo publish", "shipper publish",
                          "gh release", "id-token:"):
            self.assertNotIn(forbidden, workflow)
        guard = ("github.repository == 'EffortlessMetrics/shipper-swarm' && "
                 "github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'")
        self.assertEqual(workflow.count("    if: " + guard), 2)
        self.assertIn(guard + " && !inputs.windows_diagnostic", workflow)
        self.assertIn(guard + " && needs.native.result == 'success'", workflow)
        self.assertEqual(workflow.count("persist-credentials: false"), 2)
        self.assertIn("digest-mismatch: error", workflow)
        self.assertLess(workflow.index("verify_binary.py source"), workflow.index("cargo fetch"))

    def test_windows_diagnostic_is_explicit_branch_only_and_cannot_upload(self):
        workflow = (ROOT / ".github/workflows/native-candidate.yml").read_text(encoding="utf-8")
        proof, diagnostic = workflow.split("\n  windows-diagnostic:\n")
        self.assertIn("windows_diagnostic:", proof)
        self.assertIn("type: boolean\n        default: false", proof)
        self.assertIn("    if: github.repository == 'EffortlessMetrics/shipper-swarm' && "
                      "github.event_name == 'workflow_dispatch' && startsWith(github.ref, 'refs/heads/') && "
                      "github.ref != 'refs/heads/main' && inputs.windows_diagnostic\n", diagnostic)
        self.assertIn("          - *windows_host\n", diagnostic)
        self.assertIn("          - &windows_host\n            target: x86_64-pc-windows-msvc", proof)
        self.assertNotIn("upload-artifact", diagnostic)
        expected = ["native_checkout", "native_python", "native_identity", "native_toolchain",
                    "native_build", "native_smoke", "native_pipes", "native_supervision", "native_ownership"]
        self.assertEqual(re.findall(r"^      - &(\w+)$", proof, re.M), expected)
        self.assertEqual(diagnostic.split("    steps:\n")[1].splitlines(),
                         ["      - *" + step for step in expected])
        script = workflow_step("Check process supervision and interruption",
                               ROOT / ".github/workflows/native-candidate.yml")
        self.assertIn("--show-output", script)
        self.assertIn("for probe in capture resources cleanup", script)
        self.assertIn('grep -F "verified Windows $probe in "', script)

    def test_candidate_matches_dispatch_and_runs_actual_smoke_step(self):
        check = "Match dispatched workflow and source"
        self.assert_pass(self.candidate_step(check))
        diagnostic = dict(GITHUB_JOB="windows-diagnostic", TARGET="x86_64-pc-windows-msvc")
        self.assert_pass(self.candidate_step(check, GITHUB_REF="refs/heads/topic", **diagnostic))
        for ref in ("refs/heads/Main", "refs/heads/topic", "refs/tags/main"):
            self.assertNotEqual(self.candidate_step(check, GITHUB_REF=ref).returncode, 0)
        for ref in ("refs/heads/main", "refs/tags/topic", "refs/pull/1/merge", "refs/Heads/topic"):
            self.assertNotEqual(self.candidate_step(check, GITHUB_REF=ref, **diagnostic).returncode, 0)
        self.assertNotEqual(self.candidate_step(check, GITHUB_REF="refs/heads/topic",
                                               GITHUB_JOB="windows-diagnostic", TARGET="aarch64-apple-darwin").returncode, 0)
        for field in ("GITHUB_SHA", "GITHUB_WORKFLOW_SHA", "SOURCE_SHA", "SOURCE_TREE"):
            with self.subTest(field=field):
                self.assertNotEqual(self.candidate_step(check, **{field: "f" * 40}).returncode, 0)
        lock = self.repo / "Cargo.lock"
        before = lock.read_bytes()
        try:
            lock.write_bytes(before + b"# changed before build\n")
            self.assertNotEqual(self.candidate_step(check).returncode, 0)
        finally:
            lock.write_bytes(before)
        archive = self.archive_path(self.native_target)
        make_archive(archive, self.native_target, self.native_data)
        smoke = "Run the archived executable"
        output = archive.with_name(archive.name + ".smoke.json")
        self.assertNotEqual(self.candidate_step(smoke, VERSION="0.4.0").returncode, 0)
        self.assertFalse(output.exists())
        self.assert_pass(self.candidate_step(smoke))
        self.assertEqual(json.loads(output.read_text())["archive_sha256"], sha256(archive.read_bytes()))

    def test_candidate_aggregate_requires_all_same_run_archives(self):
        output = self.repo / "target/native-candidate.json"
        for missing in (True, False):
            with self.subTest(missing=missing):
                output.unlink(missing_ok=True)
                shutil.rmtree(self.artifacts, ignore_errors=True)
                for target, (archive, _) in self.aggregate_fixtures().items():
                    if missing and target == "x86_64-pc-windows-msvc":
                        archive.unlink()
                    archive.parent.rename(self.artifacts / ("candidate-" + archive.parent.name))
                if not missing:
                    for key in ("GITHUB_SHA", "GITHUB_WORKFLOW_SHA"):
                        changed = self.candidate_step("Verify all four native receipts and archives",
                                                      **{key: "f" * 40})
                        self.assertNotEqual(changed.returncode, 0)
                        self.assertFalse(output.exists())
                        self.assertEqual(len(list(self.artifacts.glob("candidate-shipper-*"))), 4)
                result = self.candidate_step("Verify all four native receipts and archives")
                if missing:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(output.exists())
                else:
                    self.assert_pass(result)
                    self.assertEqual(len(json.loads(output.read_text())["targets"]), 4)

    def test_candidate_rejects_empty_partial_filtered_or_failed_native_tests(self):
        (self.repo / "target").mkdir(exist_ok=True)
        cases = ["sequential_publish_captures_noisy_cargo_without_false_timeout",
                 "parallel_publish_captures_noisy_cargo_without_false_timeout",
                 "windows_timeout_with_inherited_pipes_preserves_ambiguous_event_authority",
                 "windows_open_pipe_records_a_hold_without_a_duplicate_upload"]
        stub = 'cargo() { printf "%s" "$TEST_LINES"; return "$STATUS"; }\n'
        for count, status in [(0, 0), (1, 0), (2, 0), (3, 0), (4, 1), (4, 0)]:
            lines = "".join(f"test {case} ... ok\r\n" for case in cases[:count])
            for target in ["x86_64-pc-windows-msvc", "x86_64-apple-darwin"]:
                needed = 4 if "windows" in target else 2
                with self.subTest(target=target, count=count, status=status):
                    result = self.candidate_step("Exercise native Cargo pipe cleanup", prefix=stub,
                                                 TARGET=target, TEST_LINES=lines, STATUS=str(status))
                    self.assertEqual(result.returncode == 0, count >= needed and not status, result.stderr)

    def test_candidate_runs_serial_supervision_on_both_macos_hosts(self):
        (self.repo / "target").mkdir(exist_ok=True)
        step = "Check process supervision and interruption"
        cases = ("timeout_kills_owned_descendants_without_waiting_for_inherited_pipes",
                 "escaped_inherited_pipe_returns_typed_cleanup_failure_within_allowance",
                 "repeated_cleanup_reaps_children_and_releases_pipes_without_reader_threads")
        stub = r'''
cargo() {
    [[ "$*" == "test --locked --offline -p shipper-core --lib ops::process::timeout:: -- --test-threads=1" ]] || return 93
    printf '%s' "$TEST_LINES"
    return "$STATUS"
}
'''
        for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
            for count, status in ((2, 0), (3, 1), (3, 0)):
                (self.repo / "target/native-tests.txt").unlink(missing_ok=True)
                lines = "".join(f"test ops::process::timeout::cleanup_tests::{case} ... ok\n"
                                for case in cases[:count])
                with self.subTest(target=target, count=count, status=status):
                    result = self.candidate_step(step, prefix=stub, TARGET=target,
                                                 TEST_LINES=lines, STATUS=str(status))
                    self.assertEqual(result.returncode == 0, count == len(cases) and not status, result.stderr)
        # Stock macOS Bash 3.2 treats an empty array as unset under nounset.
        script = workflow_step(step, ROOT / ".github/workflows/native-candidate.yml")
        self.assertNotRegex(script, r"(?m)^\s*\w+=\(\)\s*$")

    def test_candidate_requires_all_guard_tests_on_their_own_targets(self):
        (self.repo / "target").mkdir(exist_ok=True)
        core = [
            "ops::lock::ownership::tests::held_legacy_workspace_guard_refuses_other_workspace_even_with_force",
            "ops::lock::ownership::tests::canonical_registry_directory_does_not_hide_a_held_legacy_guard",
            "engine::tests::run_rehearsal_smoke_install_happy_path_emits_succeeded_event",
            "engine::tests::run_rehearsal_smoke_install_requires_a_file_even_without_metadata",
            "engine::rehearsal::tests::smoke_requires_an_installed_executable_and_matches_any_declared_binary",
        ]
        cli = [
            "clean_refuses_a_held_legacy_guard_beside_a_canonical_registry_directory",
            "clean_preserves_a_child_guard_across_refusal_and_success",
            "retained_admission::retained_admission_reports_refusal_without_consuming_the_checkpoint",
            "rehearsal_refuses_library_smoke_target_before_claim_or_upload",
            "rehearsal_cannot_pass_when_cargo_skips_every_binary_and_exits_zero",
            "rehearsal_v2_receipt_alone_cannot_establish_an_install",
            "rehearsal_v1_journal_cannot_prove_an_executable_was_installed",
            "rehearsal_gate_checks_the_requested_install_and_preserves_legacy_start_times",
        ]
        stub = r'''
cargo() {
    case "$*" in
      "test --locked --offline -p shipper-core --lib -- --test-threads=1 --exact "*) printf '%s' "$CORE" ;;
      "test --locked --offline -p shipper-cli --test clean_registry_directories --test e2e_publish --test e2e_rehearse -- --test-threads=1 --exact "*) printf '%s' "$CLI" ;;
      *) return 95 ;;
    esac
    return "$STATUS"
}
'''
        def lines(names):
            return "".join(f"test {name} ... ok\r\n" for name in names)

        def run(first, second, status=0):
            return self.candidate_step("Verify shared evidence guards and cleanup", prefix=stub,
                                       CORE=lines(first), CLI=lines(second), STATUS=str(status))

        retained = self.repo / "target/native-tests.txt"
        earlier = retained.read_bytes() if retained.exists() else b""
        self.assert_pass(run(core, cli))
        expected = earlier + lines(core + cli).replace("\r\n", "\n").encode()
        self.assertEqual(retained.read_bytes(), expected)
        # The preceding successful run must not qualify a later missing case.
        for missing in core + cli:
            with self.subTest(missing=missing):
                result = run([x for x in core if x != missing], [x for x in cli if x != missing])
                self.assertNotEqual(result.returncode, 0)
        self.assertNotEqual(run(cli, core).returncode, 0)
        self.assertNotEqual(run(core, cli, 1).returncode, 0)
        self.assertEqual(retained.read_bytes(), expected)

    def test_candidate_requires_native_supervision_and_both_windows_schedulers(self):
        (self.repo / "target").mkdir(exist_ok=True)
        step = "Check process supervision and interruption"
        windows = "test ops::process::timeout::windows_tests::bounded_windows_supervision_has_an_external_watchdog ... ok"
        stub = r'''
cargo() {
    [[ "$*" == "test --locked --offline -p shipper-core --lib ops::process::timeout:: -- --test-threads=1 --show-output" ]] || return 93
    printf '%s\n' "$TEST_LINES"
}
python() {
    if [[ "$2" == scripts/ci/check-windows-publish-interruption.py ]]; then
        [[ "$4" == "target/$TARGET/release/shipper.exe" ]] || exit 91
        printf '{"stage":"%s","parallel":false,"upload_attempts":1}\n' "$3"
        if [[ "$3" != "timeout" || "$MODE" != "missing" ]]; then
            printf '{"stage":"%s","parallel":true,"upload_attempts":%s}\n' "$3" "$ATTEMPTS"
        fi
        if [[ "$3" == "timeout" && "$MODE" == "failed" ]]; then return 1; fi
    else
        command python "$@"
    fi
}
'''
        stages = ("capture", "resources", "cleanup")
        for mode in ("filtered", "missing", "duplicate", "failed", *stages, "complete"):
            timings = "".join(f"\nverified Windows {stage} in 1s" for stage in stages if stage != mode)
            (self.repo / "target/native-tests.txt").unlink(missing_ok=True)
            result = self.candidate_step(step, prefix=stub, TARGET="x86_64-pc-windows-msvc",
                                         TEST_LINES=("" if mode == "filtered" else windows) + timings, MODE=mode,
                                         ATTEMPTS="2" if mode == "duplicate" else "1")
            self.assertEqual(result.returncode == 0, mode == "complete", (mode, result.stderr))

    def test_native_archive_executes_version_help_and_offline_plan(self):
        self.assert_pass(self.smoke())
        receipt = json.loads(self.output.read_text())
        self.assertEqual(receipt["source_sha"], self.sha)
        self.assertEqual(receipt["source_tree"], self.tree)
        self.assertEqual(receipt["executable_sha256"], sha256(self.native_data))
        self.assertEqual(set(receipt["checks"]), {"version", "help", "plan"})
        self.assertTrue(receipt["checks"]["plan"]["cargo_offline"])

    def test_actual_native_workflow_step_produces_retained_receipt(self):
        archive = self.archive_path(self.native_target)
        make_archive(archive, self.native_target, self.native_data)
        self.assert_pass(self.run_workflow("Smoke packaged release executable"))
        receipt = json.loads(archive.with_name(archive.name + ".smoke.json").read_text())
        self.assertEqual(receipt["checks"]["plan"]["package"]["name"], "shipper-packaged-smoke-fixture")

    def test_native_wrong_version_is_rejected(self):
        self.assert_refused(self.smoke(env={**self.env, "SMOKE_FIXTURE_CASE": "wrong-version"}), "packaged version mismatch")

    def test_native_missing_help_is_rejected(self):
        self.assert_refused(self.smoke(env={**self.env, "SMOKE_FIXTURE_CASE": "bad-help"}), "help is missing")

    def test_native_incorrect_plan_is_rejected(self):
        for case, message in [("wrong-package", "package name"), ("wrong-registry", "registry metadata"),
                              ("published", "nonpublishing plan"), ("duplicate", "duplicate JSON fields"),
                              ("boolean-count", "one expected package"), ("float-count", "one expected package"),
                              ("numeric-id", "plan ID")]:
            with self.subTest(case=case):
                self.assert_refused(self.smoke(env={**self.env, "SMOKE_FIXTURE_CASE": case}), message)

    def test_missing_archive_is_rejected(self):
        self.assert_refused(self.run_helper("smoke", "--target", self.native_target, "--archive", str(self.archive_path(self.native_target))), "No such file")

    def test_plaintext_payload_is_rejected(self):
        self.assert_refused(self.smoke(b"not an executable"), "not a native executable")

    def test_missing_archive_member_is_rejected(self):
        self.assert_refused(self.smoke(member="unrelated"), "exactly one regular")

    def test_archive_path_traversal_is_rejected(self):
        self.assert_refused(self.smoke(member="../shipper"), "exactly one regular")

    @unittest.skipIf(platform.system() == "Windows", "Unix archive permission contract")
    def test_nonexecutable_member_is_rejected(self):
        self.assert_refused(self.smoke(mode=0o644), "executable permission")

    @unittest.skipIf(platform.system() == "Windows", "Unix archive member type contract")
    def test_symlink_member_is_rejected(self):
        self.assert_refused(self.smoke(symlink=True), "exactly one regular")

    def test_wrong_architecture_is_rejected(self):
        data = bytearray(self.native_data)
        if self.native_target.endswith("linux-gnu"):
            struct.pack_into("<H", data, 18, 183)
        elif self.native_target.endswith("apple-darwin"):
            struct.pack_into("<I", data, 4, 0x0100000C if self.native_target.startswith("x86_64") else 0x01000007)
        else:
            struct.pack_into("<H", data, struct.unpack_from("<I", data, 60)[0] + 4, 0xAA64)
        self.assert_refused(self.smoke(data), "wrong architecture")

    def test_wrong_native_host_is_rejected(self):
        target = next(target for target in TARGETS if TARGETS[target][1] != TARGETS[self.native_target][1])
        archive = self.archive_path(target)
        make_archive(archive, target, synthetic_header(target))
        self.assert_refused(self.run_helper("smoke", "--target", target, "--archive", str(archive)), "requires native")

    def test_changed_lockfile_is_rejected(self):
        path = self.repo / "Cargo.lock"
        original = path.read_bytes()
        try:
            path.write_text("version = 3\n", encoding="utf-8")
            self.assert_refused(self.smoke(), "immutability check failed")
        finally:
            path.write_bytes(original)

    def test_aggregate_protocol_accepts_complete_matching_receipts(self):
        self.aggregate_fixtures()
        self.assert_pass(self.aggregate())
        self.assertEqual({item["target"] for item in json.loads(self.output.read_text())["targets"]}, set(TARGETS))

    def test_actual_aggregate_workflow_accepts_complete_protocol_fixture(self):
        self.aggregate_fixtures()
        self.assert_pass(self.run_workflow("Verify binary identity and checksums"))

    def test_aggregate_requires_every_native_receipt(self):
        fixtures = self.aggregate_fixtures()
        for target, (archive, receipt) in fixtures.items():
            with self.subTest(target=target):
                archive.with_name(archive.name + ".smoke.json").unlink()
                self.assert_refused(self.aggregate(), "missing native executable smoke receipt")
                self.write_receipt(archive, receipt)

    def test_aggregate_rejects_wrong_identity_version_target_and_digest(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        for field in ["source_sha", "source_tree", "approved_version", "target", "lockfile_sha256", "archive_sha256", "executable_sha256"]:
            with self.subTest(field=field):
                changed = copy.deepcopy(receipt)
                changed[field] = "wrong"
                self.write_receipt(archive, changed)
                self.assert_refused(self.aggregate(), "mismatch")

    def test_aggregate_rejects_skipped_missing_and_failed_checks(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        for name in ["version", "help", "plan"]:
            for state in ["skipped", "failed", "missing"]:
                with self.subTest(check=name, state=state):
                    changed = copy.deepcopy(receipt)
                    if state == "missing":
                        del changed["checks"][name]
                    else:
                        changed["checks"][name]["result"] = state
                    self.write_receipt(archive, changed)
                    self.assert_refused(self.aggregate(), "proof")

    def test_aggregate_rejects_wrong_json_types_in_smoke_receipts(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        numeric_digest = int("1" * 64)
        for check, field, value in [
            ("version", "exit_code", False), ("help", "exit_code", 0.0), ("plan", "exit_code", False),
            ("plan", "cargo_offline", 1), ("plan", "publication_performed", 0),
            ("help", "stdout_sha256", numeric_digest), ("plan", "plan_id", numeric_digest),
            ("plan", "stdout_sha256", numeric_digest),
        ]:
            with self.subTest(check=check, field=field):
                changed = copy.deepcopy(receipt)
                changed["checks"][check][field] = value
                self.write_receipt(archive, changed)
                self.assert_refused(self.aggregate(), check)

    def test_aggregate_rejects_contradictory_nested_receipt_fields(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        path = self.write_receipt(archive, receipt)
        path.write_text(json.dumps(receipt).replace('"publication_performed": false',
                        '"publication_performed": true, "publication_performed": false'), encoding="utf-8")
        self.assert_refused(self.aggregate(), "duplicate JSON fields")

    def test_aggregate_rejects_nonstandard_json_constants(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        for constant in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(constant=constant):
                self.write_receipt(archive, dict(receipt, duration=float(constant)))
                self.assert_refused(self.aggregate(), f"invalid JSON constant {constant}")

    def test_aggregate_rejects_foreign_host_or_missing_toolchain(self):
        archive, receipt = next(iter(self.aggregate_fixtures().values()))
        for field, value, message in [("host", {"system": "other", "machine": "other"}, "host evidence"),
                                      ("toolchain", {}, "toolchain evidence")]:
            with self.subTest(field=field):
                changed = copy.deepcopy(receipt)
                changed[field] = value
                self.write_receipt(archive, changed)
                self.assert_refused(self.aggregate(), message)

    def test_aggregate_rejects_rust_or_cargo_version_drift(self):
        target, (archive, receipt) = next(iter(self.aggregate_fixtures().items()))
        for field, value in [
            ("rustc_verbose", f"rustc 1.100.0 (fixture)\nhost: {target}\nrelease: 1.100.0"),
            ("cargo", "cargo 1.100.0 (fixture)"),
        ]:
            with self.subTest(field=field):
                changed = copy.deepcopy(receipt)
                changed["toolchain"][field] = value
                self.write_receipt(archive, changed)
                self.assert_refused(self.aggregate(), f"toolchain evidence must match {TOOLCHAIN}")

    def test_aggregate_rejects_tampered_archive_even_with_updated_checksum(self):
        archive, _ = next(iter(self.aggregate_fixtures().values()))
        archive.write_bytes(archive.read_bytes() + b"tamper")
        archive.with_name(archive.name + ".sha256").write_text(f"{sha256(archive.read_bytes())}  {archive.name}\n", encoding="utf-8")
        result = self.run_workflow("Verify binary identity and checksums")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("archive_sha256 mismatch", result.stderr)

    def test_workflow_rejects_plaintext_even_with_consistent_checksums(self):
        self.aggregate_fixtures(plaintext=True)
        result = self.run_workflow("Verify binary identity and checksums")
        self.assertNotEqual(result.returncode, 0, "checksum-only verification accepted four ordinary text files:\n" + result.stdout)
        self.assertIn("invalid release archive", result.stderr)

    def test_workflow_requires_locked_build_and_native_smoke_before_upload(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        build = text.split("  build-binaries:", 1)[1].split("  verify-binaries:", 1)[0]
        self.assertIn(f'RUSTUP_TOOLCHAIN: "{TOOLCHAIN}"', build)
        self.assertIn("toolchain: ${{ env.RUSTUP_TOOLCHAIN }}", build)
        self.assertLess(build.index("name: Install Rust"), build.index("name: Record runner and target"))
        self.assertIn("persist-credentials: false", build)
        self.assertLess(build.index("*source_python"), build.index("run: *check_release_source"))
        self.assertLess(build.index("run: *check_release_source"), build.index("name: Install Rust"))
        self.assertNotIn("actions/cache", build)
        self.assertIn('cargo fetch --locked --target "$TARGET"', build)
        self.assertIn('cargo build --locked --release --target "$TARGET" -p shipper --offline', build)
        self.assertLess(build.index("name: Smoke packaged release executable"), build.index("name: Upload artifact"))
        self.assertNotIn("continue-on-error", build)
        self.assertIn("target/reviewed-binaries/shipper-*", text)

    def test_release_pins_approval_and_staged_artifact(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        gate = text.split("  release-identity-gate:\n", 1)[1].split("  build-binaries:", 1)[0]
        verify = text.split("  verify-binaries:\n", 1)[1].split("  msrv-gate:", 1)[0]
        publish = text.split("  publish-crates-io:\n", 1)[1].split("  create-release:", 1)[0]
        release = text.split("  create-release:\n", 1)[1].split("  release-rehearse:", 1)[0]
        self.assertIn("APPROVED_BINARY_SET: ${{ vars.SHIPPER_APPROVED_BINARY_SET }}", gate)
        self.assertIn("approved_binary_set: ${{ steps.binary-approval.outputs.approved_binary_set }}", gate)
        self.assertIn("APPROVED_BINARY_SET: ${{ needs.release-identity-gate.outputs.approved_binary_set }}", verify)
        self.assertIn("env: *binary_approval", release)
        self.assertIn("reviewed_artifact_id: ${{ steps.stage.outputs.artifact-id }}", verify)
        for job in (publish, release):
            self.assertIn("needs.verify-binaries.outputs.reviewed_artifact_id != ''", job.split("    runs-on:")[0])
        self.assertIn("artifact-ids: ${{ needs.verify-binaries.outputs.reviewed_artifact_id }}", release)
        self.assertNotIn("pattern:", release)
        self.assertNotIn("artifacts/**", release)
        self.assertIn("target/reviewed-binaries/shipper-*", release)
        self.assertIn("fail_on_unmatched_files: true", release)
        self.assertNotIn("continue-on-error:", verify + release)
        for block, order in (
            (verify, ["verify_binary.py aggregate", "reviewed_binaries.py record", "name: release-binary-smoke",
                      "reviewed_binaries.py select", "name: reviewed-release-binaries"]),
            (release, ["Download reviewed release archives", "reviewed_binaries.py verify", "softprops/action-gh-release"])
        ):
            positions = [block.index(token) for token in order]
            self.assertEqual(positions, sorted(positions))

        valid = "89:1:sha256:" + "a" * 64
        for value in (valid, "", "89:0:sha256:" + "a" * 64, "0" + valid, valid + "\ninjected=x", valid[:-1]):
            self.output.unlink(missing_ok=True)
            result = subprocess.run(["bash", "-c", workflow_step("Bind reviewed binary dispatch")],
                                    env={**self.env, "APPROVED_BINARY_SET": value, "GITHUB_OUTPUT": str(self.output)},
                                    text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode == 0, value == valid)
            if value == valid:
                self.assertEqual(self.output.read_text(), "approved_binary_set=" + valid + "\n")
            else:
                self.assertFalse(self.output.exists())

    def test_reviewed_binary_handoff(self):
        # Actual producer, selection CLI and final consumer. Only the GitHub
        # transport, archive headers and native receipts are fixtures.
        folder = Path(self.storage.name) / "responses"
        folder.mkdir()
        gh = folder / "gh"
        gh.write_text("#!" + sys.executable + "\n" + """
import os, sys
from pathlib import Path
assert sys.argv[1:4] == ["api", "--method", "GET"]
prefix = "repos/EffortlessMetrics/shipper/actions/"
assert sys.argv[4].startswith(prefix)
path = sys.argv[4][len(prefix):].replace("/", "_")
sys.stdout.buffer.write((Path(os.environ["RESPONSE_DIR"]) / path).read_bytes())
""")
        gh.chmod(0o755)
        repo = "EffortlessMetrics/shipper"
        workflow = ".github/workflows/release.yml"
        env = {**self.env, "PATH": str(folder) + os.pathsep + os.environ["PATH"], "RESPONSE_DIR": str(folder),
               "APPROVAL_RECORD_REF": "review", "APPROVAL_RECORD_SHA": "fixture", "APPROVED_REGISTRY": "crates-io",
               "GITHUB_REPOSITORY": repo, "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_SHA": self.sha,
               "GITHUB_WORKFLOW_REF": f"{repo}/{workflow}@refs/tags/review", "GITHUB_WORKFLOW_SHA": self.sha,
               "GITHUB_RUN_ID": "89", "GITHUB_RUN_ATTEMPT": "1", "DISPATCH_MODE": "binaries"}
        env["APPROVED_AUTH_POSTURE"] = "trusted_publishing"
        stage = self.repo / "target/reviewed-binaries"

        def command(*args, success=True, **changes):
            result = subprocess.run([sys.executable, "-IB", "scripts/release/reviewed_binaries.py", *args],
                                    cwd=self.repo, env={**env, **changes}, capture_output=True, timeout=30)
            self.assertEqual(result.returncode == 0, success, result.stderr)
            if not success and args == ("select",):
                self.assertFalse(stage.exists())
            return result.stdout

        def respond(path, data):
            (folder / path.replace("/", "_")).write_bytes(data if isinstance(data, bytes) else json.dumps(data).encode())

        run = dict(id=89, run_attempt=1, repository={"full_name": repo}, head_repository={"full_name": repo},
                   path=workflow, event="workflow_dispatch", head_sha=self.sha, head_branch="review",
                   status="completed", conclusion="success")
        jobs, artifacts = [], []
        job_path = "runs/89/attempts/1/jobs?per_page=100"
        artifact_path = "runs/89/artifacts?per_page=100"

        def bundle(name, job, step, members):
            data = io.BytesIO()
            with zipfile.ZipFile(data, "w") as z:
                for filename, raw in members.items():
                    z.writestr(filename, raw)
            raw = data.getvalue()
            artifact_id = len(artifacts) + 101
            respond(f"artifacts/{artifact_id}/zip", raw)
            jobs.append(dict(id=artifact_id + 10, name=job, run_id=89, run_attempt=1, head_sha=self.sha,
                             status="completed", conclusion="success", steps=[
                                 dict(name=step, number=11, status="completed", conclusion="success",
                                      started_at="2026-11-01T01:59:59-04:00", completed_at="2026-11-01T01:00:02-05:00")]))
            artifacts.append(dict(id=artifact_id, name=name, size_in_bytes=len(raw), digest="sha256:" + sha256(raw),
                                  created_at="2026-11-01T06:00:00Z", expires_at="2099-12-01T06:00:00Z", expired=False,
                                  workflow_run=dict(id=89, head_sha=self.sha)))

        fixtures = self.aggregate_fixtures()
        self.assert_pass(self.run_workflow("Verify binary identity and checksums"))
        summary = self.repo / "target/policy/release-binary-smoke.json"
        for field, value in (("DISPATCH_MODE", "rehearse"), ("GITHUB_EVENT_NAME", "push"),
                             ("GITHUB_WORKFLOW_SHA", "b" * 40), ("GITHUB_REPOSITORY", "wrong/repo")):
            command("record", success=False, **{field: value})
        for ref in ("refs/heads/main", "refs/heads/review", "refs/tags/main", "refs/tags/v0.5.0",
                    "refs/tags/refs/heads/main", "refs/tags/" + self.sha, "b" * 40):
            command("record", success=False, GITHUB_WORKFLOW_REF=f"{repo}/{workflow}@" + ref)
        command("record")
        identity = dict(schema_version="shipper.release_identity.v1", approved_sha=self.sha, approved_tree=self.tree,
                        approved_version=VERSION, tag=None, registry="crates-io", approval_record_ref="review",
                        approval_record_sha="fixture", auth_posture=env["APPROVED_AUTH_POSTURE"],
                        preflight_authority_policy="require_proven")
        bundle("release-identity-gate", "Release identity gate", "Retain sanitized identity evidence",
               {"release-identity.json": json.dumps(identity)})
        bundle("release-binary-smoke", "Verify release binaries", "Retain packaged executable verification",
               {summary.name: summary.read_bytes()})
        for target, (archive, _) in fixtures.items():
            metadata = archive.with_name(archive.name + ".metadata.json")
            metadata.write_text(json.dumps({**json.loads(metadata.read_text()), "runner": RUNNERS[target]}))
            bundle("shipper-" + target, "Build " + target, "Upload artifact",
                   {path.name: path.read_bytes() for path in archive.parent.iterdir()})

        respond("runs/89", run)
        respond(job_path, {"total_count": len(jobs), "jobs": jobs})
        respond(artifact_path, {"total_count": len(artifacts), "artifacts": artifacts})
        raw = command("inspect", "--run-id", "89", "--attempt", "1")
        self.assertEqual(len(json.loads(raw)["assets"]), 16)
        env["APPROVED_BINARY_SET"] = "89:1:sha256:" + sha256(raw)
        command("select", success=False, APPROVED_BINARY_SET="89:1:sha256:" + "0" * 64)
        command("select", success=False, APPROVAL_RECORD_SHA="changed")
        command("select", success=False, APPROVED_PREFLIGHT_AUTHORITY="public_owners_unverified")
        command("select", success=False, APPROVED_PREFLIGHT_AUTHORITY="allow_any_gap")

        for path, data, attr, values in [
            ("runs/89", run, "event", ["push"]),
            ("runs/89", run, "run_attempt", [2]),
            ("runs/89", run, "conclusion", ["failure"]),
            ("runs/89", run, "head_branch", ["different"]),
            ("runs/89", run, "head_repository", [{"full_name": "fork/release"}]),
            ("runs/89", run, "head_sha", ["b" * 40]),
            (job_path, jobs[0]["steps"][0], "conclusion", ["skipped", "failure"]),
            (job_path, jobs[0]["steps"][0], "number", [0]),
            (job_path, jobs[0], "run_attempt", [2]),
            (artifact_path, artifacts[0], "expired", [True]),
            (artifact_path, artifacts[0], "expires_at", ["2000-01-01T00:00:00Z", "2099-01-01T01:00:00"]),
            (artifact_path, artifacts[0], "created_at", ["2026-11-01T05:59:50Z"]),
            (artifact_path, artifacts[0], "digest", [None, "sha256:" + "c" * 64]),
            (artifact_path, artifacts[0], "id", [artifacts[1]["id"]]),
            (artifact_path, artifacts[0], "name", [artifacts[1]["name"]]),
        ]:
            for value in values:
                with self.subTest(endpoint=path, field=attr, value=value):
                    before = data[attr]
                    data[attr] = value
                    current = {"runs/89": run, job_path: {"total_count": len(jobs), "jobs": jobs},
                               artifact_path: {"total_count": len(artifacts), "artifacts": artifacts}}[path]
                    respond(path, current)
                    command("inspect", "--run-id", "89", "--attempt", "1", success=False)
                    data[attr] = before
                    respond(path, current)

        # A provider digest authenticates a ZIP, not its inner file set.
        item = artifacts[0]
        endpoint = f"artifacts/{item['id']}/zip"
        original_zip = (folder / endpoint.replace("/", "_")).read_bytes()
        for extra_name in ("../release-identity.json", "unexpected.json", "release-identity.json"):
            broken = io.BytesIO()
            with zipfile.ZipFile(broken, "w") as z:
                z.writestr(extra_name, b'{"tag": null, "tag": "unexpected"}')
            changed = broken.getvalue()
            respond(endpoint, changed)
            respond(artifact_path, {"total_count": len(artifacts), "artifacts": [
                dict(item, size_in_bytes=len(changed), digest="sha256:" + sha256(changed)), *artifacts[1:]]})
            command("inspect", "--run-id", "89", "--attempt", "1", success=False)
        respond(artifact_path, {"total_count": len(artifacts), "artifacts": artifacts})
        respond(endpoint, original_zip[:-1])
        command("inspect", "--run-id", "89", "--attempt", "1", success=False)
        respond(endpoint, original_zip)

        # A second valid build from the same commit can have a different
        # archive hash even when only the gzip timestamp has changed.
        original, receipt = fixtures["x86_64-unknown-linux-gnu"]
        expected = original.read_bytes()
        original.write_bytes(expected[:4] + bytes([expected[4] ^ 1]) + expected[5:])
        rebuilt = sha256(original.read_bytes())
        self.write_receipt(original, dict(receipt, archive_sha256=rebuilt))
        original.with_name(original.name + ".sha256").write_text(f"{rebuilt} *{original.name}\n")
        self.assert_pass(self.run_workflow("Verify binary identity and checksums"))
        self.assertIn(rebuilt, summary.read_text())
        # Selection must still consume the earlier approved bytes.
        command("select")
        staged = stage / original.name
        self.assertEqual(staged.read_bytes(), expected)
        self.assertEqual((stage / "reviewed-binaries.json").read_bytes(), raw)
        command("verify")
        extra = stage / "shipper-surprise.zip"
        extra.write_bytes(expected)
        command("verify", success=False)
        extra.unlink()
        staged.write_bytes(original.read_bytes())
        command("verify", success=False)
        staged.unlink()
        command("verify", success=False)


class SourceIdentityProof(unittest.TestCase):
    """Real Git/source-binding controls; no Rust toolchain or native smoke claim."""

    def setUp(self):
        storage = tempfile.TemporaryDirectory(prefix="shipper-source-identity-")
        self.addCleanup(storage.cleanup)
        self.root = Path(storage.name)
        self.env = {key: value for key, value in os.environ.items() if not key.upper().startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.helper = ROOT / "scripts/release/verify_binary.py"
        self.repo = self.make_repo("approved")
        self.other = self.make_repo("other")
        self.sha = self.git(self.repo, "rev-parse", "HEAD")
        self.tree = self.git(self.repo, "rev-parse", "HEAD^{tree}")
        self.lock_digest = sha256((self.repo / "Cargo.lock").read_bytes())
        self.assertNotEqual(self.sha, self.git(self.other, "rev-parse", "HEAD"))

    def git(self, cwd, *args):
        return checked(["git", *args], cwd=cwd, env=self.env)

    def make_repo(self, name):
        repo = self.root / name
        repo.mkdir()
        self.git(repo, "init", "--quiet")
        for key, value in {"user.name": "Source identity fixture", "user.email": "fixture@example.invalid",
                           "commit.gpgsign": "false"}.items():
            self.git(repo, "config", key, value)
        (repo / "Cargo.lock").write_text("version = 4\n", encoding="utf-8")
        (repo / "source.txt").write_text(name + "\n", encoding="utf-8")
        self.git(repo, "add", "Cargo.lock", "source.txt")
        self.git(repo, "commit", "--quiet", "-m", "source identity fixture")
        return repo

    def redirected(self, repo):
        return {**self.env, "GIT_DIR": str(repo / ".git"), "GIT_WORK_TREE": str(repo)}

    def source(self, *, cwd=None, env=None, sha=None, tree=None):
        # Run the actual helper in a fresh process; verify it leaves its own
        # caller environment untouched rather than masking later checks.
        script = ('import os,runpy,sys; before=dict(os.environ); '
                  'm=runpy.run_path(sys.argv[1]); '
                  'result=m["source_identity"](sys.argv[2],sys.argv[3]); '
                  'assert dict(os.environ)==before; print(result)')
        return subprocess.run([sys.executable, "-c", script, str(self.helper), sha or self.sha, tree or self.tree],
                              cwd=cwd or self.repo, env=env or self.env, capture_output=True, text=True, timeout=30)

    def assert_source_pass(self, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout.strip(), self.lock_digest)

    def assert_source_refused(self, result, message):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(message, result.stderr)

    def test_clean_checkout_matches_approval(self):
        self.assert_source_pass(self.source())

    def test_wrong_checkout_cannot_borrow_approved_git_context(self):
        self.assert_source_refused(self.source(cwd=self.other, env=self.redirected(self.repo)), "source SHA differs")

    def test_correct_checkout_ignores_foreign_git_context_and_config(self):
        env = {**self.redirected(self.other), "GIT_INDEX_FILE": str(self.other / ".git/index"),
               "GIT_COMMON_DIR": str(self.other / ".git"),
               "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.worktree", "GIT_CONFIG_VALUE_0": str(self.other)}
        self.assert_source_pass(self.source(env=env))

    def test_wrong_sha_and_tree_are_rejected(self):
        for args, message in [({"sha": "0" * 40}, "source SHA differs"),
                              ({"tree": "0" * 40}, "source tree differs")]:
            with self.subTest(args=args):
                self.assert_source_refused(self.source(**args), message)

    def test_nonrepository_cannot_borrow_approved_git_context(self):
        outside = self.root / "outside"
        outside.mkdir()
        shutil.copyfile(self.repo / "Cargo.lock", outside / "Cargo.lock")
        self.assert_source_refused(self.source(cwd=outside, env=self.redirected(self.repo)), "source root read failed")

    def test_nested_lockfile_is_not_the_checkout_root(self):
        nested = self.repo / "nested"
        nested.mkdir()
        shutil.copyfile(self.repo / "Cargo.lock", nested / "Cargo.lock")
        self.assert_source_refused(self.source(cwd=nested), "checkout root")

    def test_unstaged_and_staged_changes_are_rejected(self):
        for filename in ["source.txt", "Cargo.lock"]:
            path = self.repo / filename
            original = path.read_bytes()
            for staged in [False, True]:
                with self.subTest(filename=filename, staged=staged):
                    path.write_bytes(original + b"changed\n")
                    if staged:
                        self.git(self.repo, "add", filename)
                    self.assert_source_refused(self.source(), "immutability check failed")
                    self.git(self.repo, "restore", "--source=HEAD", "--staged", "--worktree", "--", filename)

    def stage_change_then_restore_worktree(self, filename):
        """Leave a real dirty index whose change cancels in HEAD-to-worktree diff."""
        path = self.repo / filename
        original = path.read_bytes()
        path.write_bytes(original + b"staged-only difference\n")
        self.git(self.repo, "add", "--", filename)
        path.write_bytes(original)
        # The old check genuinely sees no final difference; the index does.
        self.git(self.repo, "diff", "--exit-code", "HEAD", "--", filename)
        self.assertIn(filename, self.git(self.repo, "diff", "--cached", "--name-only", "HEAD", "--"))

    def test_staged_changes_cannot_hide_behind_restored_worktree(self):
        for filename in ["source.txt", "Cargo.lock"]:
            with self.subTest(filename=filename):
                self.stage_change_then_restore_worktree(filename)
                try:
                    self.assert_source_refused(self.source(), "staged source/Cargo.lock immutability check failed")
                finally:
                    self.git(self.repo, "restore", "--source=HEAD", "--staged", "--worktree", "--", filename)

    def test_staged_refusal_ignores_foreign_clean_index(self):
        self.stage_change_then_restore_worktree("source.txt")
        env = {**self.env, "GIT_INDEX_FILE": str(self.other / ".git/index")}
        self.assert_source_refused(self.source(env=env), "staged source/Cargo.lock immutability check failed")

    def test_hidden_index_flags_cannot_hide_modified_tracked_source(self):
        # The initial helper accepted assume-unchanged and skip-worktree changes
        # because Git intentionally hides them from both diff modes.
        for filename in ["source.txt", "Cargo.lock"]:
            path = self.repo / filename
            original = path.read_bytes()
            for flag in ["assume-unchanged", "skip-worktree"]:
                with self.subTest(filename=filename, flag=flag):
                    self.git(self.repo, "update-index", f"--{flag}", "--", filename)
                    path.write_bytes(original + b"hidden source change\n")
                    try:
                        self.git(self.repo, "diff", "--exit-code", "HEAD", "--", filename)
                        self.git(self.repo, "diff", "--cached", "--exit-code", "HEAD", "--", filename)
                        tag = self.git(self.repo, "ls-files", "-v", "--", filename)
                        self.assertNotEqual(tag[:1], "H")
                        self.assert_source_refused(
                            self.source(),
                            "tracked source index flags prevent complete immutability verification",
                        )
                    finally:
                        self.git(self.repo, "update-index", "--no-assume-unchanged", "--", filename)
                        self.git(self.repo, "update-index", "--no-skip-worktree", "--", filename)
                        path.write_bytes(original)

    @unittest.skipIf(os.name != "posix", "POSIX shell clean-filter fixture")
    def test_raw_lock_bytes_refuse_clean_filter_masking(self):
        # HEAD and the index contain the original lock; the local clean
        # filter falsely normalizes modified bytes back to the approved text.
        self.git(self.repo, "config", "filter.mask.clean", "sh -c 'printf \"version = 4\\\\n\"'")
        attr = self.repo / ".git" / "info" / "attributes"
        attr.parent.mkdir(exist_ok=True)
        attr.write_text("Cargo.lock filter=mask\n", encoding="utf-8")
        lock = self.repo / "Cargo.lock"
        lock.write_text("version = 4\n# changed raw bytes\n", encoding="utf-8")
        self.assert_source_refused(self.source(), "Cargo.lock bytes differ from the approved blob")

    @unittest.skipIf(os.name != "posix", "POSIX symlink fixture")
    def test_approved_symlink_lockfile_is_refused(self):
        lock = self.repo / "Cargo.lock"
        target = self.repo / "real-lockfile"
        target.write_bytes(lock.read_bytes())
        lock.unlink()
        lock.symlink_to(target.name)
        self.git(self.repo, "add", "Cargo.lock", "real-lockfile")
        self.git(self.repo, "commit", "--quiet", "-m", "symlink lockfile witness")
        sha = self.git(self.repo, "rev-parse", "HEAD")
        tree = self.git(self.repo, "rev-parse", "HEAD^{tree}")
        self.assert_source_refused(self.source(sha=sha, tree=tree),
                                   "approved Cargo.lock must not be a symlink")

    @unittest.skipIf(os.name != "posix", "POSIX-only Git clean-filter fixture")
    def test_raw_other_source_bytes_cannot_be_hidden_by_clean_filter(self):
        # Git diff HEAD succeeds because the filter restores the committed
        # source bytes. The actual working file must still be rejected.
        cleaner = self.repo / ".git" / "clean mask.sh"
        cleaner.write_text('#!/bin/sh\nprintf "approved\\n"\n', encoding="utf-8")
        cleaner.chmod(0o755)
        self.git(self.repo, "config", "filter.mask.clean", shlex.quote(str(cleaner)))
        (self.repo / ".git" / "info" / "attributes").write_text(
            "source.txt filter=mask\n", encoding="utf-8"
        )
        (self.repo / "source.txt").write_text("UNAPPROVED_SOURCE();\n", encoding="utf-8")
        self.git(self.repo, "diff", "--exit-code", "HEAD", "--", "source.txt")
        self.git(self.repo, "diff", "--cached", "--exit-code", "HEAD", "--", "source.txt")
        self.assert_source_refused(self.source(), "tracked source raw bytes differ from approved Git tree")

    @unittest.skipIf(os.name != "posix", "POSIX-only Git symlink fixture")
    def test_tracked_source_symlink_is_refused_even_if_checkout_is_clean(self):
        original = (self.repo / "source.txt").read_bytes()
        (self.repo / "source.txt").unlink()
        (self.repo / "source-target.txt").write_bytes(original)
        (self.repo / "source.txt").symlink_to("source-target.txt")
        self.git(self.repo, "add", "source.txt", "source-target.txt")
        self.git(self.repo, "commit", "--quiet", "-m", "symlinked tracked source")
        sha = self.git(self.repo, "rev-parse", "HEAD")
        tree = self.git(self.repo, "rev-parse", "HEAD^{tree}")
        self.assert_source_refused(self.source(sha=sha, tree=tree), "unsupported tracked source file mode")

    def test_detached_worktree_ignores_foreign_git_context(self):
        worktree = self.root / "detached"
        self.git(self.repo, "worktree", "add", "--quiet", "--detach", str(worktree), self.sha)
        self.assertTrue((worktree / ".git").is_file())
        self.assert_source_pass(self.source(cwd=worktree, env=self.redirected(self.other)))

    def test_replacement_objects_do_not_change_approved_tree(self):
        (self.repo / "source.txt").write_text("replacement\n", encoding="utf-8")
        self.git(self.repo, "add", "source.txt")
        self.git(self.repo, "commit", "--quiet", "-m", "replacement fixture")
        replacement = self.git(self.repo, "rev-parse", "HEAD")
        self.git(self.repo, "reset", "--hard", self.sha)
        self.git(self.repo, "replace", self.sha, replacement)
        self.assert_source_pass(self.source())

    @unittest.skipIf(os.name != "posix", "POSIX-only Git helper shell fixture")
    def test_repository_helpers_cannot_hide_changed_source(self):
        helper = self.repo / "helper.sh"
        marker = self.repo / "helper.sh.marker"
        helper.write_text('#!/bin/sh\nprintf invoked >> "$0.marker"\nprintf "constant\\n"\n', encoding="utf-8")
        helper.chmod(0o755)
        attributes = self.repo / ".git/info/attributes"
        attributes.parent.mkdir(exist_ok=True)
        attributes.write_text("source.txt diff=helper\n", encoding="utf-8")
        for key in ["diff.external", "core.fsmonitor", "diff.helper.textconv"]:
            self.git(self.repo, "config", key, "./helper.sh")
        (self.repo / "source.txt").write_text("changed source\n", encoding="utf-8")
        self.assert_source_refused(self.source(), "immutability check failed")
        self.assertFalse(marker.exists(), "source proof must not execute repository Git helpers")
        # A real Git control proves the configured helper is reachable; absence
        # of a marker above must not be explained by a broken shell fixture.
        self.git(self.repo, "diff", "--ext-diff", "HEAD", "--", "source.txt")
        self.assertTrue(marker.exists(), "unisolated Git control must execute the helper")

    def aggregate_source(self, cwd, env):
        # Reuse the established synthetic aggregate protocol. This executes the
        # real CLI/validator, not any target's native Shipper executable.
        artifacts = self.root / "artifacts"
        for target in TARGETS:
            archive = artifacts / f"shipper-{target}" / f"shipper-{target}.{TARGETS[target][0]}"
            data = synthetic_header(target)
            make_archive(archive, target, data)
            receipt = BinaryProof.receipt(self, target, archive, data)
            BinaryProof.write_receipt(self, archive, receipt)
        output = self.root / "aggregate.json"
        result = subprocess.run([sys.executable, str(self.helper), "aggregate", "--artifacts", str(artifacts),
                                 "--approved-sha", self.sha, "--approved-tree", self.tree,
                                 "--approved-version", VERSION, "--output", str(output)],
                                cwd=cwd, env=env, capture_output=True, text=True, timeout=30)
        return result, output

    def test_actual_aggregate_accepts_bound_source_protocol(self):
        result, output = self.aggregate_source(self.repo, self.env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(json.loads(output.read_text(encoding="utf-8"))["source_sha"], self.sha)

    def test_actual_aggregate_refuses_dirty_index_without_receipt(self):
        self.stage_change_then_restore_worktree("Cargo.lock")
        result, output = self.aggregate_source(self.repo, self.env)
        self.assert_source_refused(result, "staged source/Cargo.lock immutability check failed")
        self.assertFalse(output.exists(), "a dirty index must not emit successful aggregate proof")

    def test_actual_aggregate_refuses_hidden_cargo_lock_without_receipt(self):
        self.git(self.repo, "update-index", "--skip-worktree", "--", "Cargo.lock")
        (self.repo / "Cargo.lock").write_bytes(b"unapproved package graph\n")
        # Real Git controls: neither existing diff check observes the change.
        self.git(self.repo, "diff", "--exit-code", "HEAD", "--", "Cargo.lock")
        self.git(self.repo, "diff", "--cached", "--exit-code", "HEAD", "--", "Cargo.lock")
        result, output = self.aggregate_source(self.repo, self.env)
        self.assert_source_refused(result, "tracked source index flags prevent complete immutability verification")
        self.assertFalse(output.exists(), "hidden lockfile changes must not create success evidence")

    def test_actual_aggregate_refuses_foreign_source_without_receipt(self):
        result, output = self.aggregate_source(self.other, self.redirected(self.repo))
        self.assert_source_refused(result, "source SHA differs")
        self.assertFalse(output.exists(), "wrong-checkout aggregate must not emit successful proof")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workflow", type=Path, default=WORKFLOW)
    args, tests = parser.parse_known_args()
    WORKFLOW = args.workflow.resolve()
    unittest.main(argv=[sys.argv[0], *tests], verbosity=2)
