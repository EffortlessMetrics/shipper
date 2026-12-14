#!/usr/bin/env python3
"""Execute the documented preflight/publish boundary with a fake CLI.

The shell and jq are the actual guide snippets. Reports are protocol fixtures;
the Rust CLI-consumer tests separately exercise real producers. No registry,
credential exchange, Cargo upload or hosted artifact action runs here.
"""

import copy
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
GUIDE = ROOT / "docs/how-to/run-in-github-actions.md"
TRANSCRIPT = "workspace dry-run: exit_code=0\n\n--- stdout ---\n\n\n--- stderr ---\n\n"


def workspace_summary(sidecar=".shipper/preflight_workspace_verify.txt", transcript=TRANSCRIPT):
    return (f"workspace dry-run: exit_code=0; sidecar={sidecar}; "
            f"sidecar_bytes={len(transcript.encode('utf-8'))}; stderr_tail_summary=[]")


def step(name):
    section = GUIDE.read_text().split("## Minimal workflow\n", 1)[1]
    workflow = section.split("```yaml\n", 1)[1].split("\n```", 1)[0]
    block = workflow.split("      - name: " + name + "\n", 1)[1]
    block = block.split("\n      - ", 1)[0]
    script = block.split("        run: |\n", 1)[1]
    return textwrap.dedent(script)


def fixtures():
    packages = [dict(order=i + 1, name=name, version="1.0.0")
                for i, name in enumerate(("core", "app"))]
    plan = dict(schema_version="shipper.plan.v1", plan_id="a" * 64,
                outcome=dict(status="planned", publication_performed=False),
                packages=packages, publishable_count=2)
    evidence = workspace_summary()
    report = dict(schema_version="shipper.preflight.v1", plan_id=plan["plan_id"],
                  outcome=dict(status="not_proven", publication_performed=False),
                  finishability="not_proven", token_detected=True,
                  dry_run_output=evidence, failed_checks=[],
                  proofs=[dict(id="local_dry_run", status="passed", packages=["core@1.0.0", "app@1.0.0"]),
                          dict(id="registry_version_checks", status="completed", packages=["core@1.0.0", "app@1.0.0"]),
                          dict(id="owners_query", status="completed", packages=["core@1.0.0", "app@1.0.0"])],
                  gaps=[dict(id="ownership_unverified", status="not_proven",
                             packages=["core@1.0.0", "app@1.0.0"])],
                  packages=[dict(name=p["name"], version=p["version"],
                                 auth_type="token",
                                 ownership_verified=False, owners_query_status="passed",
                                 dry_run_passed=True, dry_run_status="passed",
                                 dry_run_output=evidence, is_new_crate=False,
                                 already_published=False) for p in packages])
    return plan, report


