"""Read-only release checks after normal or resumed Shipper publication.

Run from a clean, approved Linux checkout. Stage reviewed bytes for a human
operator and report the single remaining operation. No repository writes,
registry uploads, release edits or tag creation are available to this program.
"""

import argparse
from datetime import datetime, timezone
import io
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import uuid
import zipfile

binary = runpy.run_path(str(Path(__file__).with_name("reviewed_binaries.py")))
require, decode, encoded = (binary[k] for k in ("require", "decode", "encoded"))
digest, instant, positive = (binary[k] for k in ("digest", "instant", "positive"))
REPO = binary["REPOSITORY"]
STATE = "shipper-state-final"
PUBLIC_STATE = "shipper-release-state.tar.gz"
LIMIT = binary["MAX_BUNDLE"]
recovery = runpy.run_path(str(Path(__file__).with_name("recovery.py")))
FIXED = recovery["FIXED"]
REQUIRED = (*FIXED, "auth-evidence.json", "state.json", "events.jsonl")


def run(label, command, *, cwd=None, env=None, timeout=120):
    # A failure can contain an authenticated redirect or raw checkpoint data.
    result = subprocess.run(command, cwd=cwd, env=env, timeout=timeout, stdin=subprocess.DEVNULL,
                            capture_output=True)
    require(result.returncode == 0, label + " failed")
    return result.stdout


def github(path, *, download=False):
    endpoint = f"repos/{REPO}" + ("/" + path if path else "")
    args = ["gh", "api", "--hostname", "github.com", "--method", "GET", endpoint]
    if download:
        args += ["-H", "Accept: application/octet-stream"]
    data = run("GitHub read", args)
    return data if download else decode(data)


def public(url):
    return run("public download", ["curl", "-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https",
                                   "--max-filesize", str(LIMIT), url], env={"PATH": os.environ["PATH"]})


def check_tag(name, sha, *, preparation=False):
    ref = github("git/ref/tags/" + name)
    obj = ref["object"]
    oid = obj["sha"]
    require(ref["ref"] == "refs/tags/" + name and re.fullmatch("[0-9a-f]{40}", oid), "wrong tag ref")
    if obj["type"] == "tag":
        annotated = github("git/tags/" + oid)
        require(annotated["sha"] == oid and annotated["tag"] == name, "wrong annotated tag")
        obj = annotated["object"]
    else:
        require(preparation, "expected an annotated release tag")
    require(obj["type"] == "commit" and obj["sha"] == sha,
            ("workflow " if preparation else "") + "tag does not point at the approved source")
    return oid


def check_refs(sha, tag, tag_oid):
    main = github("git/ref/heads/main")
    require(main["ref"] == "refs/heads/main" and main["object"]["type"] == "commit" and main["object"]["sha"] == sha,
            "expected the approved main")
    require(check_tag(tag, sha) == tag_oid, "tag does not match the recorded tag object")
    ref = os.environ["WORKFLOW_REF"]
    require(os.environ["WORKFLOW_SHA"] == sha, "wrong workflow definition")
    definition = ref if ref == sha or ref.startswith("refs/") else "refs/tags/" + ref
    name = binary["immutable_ref"](definition, sha)
    if name == sha:
        return dict(ref=sha, sha=sha)
    require(name != tag, "the release tag cannot be a preparation workflow ref")
    return dict(ref=name, sha=sha, tag_oid=check_tag(name, sha, preparation=True))


def dispatch_matches(branch, workflow):
    return branch == workflow["ref"] or (workflow["ref"] == workflow["sha"] and branch is None)


