"""Read-only admission checks for shipper-swarm's single-PR merge queue."""

import argparse
import base64
from datetime import datetime
from io import BytesIO
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import zipfile

# Run with python3 -IB from the protected base. Never import the PR checkout.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import queue_proof as proof
import queue_lanes
from queue_proof import REPO, require


APP = 15368
CHECK = "Shipper Rust Small Result"
PRODUCER = "Shipper Rust Small (GitHub-hosted)"
ROUTED = ".github/workflows/em-ci-routed-rust.yml"
WORKFLOW = ".github/workflows/queue-admission.yml"
QUERY = """query($number:Int!, $readQueueConfig:Boolean!) {
  repository(owner:"EffortlessMetrics", name:"shipper-swarm") {
    ref(qualifiedName:"refs/heads/main") {
      target { oid }
      refUpdateRule { pattern requiresConversationResolution requiredApprovingReviewCount }
    }
    mergeQueue(branch:"main") {
      id
      configuration @include(if: $readQueueConfig) {
        mergeMethod mergingStrategy minimumEntriesToMerge maximumEntriesToMerge
        maximumEntriesToBuild checkResponseTimeout minimumEntriesToMergeWaitTime
      }
    }
    pullRequest(number:$number) {
      id number state isDraft headRepository { nameWithOwner } baseRefName headRefOid baseRefOid
      headRefName mergeable reviewDecision changedFiles
      labels(first:100) { pageInfo { hasNextPage } nodes { name } }
      potentialMergeCommit { oid tree { oid } parents(first:3) { nodes { oid } } }
      reviewThreads(first:100) { pageInfo { hasNextPage } nodes { isResolved } }
      latestOpinionatedReviews(first:100) { pageInfo { hasNextPage } nodes { state } }
      reviews(first:100) {
        pageInfo { hasNextPage }
        nodes {
          fullDatabaseId state commit { oid } author { __typename login }
          authorCanPushToRepository submittedAt lastEditedAt body
        }
      }
      mergeQueueEntry { id state position baseCommit { oid } headCommit { oid } }
      statusCheckRollup {
        contexts(first:100) {
          pageInfo { hasNextPage }
          nodes {
            ... on StatusContext { context }
            ... on CheckRun {
              name databaseId status conclusion isRequired(pullRequestNumber:$number)
              checkSuite {
                app { databaseId } commit { oid }
                workflowRun { databaseId event displayTitle runAttempt file { path } }
              }
            }
          }
        }
      }
    }
  }
}"""


def api(path, *args):
    data = subprocess.check_output(["gh", "api", "--hostname", "github.com", path, *args],
                                   timeout=30)
    return json.loads(data)


def repo(path):
    return api(f"repos/{REPO}/{path}")


def oid(value):
    require(re.fullmatch("[0-9a-f]{40}", value), "expected a full Git commit ID")
    return value


def live(number, *, actions=False):
    # The Actions token can read the queue and effective REST rule. GitHub
    # forbids mergeQueue.configuration for this token. Select the fields
    # up front and never retry a failed request with fewer checks.
    response = api("graphql", "-F", f"number={number}", "-F",
                   "readQueueConfig=" + ("false" if actions else "true"), "-f", f"query={QUERY}")
    require(not response.get("errors"), "incomplete GitHub response")
    return response["data"]["repository"]


