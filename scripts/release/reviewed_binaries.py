"""Bind the four binaries approved at rehearsal to the exact release assets.

The workflow records its own identity. After the dispatch is complete, a
reviewer inspects a manifest derived from GitHub and the downloaded bytes.
Selection recomputes that manifest and requires a separately protected digest.
The release job checks the staged files again without a cross-run read token.
"""

import argparse
from datetime import datetime, timezone
import io
import json
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
import tempfile
import zipfile


proof = runpy.run_path(str(Path(__file__).with_name("verify_binary.py")))
require = proof["require"]
decode = proof["decode"]
digest = proof["digest"]
targets = proof["TARGETS"]
archive_name = proof["canonical_archive"]
REPOSITORY = "EffortlessMetrics/shipper"
WORKFLOW = ".github/workflows/release.yml"
SUMMARY = "release-binary-smoke"
IDENTITY = "release-identity-gate"
MANIFEST = "reviewed-binaries.json"
STAGE = Path("target/reviewed-binaries")
MAX_BUNDLE = 128 * 1024 * 1024
MAX_RECEIPT = 1024 * 1024
RUNNERS = {
    "x86_64-unknown-linux-gnu": "ubuntu-24.04",
    "x86_64-apple-darwin": "macos-15-intel",
    "aarch64-apple-darwin": "macos-15",
    "x86_64-pc-windows-msvc": "windows-2025",
}


