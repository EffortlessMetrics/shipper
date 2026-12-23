"""Offline controls for the live queue and review provider."""

import base64
from io import BytesIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import queue_admission as gate
import queue_proof as proof
from test_queue_proof import DECISION, SUBJECT, TOOLS


def page(*nodes):
    return dict(nodes=list(nodes), pageInfo={"hasNextPage": False})


class Admission(unittest.TestCase):
    def setUp(self):
        base, head, merge = SUBJECT["base"], SUBJECT["head"], SUBJECT["merge"]
        artifact = dict(bytes=6, sha256=proof.digest(b"passed"))
        receipt = dict(subject=SUBJECT, tools=TOOLS,
                       results=[dict(command=c, exit=0, **artifact) for c in proof.COMMANDS],
                       junit=dict(passed=1, run_id="dc206c00-6ae3-47a2-bf06-7114f213c0ca", **artifact))
        body = DECISION + proof.render(receipt, "session/reviewer")
        self.review = dict(fullDatabaseId="9999", authorCanPushToRepository=True, body=body,
                           author={"__typename": "User", "login": "maintainer"},
                           state="COMMENTED", submittedAt="2026-12-23T00:10:00Z",
                           lastEditedAt=None, commit=dict(oid=head))
        self.run_info = dict(event="pull_request_review", displayTitle="PR 458 review 9999",
                             databaseId=201, runAttempt=1, file=dict(path=gate.WORKFLOW))
        self.check = dict(name=gate.CHECK, conclusion="SUCCESS", isRequired=True, status="COMPLETED",
                          databaseId=301, checkSuite=dict(app=dict(databaseId=15368),
                                                          workflowRun=self.run_info, commit=dict(oid=head)))
        self.pr = dict(id="PR", number=458, headRefName="queue/experiment",
                       headRepository=dict(nameWithOwner=proof.REPO), baseRefName="main",
                       baseRefOid=base, headRefOid=head, isDraft=False, state="OPEN", mergeable="MERGEABLE",
                       potentialMergeCommit=dict(oid=merge, tree=dict(oid=SUBJECT["tree"]),
                                                 parents=page(dict(oid=base), dict(oid=head))),
                       reviewThreads=page(dict(isResolved=True)), reviewDecision=None,
                       latestOpinionatedReviews=page(), reviews=page(self.review),
                       statusCheckRollup=dict(contexts=page(self.check)), mergeQueueEntry=None)
        self.producer = dict(name="Shipper Rust Small (GitHub-hosted)", status="COMPLETED", conclusion="SKIPPED",
                             checkSuite=dict(app=dict(databaseId=15368), commit=dict(oid=head),
                                             workflowRun=dict(event="pull_request",
                                                 file=dict(path=".github/workflows/em-ci-routed-rust.yml"))))
        ref = dict(refUpdateRule=dict(pattern="main", requiredApprovingReviewCount=0,
                                      requiresConversationResolution=False), target=dict(oid=base))
        config = dict(mergeMethod="SQUASH", mergingStrategy="ALLGREEN", minimumEntriesToMerge=1,
                      maximumEntriesToMerge=1, maximumEntriesToBuild=1, checkResponseTimeout=6000,
                      minimumEntriesToMergeWaitTime=300)
        self.data = dict(ref=ref, pullRequest=self.pr, mergeQueue=dict(id="queue", configuration=config))
        self.required = dict(enforcement_level="non_admins", checks=[dict(context=gate.CHECK, app_id=15368)])
        params = dict(merge_method="SQUASH", grouping_strategy="ALLGREEN", min_entries_to_merge=1,
                      max_entries_to_merge=1, max_entries_to_build=1, check_response_timeout_minutes=100,
                      min_entries_to_merge_wait_minutes=5)
        self.artifact = dict(id=123, name="admission-201-1", digest="sha256:" + "d" * 64,
                             expired=False, size_in_bytes=100, workflow_run=dict(id=201, head_sha=head))
        self.artifacts = dict(total_count=1, artifacts=[self.artifact])
        self.repo = {
            "actions/runs/201/artifacts?name=admission-201-1": self.artifacts,
            "branches/main": dict(name="main", protected=True, commit=dict(sha=base),
                                  protection=dict(enabled=True, required_status_checks=self.required)),
            "rules/branches/main": [dict(type="merge_queue", ruleset_id=20, parameters=params,
                                         ruleset_source_type="Repository",
                                         ruleset_source=proof.REPO)],
            f"compare/{base}...{head}?per_page=1": dict(merge_base_commit=dict(sha=SUBJECT["merge_base"])),
            "collaborators/maintainer/permission": dict(role_name="maintain"),
            f"contents/{gate.WORKFLOW}?ref={base}": dict(sha="f" * 40),
            f"contents/{gate.WORKFLOW}?ref={merge}": dict(sha="f" * 40),
            f"contents/{gate.ROUTED}?ref={merge}": dict(
                type="file", encoding="base64",
                content=base64.b64encode(b"on:\n  merge_group:\n  workflow_dispatch:\n")),
        }
        source = dict(number=458, draft=False, head=dict(sha=head, repo=dict(full_name=proof.REPO)),
                      base=dict(sha=base, ref="main", repo=dict(full_name=proof.REPO)))
        self.event = dict(action="submitted", pull_request=source,
                          review=dict(id=9999, user=dict(login="maintainer"), body=body))
        self.graphql = self.enterContext(patch.object(gate, "api", return_value={"data": {"repository": self.data}}))
        self.enterContext(patch.object(gate, "repo", side_effect=self.repo.__getitem__))
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.file = Path(temp) / "shipper-admission.json"
        self.enterContext(patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request_review",
                                     GITHUB_ACTOR="maintainer", GITHUB_SHA=merge,
                                     GITHUB_REF="refs/pull/458/merge", GITHUB_REPOSITORY=proof.REPO,
                                     GITHUB_RUN_ID="201", GITHUB_RUN_ATTEMPT="1", RUNNER_TEMP=temp))

    def reject(self, obj, key, *values, event=None):
        for value in values:
            with self.subTest(field=key, value=value), patch.dict(obj, {key: value}), \
                    self.assertRaises((ValueError, KeyError, TypeError)):
                gate.verify(458, event)

    def test_submission_can_start_without_a_check_but_admission_cannot(self):
        checks = self.pr["statusCheckRollup"]["contexts"]["nodes"]
        checks.remove(self.check)
        gate.verify(458, self.event)
        saved = json.loads(self.file.read_text())
        self.assertEqual(saved["receipt"]["proof"]["subject"], SUBJECT)
        self.assertNotIn("GH_TOKEN", saved)
        with self.assertRaises(ValueError):
            gate.verify(458)
        checks.append(self.check)
        result = gate.verify(458)
        self.assertEqual(saved["receipt_sha256"], result["receipt_sha256"])
        self.assertEqual((result["run"], result["app"], result["check_id"]), (201, 15368, 301))

    def test_actions_read_effective_rules_and_preflight_cross_checks_configuration(self):
        queue = self.data["mergeQueue"]
        config = queue.pop("configuration")
        self.assertIn("configuration @include(if: $readQueueConfig)", gate.QUERY)
        self.assertIn("refUpdateRule {", gate.QUERY)
        with patch.object(gate, "verify_archive") as archive:
            for options in (dict(event=self.event), dict(group=self.group())):
                result = gate.verify(458, **options)
                self.assertEqual((result["ruleset"], result["queue"]), (20, "queue"))
                self.assertIn("readQueueConfig=false", self.graphql.call_args.args)
            archive.assert_called_once()
            self.assertEqual(archive.call_args.args[1], self.file.read_bytes())
        with self.assertRaises((KeyError, ValueError)):
            gate.verify(458)
        self.assertIn("readQueueConfig=true", self.graphql.call_args.args)
        queue["configuration"] = config
        self.assertEqual(gate.verify(458)["ruleset"], 20)
        self.reject(config, "maximumEntriesToBuild", 2, True, 1.0)
        self.reject(config, "maximumEntriesToMerge", True, 1.0)
        self.reject(config, "minimumEntriesToMerge", True, 1.0)
        self.reject(config, "checkResponseTimeout", 6000.0)
        self.reject(config, "minimumEntriesToMergeWaitTime", 300.0)
        self.reject(config, "mergingStrategy", "HEADGREEN")

    def test_both_actions_modes_refuse_incomplete_or_wrong_rules(self):
        queue = self.data["mergeQueue"]
        queue.pop("configuration")
        rule, = self.repo["rules/branches/main"]
        params = rule["parameters"]
        for options in (dict(event=self.event), dict(group=self.group())):
            for obj, field, value in (
                (params, "max_entries_to_build", 2), (params, "max_entries_to_merge", True),
                (params, "min_entries_to_merge", 0), (params, "check_response_timeout_minutes", 89),
                (params, "min_entries_to_merge_wait_minutes", -1), (params, "merge_method", "MERGE"),
                (params, "grouping_strategy", "HEADGREEN"), (rule, "ruleset_source_type", "Organization"),
                (rule, "ruleset_source", "other/repo"), (rule, "ruleset_id", None),
                (rule, "parameters", {}), (queue, "id", None), (queue, "id", True), (queue, "id", ["id"]),
                (self.data["ref"], "refUpdateRule", None),
                (self.repo["branches/main"], "name", "other"), (self.required, "checks", []),
                (self.pr, "reviewDecision", "REVIEW_REQUIRED"), (self.pr, "reviewThreads", page(dict(isResolved=False))),
            ):
                with self.subTest(field=field, mode=list(options)), patch.dict(obj, {field: value}), \
                        patch.object(gate, "verify_archive"), self.assertRaises((KeyError, ValueError, TypeError)):
                    gate.verify(458, **options)

    def test_graphql_errors_never_trigger_a_weaker_retry(self):
        self.graphql.return_value["errors"] = [
            dict(type="FORBIDDEN", path=["repository", "mergeQueue", "configuration"])]
        for options in ({}, dict(event=self.event), dict(group=self.group())):
            self.graphql.reset_mock()
            with self.assertRaisesRegex(ValueError, "incomplete GitHub response"):
                gate.verify(458, **options)
            self.graphql.assert_called_once()

    def test_graphql_timing_must_agree_with_both_rest_settings(self):
        config = self.data["mergeQueue"]["configuration"]
        params = self.repo["rules/branches/main"][0]["parameters"]
        self.assertEqual(gate.verify(458)["ruleset"], 20)
        self.reject(config, "checkResponseTimeout", 100, 5999)
        self.reject(config, "minimumEntriesToMergeWaitTime", 5, 301)
        with patch.dict(config, checkResponseTimeout=100, minimumEntriesToMergeWaitTime=5):
            self.assertEqual(gate.verify(458)["ruleset"], 20)
        with patch.dict(params, check_response_timeout_minutes=89):
            self.reject(config, "checkResponseTimeout", 89 * 60)

    def test_rules_and_identity(self):
        self.reject(self.data, "mergeQueue", None)
        self.reject(self.data["ref"], "refUpdateRule", None)
        self.reject(self.data["mergeQueue"]["configuration"], "maximumEntriesToBuild", 2)
        self.reject(self.repo, "rules/branches/main", [], [{"type": "unknown"}])
        self.reject(self.repo["branches/main"], "protected", False)
        self.reject(self.required, "checks", [], [dict(context=gate.CHECK, app_id=77)])
        self.reject(self.pr, "baseRefName", "other")
        self.reject(self.pr, "baseRefOid", "d" * 40)
        self.reject(self.pr, "headRefOid", "d" * 40)
        self.reject(self.pr, "isDraft", True)
        self.reject(self.pr, "headRepository", {"nameWithOwner": "fork/example"}, None)
        self.reject(self.pr, "potentialMergeCommit", None)
        self.reject(self.pr["potentialMergeCommit"], "oid", "f" * 40)
        self.reject(self.pr["potentialMergeCommit"]["tree"], "oid", "f" * 40)
        self.reject(self.repo[f"contents/{gate.WORKFLOW}?ref={SUBJECT['merge']}"], "sha", "d" * 40)

    def test_untrusted_or_stale_review(self):
        self.reject(self.pr, "reviewDecision", "REVIEW_REQUIRED", "CHANGES_REQUESTED")
        self.reject(self.data["ref"]["refUpdateRule"], "requiredApprovingReviewCount", 1)
        self.reject(self.pr, "reviewThreads", page(dict(isResolved=False)))
        self.reject(self.pr["reviewThreads"]["pageInfo"], "hasNextPage", True)
        self.reject(self.pr, "latestOpinionatedReviews", page(dict(state="CHANGES_REQUESTED")))
        self.reject(self.pr, "reviews", page())
        self.reject(self.pr["reviews"]["pageInfo"], "hasNextPage", True)
        self.reject(self.review, "submittedAt", None, "bad", "2026-12-23T00:10:00")
        self.reject(self.pr, "reviews", page(self.review, dict(self.review, body="Candidate result: NOT_PROVEN")))
        self.reject(self.review, "lastEditedAt", "2026-09-07")
        self.reject(self.review, "state", "DISMISSED", "PENDING", "CHANGES_REQUESTED")
        self.reject(self.review, "authorCanPushToRepository", False)
        outsider = dict(self.review, authorCanPushToRepository=False, body=proof.MARKER,
                        author={"__typename": "User", "login": "outsider"})
        with patch.dict(self.pr, reviews=page(self.review, outsider)):
            self.assertEqual(gate.verify(458)["review"], self.review["fullDatabaseId"])
        self.reject(self.review["author"], "__typename", "Bot")
        self.reject(self.review["commit"], "oid", "f" * 40)
        self.reject(self.repo["collaborators/maintainer/permission"], "role_name", "read", "write")
        self.reject(self.event["review"], "id", 1234, event=self.event)
        self.reject(self.event["review"], "body", "edited", event=self.event)
        self.reject(self.event["pull_request"]["head"]["repo"], "full_name", "fork", event=self.event)
        self.reject(self.event, "action", "edited", "dismissed", event=self.event)
        self.reject(os.environ, "GITHUB_ACTOR", "stranger", event=self.event)
        self.reject(os.environ, "GITHUB_SHA", SUBJECT["head"], event=self.event)
        self.assertFalse(self.file.exists())

    def test_live_pr_producer_cannot_overlap_review_admission(self):
        checks = self.pr["statusCheckRollup"]["contexts"]
        for status, conclusion in [("QUEUED", None), ("IN_PROGRESS", None), ("COMPLETED", "SUCCESS"),
                                   ("COMPLETED", "FAILURE"), ("COMPLETED", "CANCELLED")]:
            running = dict(self.producer, status=status, conclusion=conclusion)
            with self.subTest(status=status, result=conclusion):
                # GitHub lists the producer before it creates the original result.
                with patch.dict(checks, nodes=[running]), self.assertRaisesRegex(ValueError, "legacy"):
                    gate.verify(458, self.event)
                with patch.dict(checks, nodes=[running, self.check]), self.assertRaisesRegex(ValueError, "legacy"):
                    gate.verify(458)
        self.assertFalse(self.file.exists())
        self.reject(self.pr, "headRefName", "codex/ordinary", "queue-anything", event=self.event)
        self.reject(self.pr, "headRefName", "codex/ordinary", "queue-anything")

    def test_unindexed_pr_check_requires_positive_trigger_evidence(self):
        item = self.repo[f"contents/{gate.ROUTED}?ref={SUBJECT['merge']}"]
        self.reject(item, "type", "symlink")
        self.reject(item, "encoding", "none")
        for source in ("on: [pull_request]", "on:\n  pull_request:", "on:\n  workflow_dispatch:",
                       "on: [pull_request]\n'name': |\n  merge_group:\n  workflow_dispatch:\n"
                       "jobs:\n  build:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo ok\n",
                       "on: [pull_request]\n'env':\n  merge_group:\n  workflow_dispatch:",
                       "'on': [pull_request]\non:\n  merge_group:\n  workflow_dispatch:",
                       "on:\n  merge_group:\n  workflow_dispatch:\non: [pull_request]",
                       "on:\n  merge_group:\n  merge_group:\n  workflow_dispatch:",
                       "on:\n  merge_group:\n  workflow_dispatch:\n  pull_request:",
                       "on:\n  merge_group:\n  workflow_dispatch:\n  'pull_request':",
                       "on:\n  merge_group:\n    branches: [other]\n  workflow_dispatch:"):
            with self.subTest(source=source), patch.dict(item, content=base64.b64encode(source.encode())):
                for event in (None, self.event):
                    with self.assertRaises(ValueError):
                        gate.verify(458, event)
        self.assertFalse(self.file.exists())
        gate.verify(458, self.event)
        self.assertTrue(self.file.is_file())

    def test_check_name_alone_never_suffices(self):
        suite = self.check["checkSuite"]
        self.reject(self.check, "conclusion", None, "FAILURE", "SKIPPED", "CANCELLED", "NEUTRAL")
        self.reject(self.check, "isRequired", False)
        self.reject(suite["app"], "databaseId", 123)
        self.reject(suite["commit"], "oid", SUBJECT["base"])
        self.reject(self.run_info, "event", "workflow_dispatch", "pull_request", "merge_group")
        self.reject(self.run_info, "event", "pull_request", event=self.event)
        self.reject(self.run_info["file"], "path", ".github/workflows/other.yml", event=self.event)
        self.reject(self.run_info["file"], "path", ".github/workflows/other.yml")
        self.reject(self.run_info, "displayTitle", "PR 458 review 9998")
        self.reject(self.pr["statusCheckRollup"], "contexts", page(self.check, self.check))

    def test_new_coordinator_comment_invalidates_both_admission_and_group(self):
        group = self.group()
        for body in ["I withdraw my review.", "CHANGES_REQUIRED", "BLOCKED_BY_PREREQUISITE",
                     "**Candidate result**: NOT_PROVEN", "SUPERSEDED_OR_CLOSE", ""]:
            later = dict(self.review, fullDatabaseId="10000", body=body)
            with self.subTest(body=body), patch.dict(self.pr, reviews=page(self.review, later)):
                for options in [{}, {"group": group}, {"group": group, "pilot": True}]:
                    with self.assertRaisesRegex(ValueError, "superseded"):
                        gate.verify(458, **options)
        second = dict(self.review, author={"__typename": "User", "login": "other"},
                      fullDatabaseId="10001", state="APPROVED", body="Looks good")
        with patch.dict(self.pr, reviews=page(self.review, second)):
            self.assertEqual(gate.verify(458)["review"], "9999")
            for negative in ("**Candidate result**: CHANGES_REQUIRED", "Candidate result: __CHANGES_REQUIRED__",
                             "_BLOCKED_BY_PREREQUISITE_"):
                second["body"] = negative
                with self.assertRaisesRegex(ValueError, "superseded"):
                    gate.verify(458)
        self.reject(self.review, "body", "__CHANGES_REQUIRED__\n" + self.review["body"])

    def test_earlier_review_edited_after_submission_supersedes_proof(self):
        group = self.group()
        earlier = dict(self.review, fullDatabaseId="9998", submittedAt="2026-12-23T00:09:00Z",
                       author={"__typename": "User", "login": "other"},
                       body="Candidate result: CHANGES_REQUIRED")
        with patch.dict(self.pr, reviews=page(earlier, self.review)):
            self.assertEqual(gate.verify(458)["review"], "9999")
            for edit in ("2026-12-23T00:10:00Z", "2026-12-23T00:11:00Z"):
                with self.subTest(edit=edit), patch.dict(earlier, lastEditedAt=edit):
                    for options in [{}, {"event": self.event}, {"group": group}, {"group": group, "pilot": True}]:
                        with self.assertRaisesRegex(ValueError, "superseded"):
                            gate.verify(458, **options)
            earlier.update(body="Thanks", lastEditedAt="2026-12-23T00:11:00Z")
            self.assertEqual(gate.verify(458)["review"], "9999")
            earlier["author"] = self.review["author"]
            with self.assertRaisesRegex(ValueError, "superseded"):
                gate.verify(458)
            self.assertFalse(self.file.exists())

    def test_archive_matches_admission_attempt(self):
        self.reject(self.artifacts, "total_count", 0, 2)
        self.reject(self.artifacts, "artifacts", [], [self.artifact, self.artifact])
        self.reject(self.run_info, "runAttempt", 2)
        self.reject(self.artifact, "name", "admission-201-2")
        self.reject(self.artifact, "digest", None, "missing")
        self.reject(self.artifact, "expired", True)
        self.reject(self.artifact, "size_in_bytes", 0, 1_000_000)
        self.reject(self.artifact["workflow_run"], "id", 202)
        self.reject(self.artifact["workflow_run"], "head_sha", SUBJECT["base"])

        with patch.object(gate.subprocess, "check_output") as fetch:
            for filename in ["shipper-admission.json", "../shipper-admission.json"]:
                raw = BytesIO()
                with zipfile.ZipFile(raw, "w") as archive:
                    archive.writestr(filename, b"receipt")
                fetch.return_value = raw.getvalue()
                self.artifact["digest"] = "sha256:" + proof.digest(raw.getvalue())
                check = gate.verify(458)
                if filename == "shipper-admission.json":
                    gate.verify_archive(check, b"receipt")
                else:
                    with self.assertRaises(ValueError):
                        gate.verify_archive(check, b"receipt")
                with self.assertRaises(ValueError):
                    gate.verify_archive(check, b"changed")
                with self.assertRaises(ValueError):
                    gate.verify_archive(dict(check, digest="invalid"), b"receipt")

    def group(self):
        sha, tree, base = "9" * 40, SUBJECT["tree"], SUBJECT["base"]
        self.pr["headRefName"] = "queue/experiment"
        self.pr["mergeQueueEntry"] = dict(id="entry", position=1, state="AWAITING_CHECKS",
                                          headCommit=dict(oid=sha), baseCommit=dict(oid=base))
        self.repo[f"git/commits/{sha}"] = dict(sha=sha, tree=dict(sha=tree), parents=[dict(sha=base)])
        return dict(base_sha=base, head_sha=sha, base_ref="refs/heads/main",
                    head_ref="refs/heads/gh-readonly-queue/main/pr-458-" + base,
                    head_commit=dict(id=sha, tree_id=tree))

    def test_immutable_event_needs_a_live_matching_group(self):
        group = self.group()
        event = dict(action="checks_requested", merge_group=group)
        env = dict(GITHUB_EVENT_NAME="merge_group", GITHUB_REPOSITORY=proof.REPO,
                   GITHUB_REF=group["head_ref"], GITHUB_SHA=group["head_sha"])
        self.assertEqual(gate.group_number(event, env), 458)
        for suffix in ("", group["base_sha"][:7], "a" * 41, "refs/heads/main"):
            ref = "refs/heads/gh-readonly-queue/main/pr-458-" + suffix
            with self.subTest(suffix=suffix), patch.dict(group, head_ref=ref), \
                    patch.dict(env, GITHUB_REF=ref), self.assertRaises(ValueError):
                gate.group_number(event, env)
        for obj, field, value in (
            (event, "action", "destroyed"), (group, "base_ref", "refs/heads/other"),
            (env, "GITHUB_SHA", SUBJECT["head"]), (env, "GITHUB_EVENT_NAME", "push"),
            (env, "GITHUB_REPOSITORY", "fork/repo"), (env, "GITHUB_REF", "refs/heads/main"),
            (group, "head_ref", "refs/heads/gh-readonly-queue/main/pr-458-"),
        ):
            with self.subTest(field=field), patch.dict(obj, {field: value}), self.assertRaises(ValueError):
                gate.group_number(event, env)

        gate.verify(458, self.event)
        with patch.object(gate, "verify_archive") as archive:
            result = gate.verify(458, group=group)
            self.assertEqual(result["group"], group["head_sha"])
            archive.assert_called_once()
            self.assertEqual(archive.call_args.args[1], self.file.read_bytes())
            entry = self.pr["mergeQueueEntry"]
            commit = self.repo["git/commits/" + group["head_sha"]]
            for obj, field, value in (
                (self.pr, "mergeQueueEntry", None), (entry, "position", 2),
                (entry, "state", "UNMERGEABLE"), (entry["headCommit"], "oid", "8" * 40),
                (entry["baseCommit"], "oid", "7" * 40), (group, "base_sha", SUBJECT["head"]),
                (group["head_commit"], "tree_id", "1" * 40), (commit["tree"], "sha", "2" * 40),
                (commit, "parents", []), (self.pr, "reviewThreads", page(dict(isResolved=False))),
                (self.pr, "reviews", page(self.review, dict(self.review, body="Candidate result: BLOCKED"))),
                (self.artifact, "expired", True), (self.check, "conclusion", "CANCELLED"),
            ):
                with self.subTest(field=field), patch.dict(obj, {field: value}), self.assertRaises(ValueError):
                    gate.verify(458, group=group)
            archive.assert_called_once()

    def test_bridge_is_explicit_and_ineligible_on_pilot_branches(self):
        group = self.group()
        self.run_info.update(event="pull_request", file=dict(path=".github/workflows/em-ci-routed-rust.yml"))
        self.pr["reviews"] = page()
        with self.assertRaises(ValueError):
            gate.verify(458, group=group, pilot=True)
        self.pr["headRefName"] = "codex/ordinary"
        with self.assertRaises(ValueError):
            gate.verify(458, group=group)
        with self.assertRaisesRegex(ValueError, "successful PR producer"):
            gate.verify(458, group=group, pilot=True)
        producer = dict(self.producer, conclusion="SUCCESS", checkSuite=self.check["checkSuite"])
        self.pr["statusCheckRollup"]["contexts"]["nodes"].append(producer)
        for status in ("SKIPPED", "FAILURE", "CANCELLED"):
            with patch.dict(producer, conclusion=status), self.assertRaisesRegex(ValueError, "successful PR producer"):
                gate.verify(458, group=group, pilot=True)
        different = dict(producer["checkSuite"], workflowRun=dict(self.run_info, databaseId=202))
        with patch.dict(producer, checkSuite=different), self.assertRaisesRegex(ValueError, "successful PR producer"):
            gate.verify(458, group=group, pilot=True)
        result = gate.verify(458, group=group, pilot=True)
        self.assertEqual(result["group"], group["head_sha"])
        self.check["conclusion"] = "SKIPPED"
        with self.assertRaises(ValueError):
            gate.verify(458, group=group, pilot=True)

    def test_workflow_trust_boundary(self):
        source = (Path(__file__).resolve().parents[2] / gate.WORKFLOW).read_text()
        self.assertIn("\non:\n  pull_request_review:\n    types: [submitted]\n\npermissions: {}\n", source)
        self.assertNotIn("continue-on-error", source)
        self.assertNotIn(": write", source)
        self.assertNotIn("secrets.", source)
        self.assertEqual(source.count("uses: actions/checkout@"), 1)
        self.assertIn("ref: ${{ github.event.pull_request.base.sha }}\n          persist-credentials: false", source)
        self.assertIn("run: python3 -IB scripts/ci/queue_admission.py --review\n", source)
        self.assertIn("if-no-files-found: error", source)
        self.assertIn("runs-on: ubuntu-24.04", source)
        condition = source.split("\n    if: ", 1)[1].splitlines()[0]
        self.assertIn(f"contains(github.event.review.body, '{proof.MARKER}')", condition)
        self.assertIn("github.event.pull_request.base.ref == 'main'", condition)
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", condition)
        self.assertIn("github.event.pull_request.draft == false", condition)
        self.assertIn("github.event.review.author_association", condition)
        verify, result = source.split("\n  result:\n")
        self.assertNotIn(gate.CHECK, verify)
        self.assertIn("artifact: ${{ steps.retain.outputs.artifact-id }}", verify)
        condition = "needs.admission.result == 'success' && needs.admission.outputs.artifact != ''"
        self.assertIn("    needs: admission\n", result)
        self.assertIn("    if: always() && " + condition + "\n", result)
        self.assertIn("name: ${{ " + condition + f" && '{gate.CHECK}' || 'No queue admission requested' " + "}}",
                      result)
        self.assertIn("    permissions: {}\n", result)
        self.assertNotIn("uses:", result)
        self.assertIn('[[ "$ARTIFACT_ID" =~ ^[1-9][0-9]*$ ]]', result)


if __name__ == "__main__":
    unittest.main()
