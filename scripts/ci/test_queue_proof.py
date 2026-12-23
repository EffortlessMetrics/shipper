"""Exercise the working-session proof and the exact review attachment offline."""

from copy import deepcopy
from contextlib import chdir
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import queue_proof as proof


ROOT = Path(__file__).resolve().parents[2]
SUBJECT = dict(repository=proof.REPO, pr=458, base="a" * 40, head="b" * 40, merge_base="c" * 40,
               merge="d" * 40, tree="e" * 40)
TOOLS = dict(cargo=proof.RUST, rustc=proof.RUST, nextest="0.9.154")
NEXT = b""" Nextest run ID dc206c00-6ae3-47a2-bf06-7114f213c0ca with nextest profile: ci
    Starting 1 test across 1 binary
"""
REPORT = b"""<testsuites tests="1" failures="0" errors="0" skipped="0" uuid="dc206c00-6ae3-47a2-bf06-7114f213c0ca">
    <testsuite><testcase name="test"/></testsuite></testsuites>"""
DECISION = "Independent review of the test merge.\nCandidate result: REVIEW_CURRENT\n\n"


class Checkout(unittest.TestCase):
    def test_foreign_git_overrides_and_hidden_edits(self):
        with tempfile.TemporaryDirectory() as folder, chdir(folder):
            env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
            env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")

            def git(*args):
                subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.org",
                                *args], env=env, check=True, capture_output=True)

            git("init", "-b", "main")
            Path("Cargo.lock").write_text("baseline")
            git("add", "Cargo.lock")
            git("commit", "-m", "base")
            git("switch", "-c", "candidate")
            Path("source").write_text("candidate")
            git("add", "source")
            git("commit", "-m", "candidate")
            git("switch", "main")
            git("merge", "--no-ff", "candidate", "-m", "test merge")
            with tempfile.TemporaryDirectory() as other:
                git("worktree", "add", "--detach", other, "HEAD")
                original = Path.cwd()
                with chdir(other), patch.dict(os.environ, GIT_DIR=str(original / ".git"),
                                               GIT_WORK_TREE=str(original)):
                    self.assertEqual(proof.subject(458)["head"], proof.git("rev-parse", "candidate"))
                    Path("source").write_text("wrong checkout")
                    with self.assertRaisesRegex(ValueError, "dirty"):
                        proof.subject(458)
                    for flag in ("assume-unchanged", "skip-worktree"):
                        git("update-index", "--" + flag, "source")
                        with self.assertRaisesRegex(ValueError, "index flags"):
                            proof.subject(458)
                        git("update-index", "--no-" + flag, "source")