def encoded(data):
    return (json.dumps(data, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()


def positive(value):
    require(re.fullmatch("[1-9][0-9]*", str(value)), "expected a positive decimal ID")
    return int(value)


def instant(value):
    stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(stamp.utcoffset() is not None, "timestamp has no UTC offset")
    return stamp.astimezone(timezone.utc)


def immutable_ref(ref, sha):
    """Use one accepted definition for binary review, recovery and completion."""
    if ref == sha:
        return sha
    name = ref.removeprefix("refs/tags/")
    require(ref.startswith("refs/tags/") and name not in ("main", sha) and not name.startswith("refs/")
            and not re.fullmatch(r"v[^/]*\.[^/]*\.[^/]*", name)
            and re.fullmatch(r"[A-Za-z0-9_+-][A-Za-z0-9_.+-]*(/[A-Za-z0-9_+-][A-Za-z0-9_.+-]*)*", name),
            "expected the approved SHA or a protected preparation tag as workflow ref")
    return name


def check_dispatch(context, sha, run_id, attempt):
    ref = context["workflow_ref"]
    prefix = f"{REPOSITORY}/{WORKFLOW}@"
    require(context["repository"] == REPOSITORY and context["workflow_sha"] == sha
            and context["event"] == "workflow_dispatch" and context["mode"] == "binaries"
            and context["run_id"] == run_id and context["run_attempt"] == attempt
            and ref.startswith(prefix), "wrong binary dispatch or workflow identity")
    immutable_ref(ref.removeprefix(prefix), sha)


def record():
    """Extend the existing aggregate with runner-observed context before upload."""
    path = Path("target/policy/release-binary-smoke.json")
    report = decode(path.read_bytes())
    context = {name: os.environ["GITHUB_" + name.upper()] for name in ("repository", "workflow_ref", "workflow_sha")}
    context.update(event=os.environ["GITHUB_EVENT_NAME"], mode=os.environ["DISPATCH_MODE"],
                   run_id=positive(os.environ["GITHUB_RUN_ID"]), run_attempt=positive(os.environ["GITHUB_RUN_ATTEMPT"]))
    check_dispatch(context, report["source_sha"], context["run_id"], context["run_attempt"])
    require(os.environ["GITHUB_SHA"] == report["source_sha"], "different dispatch checkout")
    report["dispatch"] = context
    path.write_bytes(encoded(report))


def api(path):
    # Keep credentials and any temporary artifact redirect out of diagnostics.
    result = subprocess.run(["gh", "api", "--method", "GET", f"repos/{REPOSITORY}/actions/{path}"],
                            capture_output=True, timeout=120, stdin=subprocess.DEVNULL)
    require(result.returncode == 0, "GitHub read failed for " + path)
    return result.stdout


def run_info(run_id, attempt, sha):
    run = decode(api(f"runs/{run_id}"))
    require(run["id"] == run_id and run["run_attempt"] == attempt and run["head_sha"] == sha
            and run["repository"]["full_name"] == run["head_repository"]["full_name"] == REPOSITORY
            and run["event"] == "workflow_dispatch" and run["path"] == WORKFLOW
            and run["status"] == "completed" and run["conclusion"] == "success",
            "unsuccessful, superseded or unrelated binary dispatch")
    return run


def listing(path, key):
    # This release workflow is bounded well below one page. Never use a partial listing.
    page = decode(api(path + "?per_page=100"))
    rows = page[key]
    require(page["total_count"] == len(rows) == len({row["id"] for row in rows}), "incomplete or duplicate " + key)
    return rows


def unique_named(items, name):
    matches = [item for item in items if item["name"] == name]
    require(len(matches) == 1, "missing or ambiguous " + name)
    return matches[0]


def read_bundle(raw, expected):
    files = {}
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        require(len(archive.infolist()) == len(expected), "incorrect bundle file count")
        for item in archive.infolist():
            name = item.filename
            require(name == item.orig_filename and name in expected and name not in files
                    and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG),
                    "unexpected or duplicate bundle member")
            limit = MAX_BUNDLE if name.endswith((".zip", ".tar.gz")) else MAX_RECEIPT
            require(0 < item.file_size <= limit, "invalid bundle member size")
            files[name] = archive.read(item)
    return files


def fetch_bundle(artifacts, jobs, run, name, job_name, step_name, expected):
    item = unique_named(artifacts, name)
    job = unique_named(jobs, job_name)
    step = unique_named(job["steps"], step_name)
    require(job["run_id"] == run["id"] and job["run_attempt"] == run["run_attempt"]
            and job["head_sha"] == run["head_sha"] and job["status"] == step["status"] == "completed"
            and job["conclusion"] == step["conclusion"] == "success", "missing successful upload for " + name)
    origin = item["workflow_run"]
    require(origin["id"] == run["id"] and origin["head_sha"] == run["head_sha"]
            and item["expired"] is False and instant(item["expires_at"]) > datetime.now(timezone.utc)
            and instant(step["started_at"]) <= instant(item["created_at"]) <= instant(step["completed_at"]),
            "wrong attempt or expired artifact " + name)
    require(0 < item["size_in_bytes"] <= MAX_BUNDLE, "invalid archive size")
    artifact_id = positive(item["id"])
    raw = api(f"artifacts/{artifact_id}/zip")
    require(len(raw) == item["size_in_bytes"] and item["digest"] == "sha256:" + digest(raw),
            "Actions ZIP size or digest mismatch for " + name)
    receipt = {key: item[key] for key in ("id", "digest", "size_in_bytes", "created_at", "expires_at")}
    receipt.update(job=job_name, job_id=positive(job["id"]), step=step_name, step_number=positive(step["number"]))
    return receipt, read_bundle(raw, expected)


def asset_names(target):
    return {archive_name(target) + suffix for suffix in ("", ".sha256", ".metadata.json", ".smoke.json")}


def check_sidecars(files, target, identity):
    name = archive_name(target)
    checksum = files[name + ".sha256"].decode()
    require(re.fullmatch(digest(files[name]) + r" [ *]" + re.escape(name) + r"\r?\n?", checksum),
            "invalid checksum for " + name)
    require(decode(files[name + ".metadata.json"]) == {
        "schema_version": "shipper.release_binary.v1", "source_sha": identity["approved_sha"],
        "source_tree": identity["approved_tree"], "target": target, "artifact": name,
        "runner": RUNNERS[target], "retention_days": 7}, "invalid metadata for " + name)


def approved_identity():
    """The same protected source approval and authority policy as the identity gate."""
    identity = {field: os.environ[field.upper()] for field in (
        "approved_sha", "approved_tree", "approved_version", "approval_record_ref",
        "approval_record_sha", "approved_registry", "approved_auth_posture")}
    identity.update(schema_version="shipper.release_identity.v1", tag=None,
                    registry=identity.pop("approved_registry"), auth_posture=identity.pop("approved_auth_posture"),
                    preflight_authority_policy=os.environ.get("APPROVED_PREFLIGHT_AUTHORITY", "require_proven"))
    proof["validate_approval"](identity["approved_sha"], identity["approved_tree"], identity["approved_version"])
    require(identity["registry"] == "crates-io" and identity["auth_posture"] in ("trusted_publishing", "fallback_secret")
            and identity["approval_record_ref"].strip() and identity["approval_record_sha"].strip()
            and identity["preflight_authority_policy"] in ("require_proven", "public_owners_unverified"),
            "invalid release approval")
    return identity


def inspect(run_id, attempt, identity, scratch):
    """Return a stable manifest and the payloads only after all six downloads pass."""
    sha, tree, version = (identity[key] for key in ("approved_sha", "approved_tree", "approved_version"))
    run = run_info(run_id, attempt, sha)
    jobs = listing(f"runs/{run_id}/attempts/{attempt}/jobs", "jobs")
    artifacts = listing(f"runs/{run_id}/artifacts", "artifacts")
    receipts = {}
    assets = {}

    def fetch(name, job, step, files):
        receipts[name], contents = fetch_bundle(artifacts, jobs, run, name, job, step, files)
        return contents

    issuer = fetch(IDENTITY, "Release identity gate", "Retain sanitized identity evidence", {"release-identity.json"})
    require(decode(issuer["release-identity.json"]) == identity, "dispatch did not use the approved identity")
    retained = fetch(SUMMARY, "Verify release binaries", "Retain packaged executable verification",
                     {"release-binary-smoke.json"})
    summary = decode(retained["release-binary-smoke.json"])
    context = summary.pop("dispatch")
    check_dispatch(context, sha, run_id, attempt)
    ref = context["workflow_ref"].split("@", 1)[1]
    require(run["head_branch"] in ((None, sha) if ref == sha else (ref.split("/", 2)[2],)),
            "binary workflow ref does not match the run")

    for target in targets:
        name = "shipper-" + target
        files = fetch(name, f"Build {target}", "Upload artifact", asset_names(target))
        check_sidecars(files, target, identity)
        directory = scratch / name
        directory.mkdir()
        for filename, data in files.items():
            (directory / filename).write_bytes(data)
        assets.update(files)

    # Reuse the actual native archive and receipt consumer. Its paths are
    # relative to the aggregate job's download directory, not this temp dir.
    actual = proof["aggregate"](scratch, sha, tree, version, scratch / "verified.json")
    for item in actual["targets"]:
        receipt = Path(item["smoke_receipt"]).relative_to(scratch)
        item["smoke_receipt"] = (Path("artifacts") / receipt).as_posix()
    require(actual == summary, "retained aggregate differs from the four downloaded archives")
    run_info(run_id, attempt, sha)
    manifest = {"schema_version": "shipper.reviewed_binaries.v1", "dispatch": context,
                "identity": identity, "bundles": receipts, "assets": {key: digest(data) for key, data in assets.items()}}
    return manifest, assets


def approval():
    match = re.fullmatch(r"([1-9][0-9]*):([1-9][0-9]*):sha256:([0-9a-f]{64})", os.environ.get("APPROVED_BINARY_SET", ""))
    require(match, "missing or invalid protected binary approval")
    return int(match[1]), int(match[2]), match[3]


def verify_manifest(raw, identity, approved):
    run_id, attempt, expected = approved
    require(digest(raw) == expected, "manifest differs from the reviewed dispatch")
    manifest = decode(raw)
    require(manifest["schema_version"] == "shipper.reviewed_binaries.v1" and manifest["identity"] == identity,
            "incorrect reviewed release identity")
    check_dispatch(manifest["dispatch"], identity["approved_sha"], run_id, attempt)
    require(set(manifest["bundles"]) == {IDENTITY, SUMMARY} | {"shipper-" + target for target in targets},
            "incomplete approval")
    require(all(instant(row["expires_at"]) > datetime.now(timezone.utc) for row in manifest["bundles"].values()),
            "reviewed evidence has expired")
    require(set(manifest["assets"]) == set().union(*(asset_names(t) for t in targets)), "incorrect release asset set")
    return manifest


def verify_stage(stage, identity, approved):
    require(stage.is_dir() and not stage.is_symlink(), "missing or invalid staging directory")
    require(all(path.is_file() and not path.is_symlink() for path in stage.iterdir()), "non-file in staged assets")
    manifest = verify_manifest((stage / MANIFEST).read_bytes(), identity, approved)
    require({path.name for path in stage.iterdir()} == set(manifest["assets"]) | {MANIFEST}, "unexpected staged files")
    for name, expected in manifest["assets"].items():
        require(proof["sha256_file"](stage / name) == expected, "staged release asset differs: " + name)


def select(stage, identity, approved):
    with tempfile.TemporaryDirectory(prefix="reviewed-binaries-") as temp:
        manifest, assets = inspect(*approved[:2], identity, Path(temp))
    raw = encoded(manifest)
    verify_manifest(raw, identity, approved)
    stage.mkdir(parents=True, exist_ok=False)
    (stage / MANIFEST).write_bytes(raw)
    for name, data in assets.items():
        (stage / name).write_bytes(data)
    verify_stage(stage, identity, approved)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    commands.add_parser("record", help="bind observed dispatch context to the native aggregate")
    review = commands.add_parser("inspect", help="write the verified manifest to stdout for external review")
    review.add_argument("--run-id", type=positive, required=True)
    review.add_argument("--attempt", type=positive, required=True)
    commands.add_parser("select", help="stage only the reviewed release archives")
    commands.add_parser("verify", help="recheck the same-run staging transfer without network access")
    args = parser.parse_args()
    if args.mode == "record":
        record()
        return
    identity = approved_identity()
    proof["source_identity"](identity["approved_sha"], identity["approved_tree"])
    if args.mode == "inspect":
        with tempfile.TemporaryDirectory(prefix="reviewed-binaries-") as temp:
            manifest, _ = inspect(args.run_id, args.attempt, identity, Path(temp))
        raw = encoded(manifest)
        print(f"Binary set for review {args.run_id}:{args.attempt}:sha256:{digest(raw)}", file=sys.stderr)
        sys.stdout.buffer.write(raw)
    elif args.mode == "select":
        select(STAGE, identity, approval())
    else:
        verify_stage(STAGE, identity, approval())


if __name__ == "__main__":
    try:
        main()
    except (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError, zipfile.BadZipFile) as error:
        sys.exit(f"Reviewed binary verification failed: {error}")
