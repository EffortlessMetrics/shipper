"""Offline controls for target selection, runtime outcomes and artifact reconciliation."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import fuzz_campaign as fuzz


class Selection(unittest.TestCase):
    def test_standalone_fuzz_resolution_matches_workspace(self):
        root = Path(__file__).resolve().parents[2]
        workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
        package = tomllib.loads((root / "fuzz/Cargo.toml").read_text(encoding="utf-8"))["package"]
        # The excluded edition-2021 package inherits neither setting.
        self.assertEqual(package.get("rust-version"), workspace["package"]["rust-version"])
        self.assertEqual(package.get("resolver"), workspace["resolver"])

    def test_week_is_complete_and_bounded(self):
        self.assertEqual(len(fuzz.ROTATION), 7)
        seen = list(fuzz.CORE)
        for day, group in enumerate(fuzz.ROTATION):
            seen.extend(group)
            batches = fuzz.plan("nightly", "", day)
            self.assertEqual(len(batches), 3)
            self.assertEqual({k for b in batches for k in b}, fuzz.CORE.keys() | group.keys())
            self.assertLessEqual(sum(sum(b.values()) for b in batches), 24 * 60)
            self.assertLessEqual(max(sum(b.values()) for b in batches), 9 * 60)
        self.assertCountEqual(seen, fuzz.SEEDS)
        self.assertTrue(all(seeds and all(seeds) for seeds in fuzz.SEEDS.values()))

    def test_invocation_compatibility(self):
        self.assertEqual({k: v for b in fuzz.plan("all", "", 0) for k, v in b.items()},
                         dict.fromkeys(fuzz.CORE, 300))
        self.assertEqual(fuzz.plan("load_state , load_state", "3", 1), [{"load_state": 3}])
        self.assertCountEqual([k for b in fuzz.plan("inventory", "5", 2) for k in b], fuzz.SEEDS)

    def test_invalid_requests(self):
        for target in ("", "unknown", "load_state,", "--version", "../other", "all\nslot=x"):
            with self.subTest(target=target), self.assertRaises(ValueError):
                fuzz.plan(target, "", 0)
        for duration in ("0", "-1", "1.5", "18001", "2\n", "2h", "9999999"):
            with self.subTest(duration=duration), self.assertRaises(ValueError):
                fuzz.plan("load_state", duration, 0)
        with self.assertRaisesRegex(ValueError, "five hours"):
            fuzz.plan("inventory", "1800", 0)

    @patch("fuzz_campaign.subprocess.check_output", return_value=b'{"packages":[]}')
    def test_manifest_drift(self, _):
        with self.assertRaisesRegex(ValueError, "reconcile manifest"):
            fuzz.inventory()


LOG = "#7\tDONE   cov: 42 ft: 50\nDone 7 runs in 2 second(s)\nstat::number_of_executed_units: 7\n"


class Campaign(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.worker = self.root / "fuzz-2-0"
        self.name = "load_state"
        self.target = self.worker / self.name
        self.batch = {self.name: 2}
        self.enterContext(patch.dict(os.environ, GITHUB_SHA="a" * 40, GITHUB_RUN_ID="99",
                                     GITHUB_RUN_ATTEMPT="2", PLAN_ATTEMPT="2", COMPILE_RESULT="success",
                                     FUZZ_RESULT="success"))

    def produce(self, status=0, slot=0, wall=3.5):
        lock = self.root / "fixtures.lock"
        lock.write_text("version = 4")

        def command(args, stdout, stderr):
            self.assertEqual(args[:4], ["cargo", "fuzz", "run", self.name])
            self.assertIn("-max_total_time=2", args)
            stdout.write(LOG.encode())
            (Path(args[4]) / "new").write_bytes(b"new input")
            return subprocess.CompletedProcess(args, status)

        with (
            patch.object(subprocess, "check_output", side_effect=["rustc nightly", "cargo-fuzz 1"]),
            patch.object(subprocess, "run", command),
            patch("fuzz_campaign.time.monotonic", side_effect=[0.0, wall]),
            patch("builtins.print"),
        ):
            fuzz.run(self.root / f"fuzz-2-{slot}", self.batch, slot, lock)

    def verify(self):
        return fuzz.check(self.root, [self.batch])

    def test_replay_receipt(self):
        self.produce()
        self.assertIn("| load_state | 2 | 7 | 2 |", self.verify())
        self.assertIn("1 → 2", self.verify())
        with self.assertRaisesRegex(ValueError, "target list"):
            fuzz.check(self.root, [{"state_load": 2}])

    def test_nonzero_exit_even_with_complete_log(self):
        with self.assertRaisesRegex(ValueError, "failed targets"):
            self.produce(124)
        self.assertEqual((self.worker / "Cargo.lock").read_text(), "version = 4")
        with self.assertRaisesRegex(ValueError, "failed targets"):
            self.verify()

    def test_instant_success_with_replayed_log(self):
        with self.assertRaisesRegex(ValueError, "failed targets"):
            self.produce(wall=0.1)

    def test_no_run_controls(self):
        for log in ("", LOG.replace("7", "0"), LOG.replace("42", "0"), LOG.replace("2 second", "1 second"),
                    LOG.split("stat::")[0], LOG + LOG, LOG.replace("units: 7", "units: 8")):
            with self.subTest(log=log), self.assertRaises(ValueError):
                fuzz.read_stats(log, 2)

    def test_reject_skips_and_stale_attempts(self):
        self.produce()
        for key in ("COMPILE_RESULT", "FUZZ_RESULT"):
            for result in ("skipped", "cancelled", "failure", ""):
                with patch.dict(os.environ, {key: result}), self.assertRaisesRegex(ValueError, "must succeed"):
                    self.verify()
        for key in ("GITHUB_SHA", "GITHUB_RUN_ID"):
            with patch.dict(os.environ, {key: "other"}), self.assertRaisesRegex(ValueError, "wrong run"):
                self.verify()
        with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="3", PLAN_ATTEMPT="3"), self.assertRaises(FileNotFoundError):
            self.verify()

    def test_partial_rerun_after_all_workers_failed(self):
        self.produce()
        for attempt in ("", "1"):
            with patch.dict(os.environ, PLAN_ATTEMPT=attempt):
                with self.assertRaisesRegex(ValueError, "re-run all jobs"):
                    self.verify()
                with self.assertRaisesRegex(ValueError, "re-run all jobs"):
                    self.produce(slot=1)
                self.assertFalse((self.root / "fuzz-2-1").exists())

    def test_missing_or_changed_artifacts(self):
        self.produce()
        for path in (self.worker / "report.json", self.worker / "Cargo.lock", self.target / "fuzz.log",
                     self.target / "corpus/seed-0", self.target / "corpus/new"):
            data = path.read_bytes()
            path.unlink()
            with self.subTest(path=path), self.assertRaises((FileNotFoundError, ValueError)):
                self.verify()
            path.write_bytes(data)
        report = self.worker / "report.json"
        record = json.loads(report.read_text())
        record["results"][self.name]["executions"] += 1
        report.write_text(json.dumps(record))
        with self.assertRaisesRegex(ValueError, "disagrees"):
            self.verify()

    def test_worker_dependency_drift(self):
        self.produce()
        self.produce(slot=1)
        (self.root / "fuzz-2-1/Cargo.lock").write_bytes(b"different")
        path = self.root / "fuzz-2-1/report.json"
        report = json.loads(path.read_text())
        report["lock_sha256"] = fuzz.sha(b"different")
        path.write_text(json.dumps(report))
        with self.assertRaisesRegex(ValueError, "different compilers"):
            fuzz.check(self.root, [self.batch, self.batch])

    def test_single_worker_truncation_and_short_clock(self):
        self.produce()
        path = self.worker / "report.json"
        report = json.loads(path.read_text())
        report["results"][self.name]["wall_seconds"] = 0.01
        path.write_text(json.dumps(report))
        with self.assertRaisesRegex(ValueError, "disagrees"):
            self.verify()
        (self.worker / "Cargo.lock").write_bytes(b"v")
        with self.assertRaisesRegex(ValueError, "lockfile digest"):
            self.verify()

    def test_unexpected_target(self):
        self.produce()
        (self.worker / "extra/crashes").mkdir(parents=True)
        (self.worker / "extra/crashes/crash-1").write_bytes(b"x")
        with self.assertRaisesRegex(ValueError, "target list"):
            self.verify()

    def test_crash_with_and_without_reproducer(self):
        self.produce()
        (self.target / "fuzz.log").write_text(LOG + "Test unit written to crash-1\n")
        with self.assertRaisesRegex(ValueError, "reproducer missing"):
            self.verify()
        (self.target / "crashes/crash-1").write_bytes(b"x")
        with self.assertRaisesRegex(ValueError, "crash input retained"):
            self.verify()