class Proof(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.output = Path(folder.name) / "evidence"
        self.target = self.output.parent / "shared-build"
        self.source = self.output.parent / "source"
        self.junit = self.source / "target/nextest/ci/junit.xml"
        self.junit.parent.mkdir(parents=True)
        self.calls = []
        self.targets = []

    def execute(self, args, *, stdout, stderr, check, env):
        self.assertTrue(check)
        self.assertEqual(stderr, subprocess.STDOUT)
        self.calls.append(" ".join(args))
        target = Path(env["CARGO_TARGET_DIR"])
        self.assertTrue(target.is_absolute() and target.is_dir())
        self.assertEqual(env["CARGO_BUILD_BUILD_DIR"], str(target))
        self.assertNotEqual(target, self.target)
        self.targets.append(target)
        if args[1] == "nextest":
            self.junit.write_bytes(REPORT)
            stdout.write(NEXT)
            stdout.flush()
        if args[1] != "fmt":
            stdout.write(b"output\n")

    def prove(self, execute=None, end=SUBJECT):
        with chdir(self.source), patch.object(proof, "subject", side_effect=[SUBJECT, end]), \
                patch.object(proof, "local_env", return_value=dict(CARGO_TARGET_DIR=str(self.target),
                                                                  CARGO_BUILD_BUILD_DIR=str(self.target))), \
                patch.object(proof, "toolchain", return_value=TOOLS), \
                patch("subprocess.run", side_effect=execute or self.execute), patch("builtins.print"):
            proof.prove(458, self.output)

    def test_matches_hosted_gate_and_policy(self):
        workflows = ROOT / ".github/workflows"
        rust = (workflows / "em-ci-routed-rust.yml").read_text()
        policy = (workflows / "ci.yml").read_text()
        pin = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
        self.assertEqual(pin, proof.RUST)
        self.assertIn(f'RUSTUP_TOOLCHAIN: "{pin}"', rust)
        rust_lines = [line.strip().removeprefix("run: ") for line in rust.splitlines()]
        self.assertEqual([line for line in rust_lines if line.startswith("cargo ")],
                         list(proof.RUST_COMMANDS))
        self.assertEqual([line.strip().removeprefix("run: ") for line in policy.splitlines()
                          if line.strip().startswith("run: cargo xtask check-")
                          and "--mode blocking-allowlist" in line], list(proof.POLICY_COMMANDS))

    def test_round_trip_and_recheck_retained_bytes(self):
        self.prove()
        self.assertEqual(self.calls, list(proof.COMMANDS))
        with patch.object(proof, "subject", return_value=SUBJECT):
            body = DECISION + proof.attachment(self.output, "session/reviewer")
            record = proof.reviewed_proof(body.replace("\n", "\r\n"), SUBJECT)
            self.assertEqual(record["proof"]["junit"]["passed"], 1)
            self.assertNotIn("output\n", body)
            with self.assertRaises(FileExistsError):
                proof.prove(458, self.output)
            for name in ("junit.xml", "05.log"):
                path = self.output / name
                data = path.read_bytes()
                path.write_bytes(data + b" ")
                with self.assertRaises(ValueError):
                    proof.attachment(self.output, "session/reviewer")
                path.write_bytes(data)

    def test_failures_and_cancellation_cannot_produce_a_receipt(self):
        for code in (1, -15, 130):
            self.output = self.output.parent / str(code)
            with self.assertRaises(subprocess.CalledProcessError):
                self.prove(subprocess.CalledProcessError(code, "cargo"))
            self.assertFalse((self.output / "receipt.json").exists())

    def test_cancelled_nextest_points_to_its_log(self):
        with patch("sys.argv", ["queue_proof.py", "prove", "458", str(self.output)]), \
                patch.object(proof, "prove", side_effect=subprocess.CalledProcessError(
                    100, proof.RUST_COMMANDS[3].split())), \
                patch("sys.stderr", new_callable=io.StringIO) as error, self.assertRaises(SystemExit):
            proof.main()
        self.assertIn("NOT_PROVEN", error.getvalue())
        self.assertIn("exited with 100", error.getvalue())
        self.assertIn(str(self.output / "04.log"), error.getvalue())

    def test_stale_junit_and_changed_source(self):
        self.junit.write_bytes(REPORT)
        with self.assertRaisesRegex(ValueError, "same run"):
            self.prove(lambda *args, **kwargs: None)
        self.output = self.output.parent / "moved"
        with self.assertRaisesRegex(ValueError, "stale"):
            self.prove(end=dict(SUBJECT, head="f" * 40))
        self.assertFalse((self.output / "receipt.json").exists())

    def test_fresh_build_per_proof_and_cleanup_on_success_and_failure(self):
        self.target.mkdir()
        marker = self.target / "developer-binary"
        marker.write_bytes(b"another checkout")
        self.prove()
        main = self.targets[0]
        package = self.targets[proof.COMMANDS.index("cargo package --workspace --locked --exclude xtask")]
        self.assertNotEqual(main, package)
        self.assertEqual(self.targets.count(main), len(proof.COMMANDS) - 1)
        self.assertFalse(any(path.exists() for path in self.targets))

        def stop_at_package(args, **kwargs):
            self.execute(args, **kwargs)
            if args[1] == "package":
                raise subprocess.CalledProcessError(1, args)

        self.output = self.output.parent / "failure"
        self.targets.clear()
        with self.assertRaises(subprocess.CalledProcessError):
            self.prove(stop_at_package)
        self.assertEqual(len(set(self.targets)), 2)
        self.assertTrue(set(self.targets).isdisjoint({main, package}))
        self.assertFalse(any(path.exists() for path in self.targets))
        self.assertFalse((self.output / "receipt.json").exists())
        self.assertEqual(marker.read_bytes(), b"another checkout")

    @unittest.skipUnless(os.name == "posix", "requires directory symlinks")
    def test_redirected_nextest_store_is_rejected_before_execution(self):
        self.target.mkdir()
        self.junit.parent.rmdir()
        self.junit.parent.symlink_to(self.target, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "redirected nextest"):
            self.prove()
        self.assertFalse(any(cmd.startswith("cargo nextest ") for cmd in self.calls))
        self.assertFalse((self.target / "junit.xml").exists())

    def test_junit_uses_the_workspace_store_and_ignores_other_builds(self):
        cache = self.target / "nextest/ci/junit.xml"
        cache.parent.mkdir(parents=True)
        cache.write_bytes(b"stale result from another checkout")
        self.prove()
        self.assertEqual((self.output / "junit.xml").read_bytes(), REPORT)
        self.assertEqual(cache.read_bytes(), b"stale result from another checkout")

    def test_partial_or_red_junit(self):
        log = self.junit.with_suffix(".log")
        log.write_bytes(NEXT)
        for old, new in [(b'tests="1"', b'tests="2"'), (b'failures="0"', b'failures="1"'),
                         (b'errors="0"', b'errors="1"'), (b'skipped="0"', b'skipped="1"'),
                         (b'dc206c00', b'fb345c11'),
                         (b'name="test"/>', b'name="test"><failure/></testcase>')]:
            self.junit.write_bytes(REPORT.replace(old, new))
            with self.assertRaises(ValueError):
                proof.junit(self.junit, log)

    def test_plural_nextest_count_must_match_the_report(self):
        log = self.junit.with_suffix(".log")
        self.junit.write_bytes(REPORT.replace(b'tests="1"', b'tests="2"').replace(
            b"</testsuite>", b'<testcase name="other"/></testsuite>'))
        log.write_bytes(NEXT)
        with self.assertRaisesRegex(ValueError, "same run"):
            proof.junit(self.junit, log)
        log.write_bytes(NEXT.replace(b"1 test across", b"2 tests across"))
        self.assertEqual(proof.junit(self.junit, log)["passed"], 2)

    def test_reject_stale_incomplete_and_malformed_review(self):
        self.prove()
        receipt = json.loads((self.output / "receipt.json").read_bytes())
        block = proof.render(receipt, "session/reviewer")
        for key in SUBJECT:
            with self.subTest(key=key), self.assertRaises(ValueError):
                proof.reviewed_proof(DECISION + block, {**SUBJECT, key: "different"})
        for body in ("", block, DECISION + block + block, DECISION + block + "x",
                     DECISION.replace("REVIEW_CURRENT", "CHANGES_REQUIRED") + block,
                     "**Candidate result: NOT_PROVEN**\n~~~\n" + DECISION + "~~~\n" + block,
                     DECISION + "  Candidate result: CHANGES_REQUIRED\n" + block,
                     "  **Candidate result: NOT_PROVEN**\n" + DECISION + block,
                     "**Candidate result**: CHANGES_REQUIRED\n" + DECISION + block,
                     "__CHANGES_REQUIRED__\n" + DECISION + block,
                     DECISION + block.replace("session/reviewer", "another", 1),
                     DECISION + block.replace('"pr":458', '"pr":1,"pr":458')):
            with self.assertRaises(ValueError):
                proof.reviewed_proof(body, SUBJECT)
        for change in (
            lambda r: r["results"].pop(),
            lambda r: r["results"].reverse(),
            lambda r: r["results"][1].update(exit=False),
            lambda r: r["results"][2].update(exit=1),
            lambda r: r["results"][3].update(exit="cancelled"),
            lambda r: r["results"][4].update(command="true"),
            lambda r: r["results"][5].update(sha256="not-a-hash"),
            lambda r: r["tools"].update(cargo="1.96.0"),
            lambda r: r["tools"].update(rustc="stable"),
            lambda r: r["junit"].update(passed=0),
            lambda r: r["junit"].pop("sha256"),
        ):
            altered = deepcopy(receipt)
            change(altered)
            with self.assertRaises((ValueError, KeyError)):
                proof.reviewed_proof(DECISION + proof.render(altered, "session/reviewer"), SUBJECT)

    def test_local_toolchain_and_environment(self):
        with patch.dict("os.environ", {"GH_TOKEN": "private", "CARGO_REGISTRY_TOKEN": "private",
                                       "NEXTEST_FILTER_EXPR": "none()", "RUSTC_WRAPPER": "bad",
                                       "CARGO_TARGET_DIR": "foreign", "CARGO_BUILD_BUILD_DIR": "foreign"}), \
                patch("subprocess.check_output", return_value="/bin/rustc"):
            env = proof.local_env()
            self.assertNotIn("GH_TOKEN", env)
            self.assertNotIn("CARGO_REGISTRY_TOKEN", env)
            self.assertNotIn("NEXTEST_FILTER_EXPR", env)
            self.assertNotIn("CARGO_TARGET_DIR", env)
            self.assertNotIn("CARGO_BUILD_BUILD_DIR", env)
            self.assertEqual(env["RUSTC_WRAPPER"], "")
        for tool in (0, 1):
            versions = ["release: 1.95.0", "release: 1.95.0", "release: 0.9.154"]
            versions[tool] = "release: 1.96.0"
            with patch("subprocess.check_output", side_effect=versions), self.assertRaises(ValueError):
                proof.toolchain(env)


if __name__ == "__main__":
    unittest.main()