def check_rules(data, branch, rules, *, actions=False):
    required = branch["protection"]["required_status_checks"]
    require(branch["protected"] is True and branch["protection"]["enabled"] is True
            and required["enforcement_level"] in ("non_admins", "everyone")
            and required["checks"] == [{"context": CHECK, "app_id": APP}],
            "unknown required check or GitHub Actions provider")
    ref, queue = data["ref"], data["mergeQueue"]
    require(branch["name"] == ref["refUpdateRule"]["pattern"] == "main" and queue
            and isinstance(queue["id"], str) and queue["id"].strip()
            and branch["commit"]["sha"] == ref["target"]["oid"], "main or queue unavailable")
    require(len(rules) == 1 and rules[0]["type"] == "merge_queue"
            and rules[0]["ruleset_source_type"] == "Repository" and rules[0]["ruleset_source"] == REPO
            and type(rules[0]["ruleset_id"]) is int and rules[0]["ruleset_id"] > 0, "inspect current main rules")
    params = rules[0]["parameters"]
    timeout = params["check_response_timeout_minutes"]
    wait = params["min_entries_to_merge_wait_minutes"]
    require(type(timeout) is int and timeout >= 90 and type(wait) is int and wait >= 0,
            "unexpected queue timing")
    limits = ("max_entries_to_build", "max_entries_to_merge", "min_entries_to_merge")
    require(params["merge_method"] == "SQUASH" and params["grouping_strategy"] == "ALLGREEN"
            and all(type(params[key]) is int and params[key] == 1 for key in limits),
            "unexpected queue configuration")
    if not actions or "configuration" in queue:
        # Maintainer preflight independently checks both APIs. GraphQL
        # documented minutes but returned seconds for both settings.
        config = queue["configuration"]
        caps = ("maximumEntriesToBuild", "maximumEntriesToMerge", "minimumEntriesToMerge")
        require(config["mergeMethod"] == params["merge_method"]
                and config["mergingStrategy"] == params["grouping_strategy"]
                and all(type(config[key]) is int and config[key] == 1 for key in caps)
                and type(config["checkResponseTimeout"]) is int
                and type(config["minimumEntriesToMergeWaitTime"]) is int
                and any((config["checkResponseTimeout"], config["minimumEntriesToMergeWaitTime"])
                        == (scale * timeout, scale * wait) for scale in (1, 60)),
                "queue configuration disagrees with effective rules")
    return rules[0]["ruleset_id"]


def complete(connection):
    require(connection["pageInfo"]["hasNextPage"] is False, "incomplete GitHub inventory")
    return connection["nodes"]


def candidate(data):
    pr = data["pullRequest"]
    rule = data["ref"]["refUpdateRule"]
    require(pr["state"] == "OPEN" and pr["isDraft"] is False
            and pr["headRepository"]["nameWithOwner"] == REPO and pr["baseRefName"] == "main"
            and pr["baseRefOid"] == data["ref"]["target"]["oid"], "draft, fork or stale base")
    require(type(rule["requiredApprovingReviewCount"]) is int
            and type(rule["requiresConversationResolution"]) is bool
            and (pr["reviewDecision"] == "APPROVED" or
                 (pr["reviewDecision"] is None and rule["requiredApprovingReviewCount"] == 0))
            and all(r["state"] != "CHANGES_REQUESTED" for r in complete(pr["latestOpinionatedReviews"]))
            and all(t["isResolved"] is True for t in complete(pr["reviewThreads"])),
            "review or conversation unresolved")
    return pr


def current_subject(pr):
    base, head = oid(pr["baseRefOid"]), oid(pr["headRefOid"])
    merge = pr["potentialMergeCommit"]
    require(merge and [p["oid"] for p in merge["parents"]["nodes"]] == [base, head],
            "missing or regenerated test merge")
    merge_base = repo(f"compare/{base}...{head}?per_page=1")["merge_base_commit"]["sha"]
    return dict(repository=REPO, pr=pr["number"], base=base, head=head, merge_base=oid(merge_base),
                merge=oid(merge["oid"]), tree=oid(merge["tree"]["oid"]))


def review_time(value):
    timestamp = datetime.fromisoformat(value)
    require(timestamp.tzinfo is not None, "missing review time zone")
    return timestamp


