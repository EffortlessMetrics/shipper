"""Exercise the checked-in dispatch rules and the result job's actual script."""

from copy import deepcopy
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

import queue_lanes
from queue_lanes import triggers


ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
layout = runpy.run_path(str(ROOT / "scripts/ci/check-full-ci-hosted.py"))
sections = layout["sections"]
ROUTED = "em-ci-routed-rust"
CALLS = {
    "baseline": "ci", "architecture": "architecture-guard", "workflows": "runner-routing-guard",
    "fuzz": "fuzz", "interrupt": "live-runner-interruption-rehearsal",
    "mutation": "mutation", "coverage": "coverage", "ripr": "ripr",
}


def launched(workflows, event):
    # Count even skipped jobs and cheap normalizers as launches. No PR event
    # may match a workflow in the first place, regardless of action or labels.
    return [(name, job) for name, text in workflows.items() if event["name"] in triggers(text)
            for job in sections(sections(text, 0)["jobs"], 2)]


class QueueWorkflows(unittest.TestCase):
    def setUp(self):
        self.files = {p.stem: p.read_text() for p in WORKFLOWS.iterdir() if p.suffix in (".yml", ".yaml")}
        self.jobs = sections(sections(self.files[ROUTED], 0)["jobs"], 2)

    def test_ordinary_pr_events_launch_zero_jobs_including_normalizers(self):
        for action, draft in [("opened", True), ("opened", False), ("ready_for_review", False),
                              ("synchronize", True), ("synchronize", False), ("edited", False),
                              ("reopened", False), ("labeled", False), ("converted_to_draft", True)]:
            for name in ("pull_request", "pull_request_target"):
                with self.subTest(name=name, action=action, draft=draft):
                    self.assertEqual(launched(self.files, dict(name=name, action=action, draft=draft)), [])
        changed = self.files[ROUTED].replace("  merge_group:", "  pull_request:")
        self.assertIn((ROUTED, "result"), launched({ROUTED: changed}, dict(name="pull_request")))
        with self.assertRaises(ValueError):
            triggers("on: [pull_request]\njobs:\n  result:\n")

    def test_only_one_automatic_integration_workflow(self):
        self.assertEqual(set(self.jobs), set(CALLS) | {"queue", "rust_small_github", "recheck", "result"})
        for name, source in self.files.items():
            events = triggers(source)
            expected = set() if name in ("architecture-guard", "queue-admission") else {"workflow_dispatch"}
            if name in CALLS.values():
                expected.add("workflow_call")
            if name in ("ci", "fuzz", "mutation"):
                expected.add("schedule")
            if name == ROUTED:
                expected.add("merge_group")
                self.assertEqual(events["merge_group"], "")
            if name == "queue-admission":
                expected.add("pull_request_review")
                self.assertEqual(events["pull_request_review"].strip(), "types: [submitted]")
            if name == "release":
                expected.add("push")
                self.assertEqual(" ".join(events["push"].split()), "tags: - 'v*.*.*'")
            self.assertEqual(set(events), expected, name)
        for name in ("ci", "native-candidate", "cross-run-recovery-rehearsal", "release", ROUTED):
            self.assertIn("workflow_dispatch", triggers(self.files[name]))

    def test_calls_require_verified_selection_and_no_secrets(self):
        for job, name in CALLS.items():
            fields = sections(self.jobs[job], 4)
            self.assertEqual(set(fields), {"needs", "if", "uses"})
            self.assertEqual(fields["needs"], "queue")
            self.assertEqual(fields["uses"], f"./.github/workflows/{name}.yml")
            conditions = []
            if job in queue_lanes.PATHS:
                conditions.append(f"contains(fromJSON(needs.queue.outputs.lanes || '[]'), '{job}')")
            if job in ("coverage", "mutation"):
                conditions.extend(f"contains(fromJSON(needs.queue.outputs.labels || '[]'), '{label}')"
                                  for label in [job, "full-ci"])
            wanted = "github.event_name == 'merge_group'"
            if conditions:
                clause = " || ".join(conditions)
                wanted += " && " + (f"( {clause} )" if len(conditions) > 1 else clause)
            self.assertEqual(" ".join(fields["if"].removeprefix(">-").split()), wanted, job)
        for job in ("queue", "recheck"):
            fields = sections(self.jobs[job], 4)
            self.assertEqual(fields["runs-on"], "ubuntu-24.04")
            self.assertEqual(fields["timeout-minutes"], "5")
            self.assertEqual(sections(fields["outputs"], 6)["identity"], "${{ steps.verify.outputs.identity }}")
            self.assertNotIn("continue-on-error", self.jobs[job])
            self.assertNotIn("        if:", self.jobs[job])
            self.assertEqual(sections(fields["permissions"], 6),
                             dict.fromkeys(["actions", "checks", "contents", "pull-requests", "statuses"], "read"))
        for key in ("lanes", "labels"):
            self.assertIn(f"      {key}: ${{{{ steps.verify.outputs.{key} }}}}", self.jobs["queue"])

    def test_each_rehearsal_phase_requires_one_pass_and_successful_cargo(self):
        jobs = sections(sections(self.files[CALLS["interrupt"]], 0)["jobs"], 2)
        for phase in ("interrupt", "resume"):
            step, = [s for s in layout["job_steps"](jobs, phase) if "cargo test " in s.get("run", "")]
            script = step["run"].removeprefix("|")
            # An exact filter that no longer matches exits successfully.
            stub = 'cargo() { echo "$SUMMARY"; return "$STATUS"; }\n'
            with tempfile.TemporaryDirectory() as tmp:
                for count, status in [(0, 0), (1, 0), (2, 0), (1, 101)]:
                    summary = f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; 10 filtered out"
                    with self.subTest(phase=phase, count=count, status=status):
                        run = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-c", stub + script],
                                             env=dict(RUNNER_TEMP=tmp, SUMMARY=summary, STATUS=str(status)),
                                             text=True, capture_output=True, timeout=10)
                        self.assertEqual(run.returncode == 0, count == 1 and status == 0, run.stderr)

    def check_result(self, jobs, expected, event="merge_group"):
        script = self.jobs["result"].split("        run: |\n", 1)[1]
        script = "\n".join(line.removeprefix("          ") for line in script.splitlines())
        run = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-c", script],
                             env={"GITHUB_EVENT_NAME": event, "JOBS": json.dumps(jobs)},
                             text=True, capture_output=True, timeout=10)
        self.assertEqual(run.returncode == 0, expected, (jobs, run.stderr))

    def test_real_result_rejects_missing_failed_cancelled_or_regenerated_groups(self):
        jobs = {job: dict(result="skipped") for job in CALLS if job not in ("coverage", "ripr", "mutation")}
        jobs.update(queue=dict(result="success", outputs=dict(identity="a"*64, labels="[]", lanes="[]")),
                    recheck=dict(result="success", outputs=dict(identity="a"*64)),
                    baseline=dict(result="success", outputs=dict(policy="success", audit="success")),
                    rust_small_github=dict(result="success"))
        self.check_result(jobs, True)
        self.check_result(jobs, False, "pull_request")
        self.check_result(dict(rust_small_github=jobs["rust_small_github"]), True, "workflow_dispatch")
        for job in ("queue", "rust_small_github", "baseline", "recheck"):
            changed = deepcopy(jobs)
            del changed[job]
            self.check_result(changed, False)
            for status in ["failure", "cancelled", "skipped", "neutral", "", "unknown"]:
                changed[job] = dict(jobs[job], result=status)
                self.check_result(changed, False)
        for output in ("audit", "policy"):
            changed = deepcopy(jobs)
            changed["baseline"]["outputs"][output] = "skipped"
            self.check_result(changed, False)
        for value in ("", "b"*64):
            changed = deepcopy(jobs)
            changed["recheck"]["outputs"]["identity"] = value
            self.check_result(changed, False)
        jobs["queue"]["outputs"].update(labels='["full-ci"]', lanes=json.dumps(sorted(queue_lanes.PATHS)))
        for name in ("workflows", "interrupt", "fuzz", "architecture"):
            self.check_result(jobs, False)
            jobs[name]["result"] = "success"
        self.check_result(jobs, True)
        for name in ("workflows", "interrupt", "fuzz", "architecture"):
            self.check_result(dict(jobs, **{name: dict(result="skipped")}), False)


if __name__ == "__main__":
    unittest.main()