class OperatorGate(unittest.TestCase):
    def execute(self, report=None, plan=None, policy="public_owners_unverified",
                producer_exit=0, raw=None, transcript=TRANSCRIPT,
                approved_source="current", approved_plan="a" * 64,
                source_drift=False, dirty_source=False, git_probe_failure=None):
        default_plan, default_report = fixtures()
        plan = default_plan if plan is None else plan
        report = default_report if report is None else report
        with tempfile.TemporaryDirectory(prefix="shipper-guide-") as directory:
            root = Path(directory)
            (root / "bin").mkdir()
            (root / ".shipper").mkdir()
            (root / ".shipper/plan.txt").write_text(json.dumps(plan))
            if transcript is not None:
                (root / ".shipper/preflight_workspace_verify.txt").write_text(transcript)
            (root / "fixture.json").write_text(json.dumps(report) if raw is None else raw)
            (root / ".gitignore").write_text("/bin/\n/.shipper/\n/fixture.json\n/effects\n")
            (root / "source.txt").write_text("reviewed source\n")
            def git(*args):
                return subprocess.check_output(
                    ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "-c", "commit.gpgsign=false", *args], cwd=root, text=True).strip()
            git("init", "--quiet")
            git("add", ".gitignore", "source.txt")
            git("commit", "--quiet", "-m", "reviewed fixture")
            recorded_source = git("rev-parse", "HEAD")
            if source_drift or dirty_source:
                (root / "source.txt").write_text("unreviewed source\n")
            if source_drift:
                git("commit", "--quiet", "-am", "another source")
            if git_probe_failure is not None:
                git_shim = root / "bin/git"
                git_shim.write_text("#!/bin/sh\n"
                    "if [ \"$1\" = \"$FAILED_GIT_PROBE\" ]; then\n"
                    "  if [ \"$1\" = rev-parse ]; then printf '%s\\n' \"$RECORDED_SOURCE\"; fi\n"
                    "  exit 73\nfi\nexec " + shlex.quote(shutil.which("git")) + " \"$@\"\n")
                git_shim.chmod(0o755)
            cli = root / "bin/shipper"
            cli.write_text("""#!/bin/sh
case "$1" in
  preflight) cat "$FIXTURE_REPORT"; exit "$FIXTURE_EXIT" ;;
  publish) printf '%s\n' publish >> "$EFFECT_LEDGER" ;;
  *) exit 99 ;;
esac
""")
            cli.chmod(0o755)
            env = dict(os.environ, PATH=str(root / "bin") + os.pathsep + os.environ["PATH"],
                       SHIPPER_STATE_DIR="./.shipper", FIXTURE_REPORT=str(root / "fixture.json"),
                       FIXTURE_EXIT=str(producer_exit), EFFECT_LEDGER=str(root / "effects"))
            env.update(FAILED_GIT_PROBE=git_probe_failure or "", RECORDED_SOURCE=recorded_source)
            env.pop("PREFLIGHT_AUTHORITY_POLICY", None)
            env.pop("APPROVED_PREFLIGHT_SOURCE_SHA", None)
            env.pop("APPROVED_PREFLIGHT_PLAN_ID", None)
            if policy is not None:
                env["PREFLIGHT_AUTHORITY_POLICY"] = policy
            if approved_source is not None:
                env["APPROVED_PREFLIGHT_SOURCE_SHA"] = recorded_source if approved_source == "current" else approved_source
            if approved_plan is not None:
                env["APPROVED_PREFLIGHT_PLAN_ID"] = approved_plan
            script = step("Preflight") + "\n" + step("Publish crates from fresh evidence")
            result = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
                                    cwd=root, env=env, capture_output=True, timeout=10)
            effects = (root / "effects").read_text() if (root / "effects").exists() else ""
            retained_path = root / ".shipper/preflight.json"
            retained = retained_path.read_text() if retained_path.exists() else ""
            return result, effects, retained

    def assert_refused(self, **kwargs):
        result, effects, _ = self.execute(**kwargs)
        self.assertNotEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "", "refused assessment reached publication")

    def test_narrow_approved_gap_keeps_the_report_honest(self):
        result, effects, retained = self.execute()
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "publish\n")
        self.assertEqual(json.loads(retained)["finishability"], "not_proven")

    def test_default_and_unknown_policies_refuse_the_gap(self):
        for policy in (None, "", "require_proven", "allow_unknown", "Proven"):
            with self.subTest(policy=policy):
                self.assert_refused(policy=policy)

    def test_proven_protocol_positive_is_separate_from_gap_policy(self):
        _, report = fixtures()
        report["finishability"] = report["outcome"]["status"] = "proven"
        report["gaps"] = []
        for package in report["packages"]:
            package["ownership_verified"] = True
        result, effects, _ = self.execute(report=report, policy=None)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "publish\n")
        self.assert_refused(report=report)

    def test_errors_and_malformed_reports_never_reach_publish(self):
        self.assert_refused(producer_exit=2)
        for raw in ("", "{", "null", "[]", "{}", "{}\n{}", "false"):
            with self.subTest(raw=raw):
                self.assert_refused(raw=raw)

    def test_unexecuted_checks_cannot_satisfy_the_proven_policy(self):
        for field, value in (("dry_run_status", "skipped"), ("dry_run_status", "unknown"),
                             ("owners_query_status", "unknown"), ("owners_query_status", None)):
            with self.subTest(field=field, value=value):
                _, report = fixtures()
                report["finishability"] = report["outcome"]["status"] = "proven"
                report["gaps"] = []
                for package in report["packages"]:
                    package["ownership_verified"] = True
                report["packages"][1][field] = value
                self.assert_refused(report=report, policy="require_proven")

    def test_identity_and_assessment_refusals(self):
        mutations = {
            "wrong_schema": lambda r: r.update(schema_version="unknown"),
            "wrong_plan": lambda r: r.update(plan_id="b" * 64),
            "missing_token": lambda r: r.update(token_detected=False),
            "wrong_finishability": lambda r: r.update(finishability="proven"),
            "wrong_outcome": lambda r: r["outcome"].update(status="failed"),
            "publication_claim": lambda r: r["outcome"].update(publication_performed=True),
            "failed_check": lambda r: r.update(failed_checks=[dict(id="local_dry_run", status="failed")]),
            "wrong_workspace_output": lambda r: r.update(dry_run_output="workspace dry-run skipped"),
            "empty_packages": lambda r: r.update(packages=[]),
            "wrong_order": lambda r: r["packages"].reverse(),
            "missing_package": lambda r: r["packages"].pop(),
            "extra_package": lambda r: r["packages"].append(copy.deepcopy(r["packages"][0])),
            "missing_gap": lambda r: r.update(gaps=[]),
            "extra_gap": lambda r: r["gaps"].append(dict(id="auth_unknown")),
            "wrong_gap": lambda r: r["gaps"][0].update(id="verification_skipped"),
            "wrong_gap_status": lambda r: r["gaps"][0].update(status="passed"),
            "partial_gap": lambda r: r["gaps"][0]["packages"].pop(),
            "foreign_gap": lambda r: r["gaps"][0].update(packages=["other@1.0.0", "app@1.0.0"]),
        }
        for name, mutate in mutations.items():
            with self.subTest(name=name):
                _, report = fixtures()
                mutate(report)
                self.assert_refused(report=report)

    def test_package_factual_status_and_identity_refusals(self):
        for field, value in (
            ("name", "other"), ("version", "2.0.0"),
            ("dry_run_status", "skipped"), ("dry_run_status", "unknown"),
            ("dry_run_status", "not_applicable"), ("dry_run_status", "failed"),
            ("dry_run_status", None), ("dry_run_passed", False),
            ("dry_run_output", "another transcript"),
            ("owners_query_status", "skipped"), ("owners_query_status", "unknown"),
            ("owners_query_status", "failed"), ("owners_query_status", None),
            ("ownership_verified", True), ("is_new_crate", True),
            ("already_published", True),
        ):
            with self.subTest(field=field, value=value):
                _, report = fixtures()
                report["packages"][1][field] = value
                self.assert_refused(report=report)
        for field in ("dry_run_status", "owners_query_status"):
            _, report = fixtures()
            del report["packages"][1][field]
            self.assert_refused(report=report)

    def test_later_package_failure_prevents_every_upload(self):
        _, report = fixtures()
        report["packages"][1].update(dry_run_status="failed", dry_run_passed=False)
        report["finishability"] = report["outcome"]["status"] = "failed"
        report["failed_checks"] = [dict(id="local_dry_run", status="failed", packages=["app@1.0.0"])]
        self.assert_refused(report=report)

    def test_missing_partial_and_contradictory_proofs_refuse_publication(self):
        for policy in ("require_proven", "public_owners_unverified"):
            for identity in ("local_dry_run", "registry_version_checks", "owners_query"):
                for mutation in ("missing", "duplicate", "failed", "skipped", "unknown", "reversed", "partial", "foreign"):
                    with self.subTest(policy=policy, identity=identity, mutation=mutation):
                        _, report = fixtures()
                        if policy == "require_proven":
                            report["finishability"] = report["outcome"]["status"] = "proven"
                            report["gaps"] = []
                            for package in report["packages"]:
                                package["ownership_verified"] = True
                        item = next(p for p in report["proofs"] if p["id"] == identity)
                        if mutation == "missing":
                            report["proofs"].remove(item)
                        elif mutation == "duplicate":
                            report["proofs"].append(copy.deepcopy(item))
                        elif mutation in ("failed", "skipped", "unknown"):
                            item["status"] = mutation
                        elif mutation == "reversed":
                            item["packages"].reverse()
                        elif mutation == "partial":
                            item["packages"].pop()
                        else:
                            item["packages"][0] = "foreign@1.0.0"
                        self.assert_refused(report=report, policy=policy)
        _, report = fixtures()
        report["proofs"].append(dict(id="local_dry_run_partial", status="partial", packages=["core@1.0.0"]))
        self.assert_refused(report=report)
        del report["proofs"]
        self.assert_refused(report=report)

    def test_unknown_or_contradictory_extra_proofs_refuse_publication(self):
        for policy in ("require_proven", "public_owners_unverified"):
            for extra in (dict(id="extra_check", status="failed", packages=[]),
                          dict(id="unknown_proof", status="completed", packages=[]),
                          dict(id="registry_pacing_estimate", status="failed", packages=[]),
                          dict(id="registry_pacing_estimate", status="completed", packages=["core@1.0.0"])):
                with self.subTest(policy=policy, extra=extra):
                    _, report = fixtures()
                    if policy == "require_proven":
                        report["finishability"] = report["outcome"]["status"] = "proven"
                        report["gaps"] = []
                        for package in report["packages"]:
                            package["ownership_verified"] = True
                    report["proofs"].append(extra)
                    self.assert_refused(report=report, policy=policy)

    def test_narrow_approval_is_bound_to_the_actual_source_and_plan(self):
        for source, plan in ((None, "a" * 64), ("", "a" * 64), ("f" * 40, "a" * 64),
                             ("current", None), ("current", ""), ("current", "b" * 64)):
            with self.subTest(source=source, plan=plan):
                self.assert_refused(approved_source=source, approved_plan=plan)
        self.assert_refused(source_drift=True)
        self.assert_refused(dirty_source=True)
        plan, report = fixtures()
        plan["plan_id"] = report["plan_id"] = "b" * 64
        self.assert_refused(plan=plan, report=report)

    def test_unknown_checkout_identity_or_cleanliness_refuses_publication(self):
        for probe in ("status", "rev-parse"):
            with self.subTest(probe=probe):
                self.assert_refused(git_probe_failure=probe)

    def test_per_package_authentication_observations_match_the_resolved_token(self):
        for policy in ("require_proven", "public_owners_unverified"):
            for observation in ("missing", None, "unknown", "trusted_publishing"):
                with self.subTest(policy=policy, observation=observation):
                    _, report = fixtures()
                    if policy == "require_proven":
                        report["finishability"] = report["outcome"]["status"] = "proven"
                        report["gaps"] = []
                        for package in report["packages"]:
                            package["ownership_verified"] = True
                    if observation == "missing":
                        del report["packages"][1]["auth_type"]
                    else:
                        report["packages"][1]["auth_type"] = observation
                    self.assert_refused(report=report, policy=policy)

    def test_complete_transcript_and_reported_sidecar_are_required(self):
        for policy in ("require_proven", "public_owners_unverified"):
            _, report = fixtures()
            if policy == "require_proven":
                report["finishability"] = report["outcome"]["status"] = "proven"
                report["gaps"] = []
                for package in report["packages"]:
                    package["ownership_verified"] = True
            for transcript in (None, "", "workspace dry-run: exit_code=0\n",
                               TRANSCRIPT.replace("--- stdout ---", "x" * len("--- stdout ---")),
                               TRANSCRIPT.replace("--- stderr ---", "x" * len("--- stderr ---")),
                               TRANSCRIPT.rstrip("\n"), TRANSCRIPT.replace("exit_code=0", "exit_code=1")):
                with self.subTest(policy=policy, transcript=transcript):
                    self.assert_refused(report=report, policy=policy, transcript=transcript)
            for sidecar in ("unavailable", "another.txt", "", "preflight_workspace_verify.txt/other"):
                with self.subTest(policy=policy, sidecar=sidecar):
                    changed = copy.deepcopy(report)
                    summary = workspace_summary(sidecar)
                    changed["dry_run_output"] = summary
                    for package in changed["packages"]:
                        package["dry_run_output"] = summary
                    self.assert_refused(report=changed, policy=policy)

    def test_portable_sidecars_and_supported_optional_proof_are_accepted(self):
        for sidecar in (".shipper/preflight_workspace_verify.txt",
                        "/old/checkout/.shipper/preflight_workspace_verify.txt",
                        r"C:\old\checkout\.shipper\preflight_workspace_verify.txt"):
            with self.subTest(sidecar=sidecar):
                _, report = fixtures()
                summary = workspace_summary(sidecar)
                report["dry_run_output"] = summary
                for package in report["packages"]:
                    package["dry_run_output"] = summary
                report["proofs"].append(dict(id="registry_pacing_estimate", status="completed", packages=[]))
                result, effects, _ = self.execute(report=report)
                self.assertEqual(result.returncode, 0, result.stderr.decode())
                self.assertEqual(effects, "publish\n")
                report["proofs"].append(copy.deepcopy(report["proofs"][-1]))
                self.assert_refused(report=report)

    def test_transcript_byte_length_refuses_newline_and_fake_footer_truncation(self):
        full = "workspace dry-run: exit_code=0\n\n--- stdout ---\nréussi 🦀\n\n--- stderr ---\nfirst\nshipper workspace dry-run complete\nlast\n"
        for policy in ("require_proven", "public_owners_unverified"):
            _, report = fixtures()
            if policy == "require_proven":
                report["finishability"] = report["outcome"]["status"] = "proven"
                report["gaps"] = []
                for package in report["packages"]:
                    package["ownership_verified"] = True
            summary = workspace_summary(transcript=full)
            report["dry_run_output"] = summary
            for package in report["packages"]:
                package["dry_run_output"] = summary
            result, effects, _ = self.execute(report=report, policy=policy, transcript=full)
            self.assertEqual(result.returncode, 0, result.stderr.decode())
            self.assertEqual(effects, "publish\n")
            for prefix in (full.split("shipper workspace dry-run complete", 1)[0],
                           full.rsplit("last\n", 1)[0]):
                with self.subTest(policy=policy, prefix=prefix):
                    self.assertTrue(prefix.endswith("\n"))
                    self.assert_refused(report=report, policy=policy, transcript=prefix)
            for malformed in (summary.replace(f"; sidecar_bytes={len(full.encode('utf-8'))}", ""),
                              summary.replace(f"sidecar_bytes={len(full.encode('utf-8'))}", "sidecar_bytes=1")):
                changed = copy.deepcopy(report)
                changed["dry_run_output"] = malformed
                for package in changed["packages"]:
                    package["dry_run_output"] = malformed
                self.assert_refused(report=changed, policy=policy, transcript=full)

    def test_plan_refusals(self):
        for field, value in (("schema_version", "unknown"), ("plan_id", ""),
                             ("publishable_count", 1), ("packages", [])):
            with self.subTest(field=field):
                plan, _ = fixtures()
                plan[field] = value
                self.assert_refused(plan=plan)
        plan, _ = fixtures()
        plan["outcome"]["publication_performed"] = True
        self.assert_refused(plan=plan)


if __name__ == "__main__":
    unittest.main()