def trusted_review(pr, subject):
    reviews = complete(pr["reviews"])
    marked = [r for r in reviews if r["authorCanPushToRepository"] and proof.MARKER in r["body"]]
    require(marked, "missing current review attachment")
    review = max(marked, key=lambda r: review_time(r["submittedAt"]))
    require(review and review["state"] in ("COMMENTED", "APPROVED")
            and review["lastEditedAt"] is None and review["commit"]["oid"] == subject["head"]
            and review["author"]["__typename"] == "User" and review["authorCanPushToRepository"] is True,
            "missing, stale, edited or untrusted review")
    login = review["author"]["login"]
    # Editing an older comment can withdraw a decision without changing its
    # position in the list. Refuse ambiguous ties at GitHub's time resolution.
    submitted = review_time(review["submittedAt"])
    for other in reviews:
        if other is review or not other["authorCanPushToRepository"]:
            continue
        if other["author"]["login"] == login or proof.VERDICTS.search(other["body"]):
            require(review_time(other["submittedAt"]) < submitted
                    and (other["lastEditedAt"] is None or review_time(other["lastEditedAt"]) < submitted),
                    "superseded review, submit a fresh decision")
    require(re.fullmatch("[A-Za-z0-9-]+", login)
            and repo(f"collaborators/{login}/permission")["role_name"] in ("admin", "maintain"),
            "review must be submitted by a maintainer")
    record = proof.reviewed_proof(review["body"], subject)
    require(record["independent_reviewer"].lower() != login.lower(),
            "name the independent reviewer separately from the submitting maintainer")
    return review, record


def review_event(event, env, subject, review):
    source, submitted = event["pull_request"], event["review"]
    require(env["GITHUB_EVENT_NAME"] == "pull_request_review" and event["action"] == "submitted"
            and source["number"] == subject["pr"]
            and env["GITHUB_REPOSITORY"] == REPO and env["GITHUB_SHA"] == subject["merge"]
            and env["GITHUB_REF"] == f"refs/pull/{subject['pr']}/merge"
            and source["base"]["repo"]["full_name"] == source["head"]["repo"]["full_name"] == REPO
            and source["base"]["ref"] == "main" and source["draft"] is False
            and source["base"]["sha"] == subject["base"] and source["head"]["sha"] == subject["head"]
            and str(submitted["id"]) == review["fullDatabaseId"]
            and submitted["user"]["login"] == env["GITHUB_ACTOR"] == review["author"]["login"]
            and submitted["body"].replace("\r\n", "\n") == review["body"].replace("\r\n", "\n"),
            "submitted review does not describe this ready PR merge")


def admission_check(pr, subject, review, submitting=False):
    checks = complete(pr["statusCheckRollup"]["contexts"])
    # GitHub creates a dependent result only after the producer finishes.
    # An absent result alone cannot show that the old route is inactive.
    producers = [c for c in checks if c.get("name") == PRODUCER]
    require(pr["headRefName"].casefold().startswith("queue/"), "review admission is limited to queue/ pilots")
    require(len(producers) <= 1, "missing or ambiguous legacy producer state")
    for producer in producers:
        suite = producer["checkSuite"]
        require(producer["status"] == "COMPLETED" and producer["conclusion"] == "SKIPPED"
                and suite["app"]["databaseId"] == APP and suite["commit"]["oid"] == subject["head"]
                and suite["workflowRun"]["event"] == "pull_request"
                and suite["workflowRun"]["file"]["path"] == ROUTED, "legacy PR producer may own this result")
    if not producers:
        # No PR checks yet and no PR trigger look identical in the rollup.
        # Read the candidate as data from the exact test merge.
        item = repo(f"contents/{ROUTED}?ref={subject['merge']}")
        require(item["encoding"] == "base64" and item["type"] == "file", "missing routed workflow")
        events = queue_lanes.triggers(base64.b64decode(item["content"]).decode("utf-8"))
        require(set(events) == {"merge_group", "workflow_dispatch"} and events["merge_group"] == "",
                "legacy PR trigger or unknown integration workflow")
    matching = [c for c in checks if c.get("name") == CHECK or c.get("context") == CHECK]
    if submitting:
        # The current job may already be visible, or not yet indexed. Never
        # overlay the existing PR gate while the two routes coexist.
        require(all(c.get("name") == CHECK
                    and c["checkSuite"]["app"]["databaseId"] == APP
                    and c["checkSuite"]["workflowRun"]["file"]["path"] == WORKFLOW
                    and c["checkSuite"]["workflowRun"]["event"] == "pull_request_review"
                    for c in matching), "another workflow already owns this PR result")
        return {}
    require(len(matching) == 1, "missing or ambiguous admission result")
    check = matching[0]
    require(check["isRequired"] is True and check["status"] == "COMPLETED"
            and check["conclusion"] == "SUCCESS", "required admission did not succeed")
    suite = check["checkSuite"]
    run = suite["workflowRun"]
    require(suite["app"]["databaseId"] == APP and suite["commit"]["oid"] in
            (subject["head"], subject["merge"]) and run["file"]["path"] == WORKFLOW
            and run["event"] == "pull_request_review"
            and run["displayTitle"] == f"PR {pr['number']} review {review['fullDatabaseId']}",
            "unexpected admission workflow, review, source or provider")
    run_id, attempt = run["databaseId"], run["runAttempt"]
    name = f"admission-{run_id}-{attempt}"
    artifacts = repo(f"actions/runs/{run_id}/artifacts?name={name}")
    require(artifacts["total_count"] == len(artifacts["artifacts"]) == 1,
            "missing or ambiguous admission artifact")
    item = artifacts["artifacts"][0]
    require(item["name"] == name and item["expired"] is False
            and item["workflow_run"]["id"] == run_id
            and item["workflow_run"]["head_sha"] == suite["commit"]["oid"]
            and 0 < item["size_in_bytes"] <= 128 * 1024
            and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"]),
            "invalid or expired admission artifact")
    return dict(check_id=check["databaseId"], run=run_id, attempt=attempt,
                artifact=item["id"], digest=item["digest"])


