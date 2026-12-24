"""Queue selection uses the full diff and only recognized advisory labels."""

import unittest
from unittest.mock import Mock

import queue_lanes as lanes


class LaneSelection(unittest.TestCase):
    def test_changed_paths(self):
        for path, expected in (
            ("docs/ci/coverage.md", []),
            ("Cargo.lock", ["coverage", "fuzz", "ripr"]),
            ("rust-toolchain.toml", ["fuzz"]),
            ("crates/shipper-cli/src/main.rs", ["coverage", "ripr"]),
            ("crates/shipper-cli/tests/e2e_rehearse.rs", ["coverage", "interrupt", "ripr"]),
            ("crates/shipper-cli/Cargo.toml", ["coverage", "fuzz", "ripr"]),
            ("crates/shipper-core/src/state/locks/mod.rs",
             ["architecture", "coverage", "fuzz", "interrupt", "ripr"]),
            ("crates/shipper/src/lib.rs", ["architecture", "coverage", "fuzz", "ripr"]),
            ("scripts/ci/check-source-guards.py", ["architecture", "workflows"]),
            ("scripts/ci/test_queue_admission.py", ["workflows"]),
            ("scripts/ci/test_fuzz_campaign.py", ["fuzz"]),
            ("xtask/tests/runner_guard_routing.rs", ["ripr", "workflows"]),
            (".github/workflows/fuzz.yml", ["fuzz", "workflows"]),
            (".github/workflows/em-ci-routed-rust.yml", ["workflows"]),
            (".github/actions/sample/action.yaml", ["workflows"]),
            (".github/dependabot.yml", ["workflows"]),
            ("action.yml", ["workflows"]),
            ("fuzz/fuzz_targets/read.rs", ["fuzz"]),
            ("policy/ripr-suppressions.toml", ["ripr"]),
            ("codecov.yml", ["coverage"]),
        ):
            with self.subTest(path=path):
                self.assertEqual(lanes.selected([path]), expected)

    def test_paging_renames_and_output_boundaries(self):
        labels = dict(pageInfo=dict(hasNextPage=False), nodes=[
            dict(name="FULL-ci"), dict(name="mutation"), dict(name="untrusted\nlanes=all")])
        pr = dict(number=458, changedFiles=101, labels=labels)
        first = [dict(filename=f"docs/{i}") for i in range(100)]
        last = [dict(filename="docs/new", previous_filename="crates/shipper-cli/src/help.rs")]
        repo = Mock(side_effect=[first, last])
        self.assertEqual(lanes.plan(pr, repo), dict(lanes=["coverage", "ripr"], labels=["full-ci", "mutation"]))
        self.assertEqual(repo.call_args.args, ("pulls/458/files?per_page=100&page=2",))
        for partial in [[], first[:1]]:
            with self.assertRaises(ValueError):
                lanes.plan(pr, Mock(side_effect=[first, partial]))
        pr["changedFiles"] = 3001
        self.assertEqual(lanes.plan(pr, None)["lanes"], sorted(lanes.PATHS))
        labels["pageInfo"]["hasNextPage"] = True
        with self.assertRaises(ValueError):
            lanes.plan(pr, None)


if __name__ == "__main__":
    unittest.main()