def checkpoint_list(sha, approved):
    """An independently reviewed, ordered list chooses the chain. The API can only veto it."""
    rows = []
    for page in range(1, 101):
        data = decode(binary["api"](f"artifacts?name={STATE}&per_page=100&page={page}"))
        if page == 1:
            count = data["total_count"]
        require(data["total_count"] == count and data["artifacts"], "incomplete checkpoint listing")
        rows.extend(data["artifacts"])
        if len(rows) >= count:
            break
    require(len(rows) == count == len({r["id"] for r in rows}), "duplicate or incomplete checkpoints")
    require(all(r["name"] == STATE and re.fullmatch("[0-9a-f]{40}", r["workflow_run"]["head_sha"])
                for r in rows), "unattributed checkpoint")
    chain = sorted((r for r in rows if r["workflow_run"]["head_sha"] == sha), key=lambda r: instant(r["created_at"]))
    require(chain and len(chain) == len({instant(r["created_at"]) for r in chain})
            and len(chain) == len({r["workflow_run"]["id"] for r in chain}), "ambiguous checkpoint history")
    keys = []
    for item in chain:
        require(item["expired"] is False and instant(item["expires_at"]) > datetime.now(timezone.utc)
                and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"]), "expired or invalid checkpoint")
        keys.append(f'{positive(item["workflow_run"]["id"])}:1:{positive(item["id"])}:{item["digest"]}')
    require(keys == approved, "review every checkpoint through the newest one in chronological order")
    return chain


def check_producer(item, workflow, tag, first):
    run_id = item["workflow_run"]["id"]
    info = decode(binary["api"](f"runs/{run_id}"))
    require(info["id"] == run_id and info["run_attempt"] == 1 and info["status"] == "completed"
            and info["path"] == binary["WORKFLOW"] and info["head_sha"] == workflow["sha"]
            and info["repository"]["full_name"] == info["head_repository"]["full_name"] == REPO
            and info["event"] == ("push" if first else "workflow_dispatch")
            and (info["head_branch"] == tag if first else dispatch_matches(info["head_branch"], workflow)),
            "wrong checkpoint producer")
    return run_id


def checkpoint_files(item, workflow, tag, first, last):
    run_id = check_producer(item, workflow, tag, first)
    job_name, command, upload = (
        ("Publish to crates.io (via shipper)", "shipper publish", "Upload .shipper/ (final state)") if first
        else ("Release resume", "shipper resume", "Upload .shipper/ (post-resume state)")
    )
    jobs = binary["listing"](f"runs/{run_id}/attempts/1/jobs", "jobs")
    job = binary["unique_named"](jobs, job_name)
    require(job["run_id"] == run_id and job["run_attempt"] == 1 and job["head_sha"] == workflow["sha"]
            and job["status"] == "completed", "wrong checkpoint job")
    # Failed setup can also leave diagnostic artifacts. Require the completed
    # first-attempt chain through the invocation, upload and recorded receipt.
    before = ("shipper preflight",) if first else (
        "Bind approved recovery predecessor", "Recheck predecessor after transfer",
        "Snapshot recovery inputs", "Inspect recovered state", "Verify retained plan and preflight before resume",
        "Record release auth evidence", "Enforce approved authentication posture",
        "Assess recovery against the approved checkpoint", "Recheck live release refs before resume",
    )
    names = (*before, command, upload, "Record recovery checkpoint")
    previous = None
    for name in names:
        step = binary["unique_named"](job["steps"], name)
        # An interrupted command can produce the immediate predecessor of a
        # successful recovery. The last invocation itself must have succeeded.
        if name == command:
            allowed = ("success",) if last else ("success", "failure", "cancelled", "timed_out")
            require(step["status"] == "completed" and step["conclusion"] in allowed,
                    "missing or unsuccessful release invocation")
        else:
            require(step["status"] == "completed" and step["conclusion"] == "success", "unproven recovery step")
        start, end = instant(step["started_at"]), instant(step["completed_at"])
        require(start <= end and (previous is None or
                (previous["number"] < step["number"] and instant(previous["completed_at"]) <= start)),
                "incorrect recovery step order")
        if name == upload:
            require(start <= instant(item["created_at"]) <= end, "missing checkpoint upload evidence")
        previous = step
    size = item["size_in_bytes"]
    require(0 < size <= LIMIT, "invalid checkpoint size")
    raw = binary["api"](f'artifacts/{item["id"]}/zip')
    require(len(raw) == size and "sha256:" + digest(raw) == item["digest"], "wrong checkpoint download")
    files = {}
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        require(sum(f.file_size for f in archive.infolist()) <= LIMIT, "checkpoint is too large")
        for f in archive.infolist():
            name = f.filename
            require(name == f.orig_filename and name not in files and re.fullmatch(r"(cache/sh/ip/)?[\w.-]+", name)
                    and name.split("/")[-1] not in (".", "..")
                    and stat.S_IFMT(f.external_attr >> 16) in (0, stat.S_IFREG),
                    "unexpected checkpoint member")
            files[name] = archive.read(f)
    require(all(files.get(name) for name in REQUIRED), "incomplete checkpoint")
    return files


def check_auth(auth, identity, run_id, first):
    posture = identity["auth_posture"]
    sha = identity["approved_sha"]
    fields = dict(schema_version="shipper.release_auth_evidence.v1", workflow="Release", environment="release",
                  job="publish-crates-io" if first else "release-resume", commit=sha, tree=identity["approved_tree"],
                  run_id=str(run_id), run_attempt="1", workflow_event_commit=sha, selected_token_source=posture)
    action, fallback = auth.get("auth_action"), auth.get("fallback")
    trusted = posture == "trusted_publishing"
    # A configured fallback can be unused. The workflow selects it only
    # when the action produced no token, including a successful empty output.
    require(all(auth.get(k) == v for k, v in fields.items())
            and isinstance(action, dict) and isinstance(fallback, dict)
            and action.get("name") == "rust-lang/crates-io-auth-action@v1"
            and action.get("outcome") in ("success", "failure") and (not trusted or action["outcome"] == "success")
            and action.get("token_minted") is trusted and fallback.get("used") is (not trusted)
            and type(fallback.get("configured")) is bool and (trusted or fallback["configured"]),
            "checkpoint authentication mismatch")


def history(chain, identity, tag, workflow):
    previous = None
    assessments = []
    for index, item in enumerate(chain):
        files = checkpoint_files(item, workflow, tag, index == 0, index == len(chain) - 1)
        require(decode(files["release-identity.json"]) == identity, "wrong retained approval")
        check_auth(decode(files["auth-evidence.json"]), identity, item["workflow_run"]["id"], index == 0)
        if previous:
            require(all(files[k] == previous[k] for k in FIXED)
                    and files["events.jsonl"].startswith(previous["events.jsonl"]),
                    "resume lost or replaced release evidence")
            old = decode(previous["state.json"])
            new = decode(files["state.json"])
            require(old["plan_id"] == new["plan_id"] and all(
                new["packages"][key]["attempts"] >= value["attempts"] for key, value in old["packages"].items()
            ), "resume lost retained attempts")
            prior = chain[index - 1]
            key = f'{prior["workflow_run"]["id"]}:1:{prior["id"]}:{prior["digest"]}'
            fresh = recovery["retained"](previous, files, item["workflow_run"]["id"], key)
            assessments.append((previous, fresh))
        previous = files
    require(previous.get("receipt.json"), "no final receipt")
    return previous, assessments


def clean_env():
    return {k: os.environ[k] for k in ("PATH", "HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN") if k in os.environ}


def plan_identity(plan):
    # Locations and display text vary between the runner and operator checkout.
    return (plan["schema_version"], plan["plan_id"], plan["registry"], plan["publishable_count"],
            [(p["order"], p["name"], p["version"], p["dependencies"]) for p in plan["packages"]])


def resume_advice(status):
    outcome = status["outcome"]
    require(status["schema_version"] == "shipper.status.durable.v1"
            and outcome["publication_performed"] is False and outcome["safe_to_resume"]["value"] is True
            and outcome["next_action"]["kind"] == "resume", "unsafe predecessor advice")
    return outcome["plan_id"], outcome["status"], outcome.get("execution_result")


def verify_completion(files, temp, assessments=()):
    # Use the real plan validator and durable status, including trusted resume
    # skips, receipt correlation and the full-plan completion check. Never replay.
    state = temp / ".shipper"
    state.mkdir()
    for name, data in files.items():
        if not name.startswith("cache/"):
            (state / name).write_bytes(data)
    build = temp / "build"
    env = clean_env()
    run("approved tools build", ["cargo", "build", "--locked", "-p", "shipper", "-p", "xtask",
                                "--bin", "shipper", "--bin", "xtask", "--target-dir", build],
        env=env, timeout=1800)
    tools = build / "debug"
    run("retained release preflight", [tools / "xtask", "verify-release-preflight"], cwd=temp,
        env=dict(env, APPROVED_PREFLIGHT_PLAN_ID=os.environ["APPROVED_PREFLIGHT_PLAN_ID"]))
    for index, (prior, assessment) in enumerate(assessments):
        root = temp / f"resume-{index}"
        checkpoint = root / ".shipper"
        fresh = root / "fresh"
        checkpoint.mkdir(parents=True)
        fresh.mkdir()
        for name in recovery["inputs"](prior):
            (checkpoint / name).write_bytes(prior[name])
        for name, data in assessment.items():
            (fresh / name).write_bytes(data)
        observed = decode(run("predecessor durable status", [tools / "shipper", "status", "--durable",
                              "--format", "json", "--state-dir", checkpoint, "--registry", "crates-io"], env=env))
        require(resume_advice(observed) == resume_advice(decode(assessment["status.json"])),
                "predecessor advice mismatch")
        run("retained recovery assessment", [tools / "xtask", "verify-release-preflight", "--recovery-dir", fresh],
            cwd=root, env=dict(env, APPROVED_PREFLIGHT_PLAN_ID=os.environ["APPROVED_PREFLIGHT_PLAN_ID"]))
    plan = decode(files["plan.txt"])
    current = decode(run("approved checkout plan", [tools / "shipper", "plan", "--registry", "crates-io",
                                                  "--format", "json"], env=env))
    require(plan_identity(current) == plan_identity(plan), "retained plan differs from the approved plan")
    status = decode(run("durable status", [tools / "shipper", "status", "--durable", "--format", "json",
                                          "--state-dir", state, "--registry", "crates-io"], env=env))
    outcome = status["outcome"]
    require(status["schema_version"] == "shipper.status.durable.v1" and outcome["status"] == "terminal"
            and outcome["publication_performed"] is False and outcome["execution_result"] == "success"
            and outcome["plan_id"] == plan["plan_id"] == decode(files["preflight.json"])["plan_id"],
            "expected successful full-plan durable completion")
    return plan


def public_checksums(plan, version):
    checksums = {}
    for package in plan["packages"]:
        name = package["name"]
        require(re.fullmatch(r"shipper(?:-[a-z-]+)?", name) and package["version"] == version,
                "unexpected package")
        rows = [decode(line) for line in public("https://index.crates.io/sh/ip/" + name).splitlines() if line.strip()]
        require(all(row["name"] == name and isinstance(row["vers"], str)
                    and type(row["yanked"]) is bool for row in rows), "invalid sparse index row")
        matches = [r for r in rows if r["vers"] == version]
        require(len(matches) == 1 and matches[0]["yanked"] is False
                and re.fullmatch("[0-9a-f]{64}", matches[0]["cksum"]), "missing or yanked version for " + name)
        checksums[name] = matches[0]["cksum"]
    require(len(plan["packages"]) == len(checksums) == 13 and "shipper" in checksums, "incomplete release train")
    return checksums


def verify_public(plan, version, temp):
    # Resolve all thirteen exact versions together. A later compatible
    # release must not mask a missing package in this train.
    public_root = temp / "consumer"
    public_root.mkdir()
    checksums = public_checksums(plan, version)
    dependencies = [f'{name} = "={version}"' for name in checksums]
    (public_root / "lib.rs").touch()
    (public_root / "Cargo.toml").write_text(
        '[workspace]\n[package]\nname = "consumer"\nversion = "0.0.0"\nedition = "2024"\n'
        '[lib]\npath = "lib.rs"\n[dependencies]\n' + "\n".join(dependencies) + "\n", encoding="utf-8")
    env = dict(clean_env(), CARGO_HOME=str(temp / "public-cargo"))

    def invoke(label, *args):
        return run(label, list(args), cwd=public_root, env=env, timeout=1800)

    invoke("public resolution", "cargo", "generate-lockfile")
    lock = (public_root / "Cargo.lock").read_bytes()
    packages = tomllib.loads(lock.decode())["package"]
    for name, checksum in checksums.items():
        hits = [p for p in packages if p["name"] == name and p["version"] == version]
        require(len(hits) == 1 and hits[0]["checksum"] == checksum
                and hits[0]["source"] == "registry+https://github.com/rust-lang/crates.io-index",
                "published dependency resolution differs for " + name)
    root = temp / "install"
    invoke("clean public install", "cargo", "install", "shipper", "--version", "=" + version,
           "--registry", "crates-io", "--locked", "--root", root)
    exe = root / "bin" / "shipper"
    installed = invoke("public version", exe, "--version").decode().strip()
    require(installed == "shipper " + version, "incorrect installed version")
    help_checks = {}
    for cmd in ("doctor", "plan", "preflight", "publish", "resume", "status"):
        output = invoke("installed " + cmd + " help", exe, cmd, "--help")
        require([line for line in output.splitlines() if line.startswith(b"Usage:")] ==
                [f"Usage: shipper {cmd} [OPTIONS]".encode()], "unexpected help for " + cmd)
        help_checks[cmd] = digest(output)
    return dict(crates=checksums, resolved_lock_sha256=digest(lock), installed=installed,
                help_sha256=help_checks, binary_sha256=binary["proof"]["sha256_file"](exe))


def verify_public_state(blob, files):
    # The existing push job uses tar with runner timestamps. Compare member
    # bytes, never repackage or publish a private recovery checkpoint.
    found = set()
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as archive:
        for member in archive:
            if member.isdir() and member.name in (STATE, f"{STATE}/cache", f"{STATE}/cache/sh", f"{STATE}/cache/sh/ip"):
                continue
            name = member.name.removeprefix(STATE + "/")
            require(name != member.name and name in files and name not in found and member.isfile()
                    and member.size == len(files[name]) and archive.extractfile(member).read() == files[name],
                    "public state differs from the reviewed checkpoint")
            found.add(name)
    require(found == set(files), "public state is incomplete")


def lookup_release(tag):
    # Listing (including drafts) avoids treating an authorization error as
    # absence. This release has only 16 approved assets and one optional tar.
    repository = github("")
    require(repository["full_name"] == REPO and repository["permissions"]["push"] is True,
            "release operator access is required to see drafts")
    releases = github("releases?per_page=100")
    require(len(releases) < 100, "release listing truncated")
    matches = [r for r in releases if r["tag_name"] == tag]
    require(len(matches) <= 1, "ambiguous release")
    return matches[0] if matches else None


def release_status(tag, sha, notes, expected, files):
    release = lookup_release(tag)
    if release is None:
        return dict(operation="create_draft", assets={})
    rid = positive(release["id"])
    draft = release["draft"]
    require(type(draft) is bool and release["prerelease"] is False
            and release["target_commitish"] in ("main", sha)
            and release["body"].replace("\r\n", "\n").removesuffix("\n") == notes.removesuffix("\n"),
            "existing release differs from approved source or notes")
    rows = github(f"releases/{rid}/assets?per_page=100")
    require(len(rows) < 100 and len(rows) == len({r["id"] for r in rows}), "ambiguous release assets")
    assets = {}
    for item in rows:
        name = item["name"]
        aid = positive(item["id"])
        require((name in expected or name == PUBLIC_STATE) and name not in assets
                and item["state"] == "uploaded" and 0 < item["size"] <= LIMIT, "unexpected release asset")
        data = (github(f"releases/assets/{aid}", download=True) if draft
                else public(f"https://github.com/{REPO}/releases/download/{tag}/{name}"))
        actual = digest(data)
        require(len(data) == item["size"] and item["digest"] == "sha256:" + actual, "asset transfer mismatch")
        if name == PUBLIC_STATE:
            verify_public_state(data, files)
        else:
            require(actual == expected[name], "asset differs from approved bytes: " + name)
        assets[name] = dict(id=aid, sha256=actual)
    missing = sorted(set(expected) - set(assets))
    require(not (missing and release.get("immutable")), "immutable release is incomplete")
    operation = "upload_missing" if missing else "publish_draft" if draft else "complete"
    return dict(operation=operation, release_id=rid, draft=draft, target_commitish=release["target_commitish"],
                immutable=release.get("immutable", False), missing=missing, assets=assets)


def confirm_release(status, tag, notes):
    latest = lookup_release(tag)
    if status["operation"] == "create_draft":
        require(latest is None, "release changed during verification")
        return
    rid = status["release_id"]
    confirm = github(f"releases/{rid}")
    for row in (latest, confirm):
        require(row and row["id"] == rid and row["tag_name"] == tag and row["draft"] is status["draft"]
                and row["prerelease"] is False and row["target_commitish"] == status["target_commitish"]
                and row.get("immutable", False) is status["immutable"]
                and row["body"].replace("\r\n", "\n").removesuffix("\n") == notes.removesuffix("\n"),
                "release changed during verification")
    require(len(confirm["assets"]) == len(status["assets"])
            and {(a["id"], a["name"], a["digest"], a["state"]) for a in confirm["assets"]}
            == {(a["id"], name, "sha256:" + a["sha256"], "uploaded") for name, a in status["assets"].items()},
            "release changed during verification")


def verify(checkpoints, output, tag_oid, report_sha256=None, operation=None):
    report_path = output / "finalization.json"
    require((report_sha256 is None) == (operation is None), "recheck requires the report digest and operation")
    if report_sha256 is not None:
        raw = report_path.read_bytes()
        require(not output.is_symlink() and not report_path.is_symlink() and digest(raw) == report_sha256,
                "unreviewed report")
        reviewed = decode(raw)
        require(reviewed["schema_version"] == "shipper.finalization.v1"
                and reviewed["release"]["operation"] == operation, "wrong reviewed operation")
    identity = binary["approved_identity"]()
    sha, tree, version = (identity[k] for k in ("approved_sha", "approved_tree", "approved_version"))
    require(version == "0.5.0", "only the reviewed 0.5.0 procedure is supported")
    config = Path(".shipper.toml")
    require(not config.exists() and not config.is_symlink(), "unexpected workspace configuration")
    binary["proof"]["source_identity"](sha, tree)
    tag = "v" + version
    workflow = check_refs(sha, tag, tag_oid)
    path = Path(f"RELEASE_NOTES_{tag}.md")
    notes = path.read_bytes()
    require(notes.strip() and not path.is_symlink()
            and run("tracked notes", ["git", "show", f"HEAD:{path}"], env=clean_env()) == notes,
            "missing or changed release notes")
    approved = binary["approval"]()
    chain = checkpoint_list(sha, checkpoints)
    # The approved binary set predates the release tag. Bind the exact
    # annotated object only to the release checkpoints and final report.
    tagged_identity = dict(identity, tag=tag, tag_object=tag_oid)
    evidence, assessments = history(chain, tagged_identity, tag, workflow)
    approved_plan = os.environ.get("APPROVED_PREFLIGHT_PLAN_ID", "")
    require(re.fullmatch("[0-9a-f]{64}", approved_plan)
            and decode(evidence["plan.txt"])["plan_id"] == approved_plan,
            "checkpoint plan differs from the independent approval")
    stage = output / "assets"
    if report_sha256 is None:
        output.mkdir(mode=0o700, exist_ok=False)
        binary["select"](stage, identity, approved)
        with tempfile.TemporaryDirectory(prefix="shipper-finalize-") as scratch:
            plan = verify_completion(evidence, Path(scratch), assessments)
            registry = verify_public(plan, version, Path(scratch))
    else:
        # The independently retained digest binds the original install and
        # completion results to these identical, verified checkpoint bytes.
        binary["verify_stage"](stage, identity, approved)
        plan = decode(evidence["plan.txt"])
        registry = reviewed["public"]
    manifest = decode((stage / binary["MANIFEST"]).read_bytes())
    ref = workflow["ref"]
    definition = ref if ref == sha else "refs/tags/" + ref
    require(manifest["dispatch"]["workflow_ref"] == f'{REPO}/{binary["WORKFLOW"]}@{definition}',
            "binary workflow ref differs from the approved definition")
    body = notes.decode().replace("\r\n", "\n")
    release = release_status(tag, sha, body, manifest["assets"], evidence)
    # Fail closed on drift during the install and public downloads.
    require(public_checksums(plan, version) == registry["crates"], "public versions changed")
    binary["proof"]["source_identity"](sha, tree)
    require(check_refs(sha, tag, tag_oid) == workflow and path.read_bytes() == notes, "workflow or notes changed")
    for index, item in enumerate(checkpoint_list(sha, checkpoints)):
        check_producer(item, workflow, tag, index == 0)
    dispatch = binary["run_info"](*approved[:2], sha)
    require(dispatch_matches(dispatch["head_branch"], workflow), "wrong binary workflow ref")
    confirm_release(release, tag, body)
    binary["verify_stage"](stage, identity, approved)
    report = dict(schema_version="shipper.finalization.v1", identity=tagged_identity,
                  tag_oid=tag_oid, workflow=workflow, plan_id=plan["plan_id"], checkpoints=checkpoints,
                  binary_approval=os.environ["APPROVED_BINARY_SET"], reviewed_assets=manifest["assets"],
                  notes_sha256=digest(notes), release=release)
    if report_sha256 is None:
        report.update(operation_id=str(uuid.uuid4()), observed_at=datetime.now(timezone.utc).isoformat(), public=registry)
        report_path.write_bytes(encoded(report))
    else:
        require(all(reviewed[k] == v for k, v in report.items()) and digest(report_path.read_bytes()) == report_sha256,
                "approval, report or live release changed")
    return release["operation"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag-oid", required=True, help="annotated tag object recorded at tag push")
    parser.add_argument("--checkpoint", action="append", required=True, help="reviewed run:1:artifact:sha256:digest, oldest first")
    parser.add_argument("--output", required=True, type=Path, help="private evidence directory, fresh unless rechecking")
    parser.add_argument("--recheck", help="independently reviewed SHA-256 of finalization.json")
    parser.add_argument("--operation", choices=("create_draft", "upload_missing", "publish_draft", "complete"))
    args = parser.parse_args()
    try:
        operation = verify(args.checkpoint, args.output, args.tag_oid, args.recheck, args.operation)
        print(operation)
        sys.exit(0 if args.recheck or operation == "complete" else 2)
    except (ValueError, KeyError, IndexError, TypeError, AttributeError, OSError, subprocess.SubprocessError,
            zipfile.BadZipFile, tarfile.TarError):
        sys.exit("Finalization stopped: incomplete evidence or unavailable verifier")