def receipt(result, record, run, attempt):
    return proof.canonical(dict(**result, receipt=record, run=str(run), attempt=str(attempt)))


def verify_archive(check, expected):
    # In the merge group, also compare the exact bytes retained by Actions.
    # Never extract a ZIP or log a temporary download URL.
    path = f"repos/{REPO}/actions/artifacts/{check['artifact']}/zip"
    raw = subprocess.check_output(["gh", "api", "--hostname", "github.com", path],
                                  stderr=subprocess.PIPE, timeout=30)
    require(check["digest"] == "sha256:" + proof.digest(raw), "admission archive digest changed")
    with zipfile.ZipFile(BytesIO(raw)) as archive:
        require(archive.namelist() == ["shipper-admission.json"]
                and archive.infolist()[0].file_size == len(expected)
                and archive.read("shipper-admission.json") == expected, "admission receipt changed")


def group_number(event, env):
    group = event["merge_group"]
    ref = group["head_ref"]
    match = re.fullmatch(r"refs/heads/gh-readonly-queue/main/pr-([1-9][0-9]*)-[0-9a-f]{40}", ref)
    require(match and event["action"] == "checks_requested"
            and env["GITHUB_EVENT_NAME"] == "merge_group" and env["GITHUB_REPOSITORY"] == REPO
            and env["GITHUB_REF"] == ref and group["base_ref"] == "refs/heads/main"
            and oid(group["head_sha"]) == group["head_commit"]["id"] == env["GITHUB_SHA"],
            "expected a single main merge group from GitHub")
    return int(match[1])


def group_identity(group, pr, subject):
    # Match both the immutable webhook and the live entry. A removed or
    # regenerated group cannot use another group's successful checks.
    entry = pr["mergeQueueEntry"]
    sha = group["head_sha"]
    require(entry and entry["id"] and entry["position"] == 1 and entry["state"] == "AWAITING_CHECKS"
            and entry["headCommit"]["oid"] == sha and sha not in (subject["head"], subject["merge"])
            and entry["baseCommit"]["oid"] == group["base_sha"] == subject["base"]
            and group["head_commit"]["tree_id"] == subject["tree"], "stale group or unreviewed tree")
    commit = repo(f"git/commits/{sha}")
    require(commit["sha"] == sha and commit["tree"]["sha"] == subject["tree"]
            and [p["sha"] for p in commit["parents"]] == [subject["base"]],
            "unexpected squash group ancestry")
    return dict(entry=entry["id"], group=sha)


