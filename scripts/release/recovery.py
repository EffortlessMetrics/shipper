"""Bind isolated resume evidence to the approved predecessor and current run."""

from datetime import datetime
import os
from pathlib import Path
import re
import runpy
import sys

helpers = runpy.run_path(str(Path(__file__).with_name("reviewed_binaries.py")))
decode, digest, encoded, require = (helpers[k] for k in ("decode", "digest", "encoded", "require"))
FIXED = ("release-identity.json", "plan.txt", "preflight.json", "preflight_workspace_verify.txt")
REQUIRED = (*FIXED, "events.jsonl", "state.json")
OPTIONAL = ("receipt.json", "reconciliation.json")
FRESH = ("status.json", "preflight.json", "preflight_workspace_verify.txt", "audit.jsonl")


def inputs(files):
    require(all(files.get(name) for name in REQUIRED), "incomplete recovery inputs")
    return {name: digest(files[name]) for name in (*REQUIRED, *OPTIONAL) if name in files}


def check_audit(fresh):
    report = decode(fresh["preflight.json"])
    decode(fresh["status.json"])
    audit = fresh["audit.jsonl"]
    require(audit.endswith(b"\n"), "unfinished recovery audit")
    events = [decode(line) for line in audit.splitlines()]
    packages = report["packages"]
    expected = ["preflight_started", "registry_policy_applied", "preflight_workspace_verify",
                *(["preflight_ownership_check"] * len(packages)), "preflight_complete"]
    require([row["event_type"]["type"] for row in events] == expected, "missing or repeated audit event")
    for row in events:
        stamp = row["timestamp"]
        require(isinstance(stamp, str) and stamp.endswith("Z") and "T" in stamp
                and datetime.fromisoformat(stamp[:-1] + "+00:00").tzinfo is not None,
                "invalid recovery audit timestamp")
        if row["event_type"]["type"] != "preflight_ownership_check":
            require(row["package"] == "all", "wrong global audit package")
    policy = events[1]["event_type"]["evidence"]
    require(policy["posture"] == "public_default" and policy["allow_private"] is False
            and policy["allow_loopback"] is False and policy["credential_authority"] == "https://crates.io:443"
            and policy["index_authority"] == "https://index.crates.io:443", "wrong recovery registry")
    dry = events[2]["event_type"]
    require(dry["passed"] is True and dry["status"] == "passed" and dry["output"] == report["dry_run_output"]
            and events[-1]["event_type"]["finishability"] == report["finishability"], "contradictory recovery audit")
    for row, package in zip(events[3:-1], packages, strict=True):
        check = row["event_type"]
        require(row["package"] == package["name"] + "@" + package["version"]
                and check["crate_name"] == package["name"] and check["owners_query_status"] == "passed"
                and check["verified"] is package["ownership_verified"], "wrong recovery owners evidence")


def record(previous, auth, run_id, predecessor, fresh):
    require(re.fullmatch(r"[1-9][0-9]*:1:[1-9][0-9]*:sha256:[0-9a-f]{64}", predecessor),
            "invalid predecessor identity")
    require(set(fresh) == set(FRESH) and all(fresh.values()), "incomplete recovery assessment")
    check_audit(fresh)
    return encoded(dict(schema_version="shipper.release_recovery.v1", run_id=run_id,
                        predecessor=predecessor, checkpoint=inputs(previous), auth=digest(auth),
                        assessment={name: data.decode("utf-8") for name, data in fresh.items()}))


def retained(previous, current, run_id, predecessor):
    raw = current.get(f"recovery-{run_id}.json")
    require(raw, "missing recovery assessment")
    fresh = {key: value.encode("utf-8") for key, value in decode(raw)["assessment"].items()}
    require(raw == record(previous, current["auth-evidence.json"], run_id, predecessor, fresh),
            "recovery assessment binding mismatch")
    return fresh


def read_file(path):
    require(path.is_file() and not path.is_symlink(), "missing or invalid recovery evidence")
    return path.read_bytes()


def main():
    state = Path(".shipper")
    files = {name: read_file(state / name) for name in (*REQUIRED, *OPTIONAL)
             if (state / name).exists() or (state / name).is_symlink()}
    original = digest(encoded(inputs(files)))
    if sys.argv[1:] == ["snapshot"]:
        print(original)
        return
    require(original == os.environ["CHECKPOINT_SHA256"], "predecessor changed during assessment")
    run_id = helpers["positive"](os.environ["GITHUB_RUN_ID"])
    path = state / f"recovery-{run_id}.json"
    files["auth-evidence.json"] = read_file(state / "auth-evidence.json")
    predecessor = os.environ["PREDECESSOR"]
    if sys.argv[1:] == ["check"]:
        files[path.name] = read_file(path)
        require(digest(files[path.name]) == os.environ["ASSESSMENT_SHA256"], "assessment changed")
        retained(files, files, run_id, predecessor)
        return
    require(len(sys.argv) == 3 and sys.argv[1] == "seal", "unknown recovery operation")
    directory = Path(sys.argv[2])
    fresh = {name: read_file(directory / name) for name in FRESH}
    raw = record(files, files["auth-evidence.json"], run_id, predecessor, fresh)
    with path.open("xb") as output:
        output.write(raw)
    print(digest(raw))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, TypeError, AttributeError, IndexError):
        sys.exit("Recovery stopped: missing, inconsistent or changed evidence")