def legacy_check(pr, subject):
    # Only used on non-pilot branches while the existing PR gate is active.
    contexts = complete(pr["statusCheckRollup"]["contexts"])
    checks = [c for c in contexts if c.get("name") == CHECK or c.get("context") == CHECK]
    require(len(checks) == 1 and checks[0]["isRequired"] is True and checks[0]["status"] == "COMPLETED"
            and checks[0]["conclusion"] == "SUCCESS", "missing required PR result")
    suite = checks[0]["checkSuite"]
    run = suite["workflowRun"]
    require(suite["app"]["databaseId"] == APP and suite["commit"]["oid"] in
            (subject["head"], subject["merge"]) and run["event"] == "pull_request"
            and run["file"]["path"] == ROUTED,
            "untrusted PR gate")
    producers = [c for c in contexts if c.get("name") == PRODUCER]
    require(len(producers) == 1 and producers[0]["status"] == "COMPLETED"
            and producers[0]["conclusion"] == "SUCCESS" and producers[0]["checkSuite"] == suite,
            "missing successful PR producer from the same run")
    return dict(check_id=checks[0]["databaseId"], run=run["databaseId"], attempt=run["runAttempt"])


def verify(number, event=None, *, group=None, pilot=False, plan=False):
    actions = event is not None or group is not None
    data = live(number, actions=actions)
    rule = check_rules(data, repo("branches/main"), repo("rules/branches/main"), actions=actions)
    pr = candidate(data)
    require(pr["number"] == number and pr["mergeable"] == "MERGEABLE", "test merge not ready")
    subject = current_subject(pr)
    result = dict(**subject, pull_request_id=pr["id"], app=APP, ruleset=rule, queue=data["mergeQueue"]["id"])
    identity = group_identity(group, pr, subject) if group is not None else {}
    if identity and pilot and not pr["headRefName"].casefold().startswith("queue/"):
        return dict(**result, **identity, **legacy_check(pr, subject))
    review, record = trusted_review(pr, subject)
    workflow = oid(repo(f"contents/{WORKFLOW}?ref={subject['base']}")["sha"])
    require(workflow == repo(f"contents/{WORKFLOW}?ref={subject['merge']}")["sha"],
            "admission workflow differs from protected main")
    result.update(workflow_blob=workflow, review=review["fullDatabaseId"],
                  receipt_sha256=proof.digest(proof.canonical(record).encode()))
    check = admission_check(pr, subject, review, submitting=event is not None)
    if event is not None:
        review_event(event, os.environ, subject, review)
        output = Path(os.environ["RUNNER_TEMP"]) / "shipper-admission.json"
        output.write_text(receipt(result, record, os.environ["GITHUB_RUN_ID"],
                                  os.environ["GITHUB_RUN_ATTEMPT"]), encoding="utf-8")
    if identity:
        verify_archive(check, receipt(result, record, check["run"], check["attempt"]).encode())
        if plan:
            result["selection"] = queue_lanes.plan(pr, repo)
    return dict(**result, **check, **identity)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("--check", type=int, metavar="PR", help="verify the required admission before queueing")
    choice.add_argument("--review", action="store_true", help="validate the submitted GitHub review")
    choice.add_argument("--group", action="store_true", help="recheck admission on the active merge group")
    parser.add_argument("--plan", action="store_true", help="select focused jobs at group creation")
    parser.add_argument("--pilot", action="store_true", help="allow the old PR gate outside queue/ in a group")
    args = parser.parse_args()
    try:
        require(not args.pilot or args.group, "--pilot is for merge groups only")
        require(not args.plan or (args.group and not args.pilot), "--plan requires a review-admitted group")
        if args.group:
            event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
            number = group_number(event, os.environ)
            result = verify(number, group=event["merge_group"], pilot=args.pilot, plan=args.plan)
            # Freeze optional lane selection at the start. Later label changes
            # do not cancel a running group or become shell input.
            selection = result.pop("selection") if args.plan else {}
            identity = proof.digest(proof.canonical(result).encode())
            with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
                print(f"identity={identity}", file=output)
                for key, values in selection.items():
                    print(f"{key}={proof.canonical(values)}", file=output)
        elif args.review:
            event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())
            result = verify(event["pull_request"]["number"], event)
        else:
            require(args.check > 0, "expected a PR number")
            result = verify(args.check)
        print(proof.canonical(result))
    except (AttributeError, KeyError, OSError, TypeError, ValueError, zipfile.BadZipFile,
            subprocess.SubprocessError) as error:
        parser.exit(1, f"NOT_PROVEN — {error}\n")


if __name__ == "__main__":
    main()
