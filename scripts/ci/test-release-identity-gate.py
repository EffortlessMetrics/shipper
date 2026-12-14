"""Exercise release approval, policy, authentication, preflight and public verification steps offline.

The cases exercise the actual workflow scripts and xtask validators. Git is
real. The GitHub API, CLI reports and Cargo metadata have bounded fixtures.
No command can publish or dispatch a workflow. The metadata includes the
approved package set without dependency edges. Graph verification is separate.
"""

import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import shutil
import subprocess
import sys
import tempfile


PACKAGES = [
    "shipper", "shipper-cargo-failure", "shipper-cli", "shipper-config",
    "shipper-core", "shipper-duration", "shipper-encrypt",
    "shipper-output-sanitizer", "shipper-registry", "shipper-retry",
    "shipper-sparse-index", "shipper-types", "shipper-webhook",
]
TOKEN = "fixture-read-token-not-a-credential"
WORKSPACE_TRANSCRIPT = "workspace dry-run: exit_code=0\n\n--- stdout ---\n\n\n--- stderr ---\n\n"


def workspace_summary(sidecar=".shipper/preflight_workspace_verify.txt", transcript=WORKSPACE_TRANSCRIPT):
    return (f"workspace dry-run: exit_code=0; sidecar={sidecar}; "
            f"sidecar_bytes={len(transcript.encode('utf-8'))}; stderr_tail_summary=[]")


CONSUMERS = {
    "gate": ("release-identity-gate", "Validate approved source identity", "target/policy/release-identity.json"),
    "plan": ("publish-crates-io", "shipper plan", ".shipper/release-identity.json"),
    "resume": ("release-resume", "Inspect recovered state", "target/policy/release-identity.json"),
    "before_publish": ("publish-crates-io", "Recheck live release refs before publish", "target/policy/release-identity.json"),
    "before_resume": ("release-resume", "Recheck live release refs before resume", "target/policy/release-identity.json"),
    "attach": ("create-release", "Recheck live release refs before attachment", "target/policy/release-identity.json"),
}


def gate_step(workflow, consumer):
    job_name, step_name, _ = CONSUMERS[consumer]
    job = re.search(r"(?ms)^  " + re.escape(job_name) + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
    step = job.split("      - name: " + step_name + "\n", 1)[1].split("\n      - ", 1)[0]
    before_run, body = step.split("        run: |\n", 1)
    if consumer in ("plan", "before_publish", "attach"):
        assert "APPROVED_TAG_OBJECT: ${{ needs.release-identity-gate.outputs.approved_tag_object }}" in before_run
    if consumer == "before_resume":
        assert "APPROVED_TAG_OBJECT: ${{ steps.recovery-identity.outputs.tag_object }}" in before_run
        assert "        id: recovery-identity" in job
    if consumer.startswith("before_"):
        operation = consumer.removeprefix("before_")
        assert "CARGO_REGISTRY_TOKEN" not in step and "if:" not in before_run
        assert job.index("uses: rust-lang/crates-io-auth-action") < job.index(step_name)
        assert job.split("      - name: " + step_name + "\n", 1)[1].split("\n      - ", 1)[1].startswith("name: shipper " + operation + "\n")
    if consumer == "attach":
        assert job.index(step_name) < job.index("uses: softprops/action-gh-release")
    elif consumer in ("plan", "resume"):
        assert job.index(step_name) < job.index("uses: rust-lang/crates-io-auth-action")
    script = "\n".join(line[10:] if line.startswith("          ") else line for line in body.splitlines())
    environment = {}
    if "        env:\n" in before_run:
        for line in before_run.split("        env:\n", 1)[1].splitlines():
            match = re.fullmatch(r"          ([A-Z_]+): (.+)", line)
            if match:
                key, value = match.groups()
                if value == "${{ secrets.GITHUB_TOKEN }}":
                    environment[key] = TOKEN
                elif key == "APPROVED_TAG_OBJECT" and consumer == "before_resume":
                    assert value == "${{ steps.recovery-identity.outputs.tag_object }}"
                elif key in ("APPROVAL_RECORD_REF", "APPROVAL_RECORD_SHA", "APPROVED_TAG_OBJECT"):
                    # run_case sets these to the corresponding simulated gate outputs.
                    assert value == "${{ needs.release-identity-gate.outputs." + key.lower() + " }}"
                else:
                    raise AssertionError(f"unrecognized gate environment input: {key}")
    for output in ["approved_sha", "approved_tree", "approved_version", "approval_record_ref", "approval_record_sha", "approved_registry", "approved_auth_posture", "approved_preflight_authority"]:
        script = script.replace("${{ needs.release-identity-gate.outputs." + output + " }}", "$" + output.upper())
    assert "${{" not in script, "unrecognized workflow expression in exercised step"
    return script, environment


def write_executable(path, text):
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


def checked(command, cwd, env):
    return subprocess.check_output(command, cwd=cwd, env=env, text=True, timeout=10).strip()


def test_protected_handoff(workflow):
    job = workflow.split("  release-identity-gate:\n", 1)[1].split("\n  build-binaries:", 1)[0]
    env, steps = job.split("    steps:\n", 1)
    # The release prefix is present only on the three source variables.
    fields = dict(APPROVED_SHA="a" * 40, APPROVED_TREE="b" * 40, APPROVED_VERSION="0.5.0",
                  APPROVAL_RECORD_REF="fixture#477", APPROVAL_RECORD_SHA="record-id",
                  APPROVED_REGISTRY="crates-io", APPROVED_AUTH_POSTURE="trusted_publishing")
    source_names = {"APPROVED_SHA": "APPROVED_RELEASE_SHA",
                    "APPROVED_TREE": "APPROVED_RELEASE_TREE",
                    "APPROVED_VERSION": "APPROVED_RELEASE_VERSION"}
    assert "    environment: release\n" in env
    expected_env = {key: "${{ vars.SHIPPER_" + source_names.get(key, key) + " }}" for key in fields}
    expected_env["APPROVED_PREFLIGHT_PLAN_ID"] = "${{ vars.SHIPPER_APPROVED_PREFLIGHT_PLAN_ID }}"
    expected_env["APPROVED_PREFLIGHT_AUTHORITY"] = "${{ vars.SHIPPER_APPROVED_PREFLIGHT_AUTHORITY || 'require_proven' }}"
    assert dict(re.findall(r"^      ([A-Z_]+): (.+)$", env, re.M)) == expected_env
    bind, checkout = steps.split("      - uses: actions/checkout@", 1)
    assert bind.startswith("      - name: Bind workflow and request to protected approval\n")
    assert "          ref: ${{ env.APPROVED_SHA }}\n" in checkout.split("\n      - ", 1)[0]
    assert checkout.split("\n      - ", 3)[1].startswith("&source_python")
    assert checkout.split("\n      - ", 3)[2].startswith("name: Check source before running the validator")
    for consumer in ("release-proof-gate", "publish-crates-io", "release-rehearse", "release-resume", "create-release"):
        block = re.search(r"(?ms)^  " + consumer + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
        steps = block.split("      - uses: actions/checkout@", 1)[1].split("\n      - ")
        assert "persist-credentials: false" in steps[0] and steps[1].strip() == "*source_python"
        if consumer == "release-proof-gate":
            assert steps[2].startswith("&verify_worker_checkout") and "run: *check_release_source" in steps[2]
            assert "APPROVED_SHA: ${{ needs.release-identity-gate.outputs.approved_sha }}" in steps[2]
            assert "APPROVED_TREE: ${{ needs.release-identity-gate.outputs.approved_tree }}" in steps[2]
        else:
            assert steps[2].strip() == "*verify_worker_checkout"
    requested = {"REQUESTED_" + name.removeprefix("APPROVED_").removeprefix("APPROVAL_"): name
                 for name in fields}
    requested["REQUESTED_REF"] = "APPROVED_SHA"
    bindings, script = bind.split("        run: |\n", 1)
    assert dict(re.findall(r"^          ([A-Z_]+): (.+)$", bindings, re.M)) == {
        key: "${{ inputs." + ("ref" if key == "REQUESTED_REF" else name.lower()) + " }}"
        for key, name in requested.items()
    }
    assert "${{" not in script
    protected = dict(fields, APPROVED_PREFLIGHT_PLAN_ID="a" * 64, APPROVED_PREFLIGHT_AUTHORITY="require_proven", GITHUB_SHA=fields["APPROVED_SHA"], GITHUB_WORKFLOW_SHA=fields["APPROVED_SHA"])
    matches = {key: protected[name] for key, name in requested.items()}

    def check(values, success):
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script],
                                env=values, text=True, capture_output=True, timeout=5)
        assert (result.returncode == 0) == success, (values, result)
        assert "fixture-sensitive" not in result.stdout + result.stderr

    check({**protected, **matches}, True)
    check({**protected, **matches, "APPROVED_PREFLIGHT_AUTHORITY": "public_owners_unverified"}, True)
    for invalid in ("", "a" * 63, "z" * 64, "b" * 64 + "\n"):
        check({**protected, **matches, "APPROVED_PREFLIGHT_PLAN_ID": invalid}, False)
    for policy in ("", "unknown", "public_owners_unverified\nextra"):
        check({**protected, **matches, "APPROVED_PREFLIGHT_AUTHORITY": policy}, False)
    check({**protected, **dict.fromkeys(requested, "")}, True)
    for key in fields:
        check({**protected, **matches, key: ""}, False)
    for key in requested:
        check({**protected, **matches, key: "fixture-sensitive"}, False)
    for key in ["GITHUB_SHA", "GITHUB_WORKFLOW_SHA"]:
        check({**protected, **matches, key: "c" * 40}, False)
    for bad in [" \t", "fixture-sensitive\nextra=value", "fixture-sensitive\rline"]:
        check({**protected, **matches, "REQUESTED_RECORD_REF": bad, "APPROVAL_RECORD_REF": bad}, False)

    # The record reference and ID are opaque data. No later shell may
    # interpolate them into script source, including on the resume path.
    for consumer in ("publish-crates-io", "release-rehearse", "release-resume"):
        block = re.search(r"(?ms)^  " + consumer + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
        assert "      APPROVED_PREFLIGHT_PLAN_ID: ${{ needs.release-identity-gate.outputs.approved_preflight_plan_id }}" in block
        for name in ("approval_record_ref", "approval_record_sha"):
            expression = "${{ needs.release-identity-gate.outputs." + name + " }}"
            assert block.count(expression) == 1
            assert "          " + name.upper() + ": " + expression + "\n" in block
            assert '--' + name.replace('_', '-') + ' "$' + name.upper() + '"' in block
    print("Passed protected handoff, conflicting requests, missing values, source drift and record checks.")


def run_case(workflow, xtask, *, consumer="gate", event="push", response="valid", strip_binding=False, drift=None, validator_only=False, tag_kind="annotated"):
    script, step_environment = gate_step(workflow, consumer)
    if strip_binding:
        step_environment.pop("GH_TOKEN", None)
    with tempfile.TemporaryDirectory(prefix="shipper-release-gate-") as temp:
        root = Path(temp)
        shims = root / "bin"
        shims.mkdir()
        home = root / "home"
        home.mkdir()
        gh_config = root / "gh-empty"
        gh_config.mkdir()
        # Do not inherit Git overrides or ambient CLI credentials.
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("GIT_", "GH_", "GITHUB_"))}
        env.update({
            "HOME": str(home), "GH_CONFIG_DIR": str(gh_config),
            "GIT_AUTHOR_NAME": "Release fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
            "GIT_COMMITTER_NAME": "Release fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
            "GIT_AUTHOR_DATE": "2026-10-28T12:00:00Z", "GIT_COMMITTER_DATE": "2026-10-28T12:00:00Z",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
        })
        git = shutil.which("git")
        if not git:
            raise AssertionError("git is required for the source identity fixture")
        checked([git, "init", "-q"], root, env)
        checked([git, "config", "commit.gpgsign", "false"], root, env)
        checked([git, "config", "tag.gpgsign", "false"], root, env)
        checked([git, "config", "advice.nestedTag", "false"], root, env)
        (root / "CHANGELOG.md").write_text("## [0.5.0] - 2026-10-28\n", encoding="utf-8")
        (root / "RELEASE_NOTES_v0.5.0.md").write_text("Fixture release notes\n", encoding="utf-8")
        helper = root / "scripts/release/verify_binary.py"
        helper.parent.mkdir(parents=True)
        shutil.copyfile(Path(__file__).resolve().parents[1] / "release/verify_binary.py", helper)
        shutil.copyfile(Path(__file__).resolve().parents[1] / "release/live_refs.sh", helper.with_name("live_refs.sh"))
        (root / "Cargo.lock").write_text("version = 4\n", encoding="utf-8")
        checked([git, "add", "CHANGELOG.md", "RELEASE_NOTES_v0.5.0.md", "Cargo.lock", "scripts"], root, env)
        checked([git, "commit", "-qm", "fixture source"], root, env)
        if tag_kind == "lightweight":
            checked([git, "tag", "v0.5.0"], root, env)
        elif tag_kind in ("alias", "nested"):
            checked([git, "tag", "-a", "other", "-m", "wrong tag"], root, env)
            if tag_kind == "alias":
                checked([git, "tag", "v0.5.0", "refs/tags/other"], root, env)
            else:
                checked([git, "tag", "-a", "v0.5.0", "-m", "nested tag", "refs/tags/other"], root, env)
        else:
            assert tag_kind == "annotated"
            checked([git, "tag", "-a", "v0.5.0", "-m", "fixture tag"], root, env)
        tag_object = checked([git, "rev-parse", "refs/tags/v0.5.0"], root, env)
        sha = checked([git, "rev-parse", "HEAD"], root, env)
        tree = checked([git, "rev-parse", "HEAD^{tree}"], root, env)
        metadata = {"packages": [{"name": name, "version": "0.5.0", "dependencies": [], "publish": None} for name in PACKAGES]}
        (root / "metadata.json").write_text(json.dumps(metadata), encoding="utf-8")
        write_executable(shims / "gh", "#!" + sys.executable + "\n" + '''
import json, os, pathlib, sys
root = pathlib.Path(os.environ["FIXTURE_ROOT"])
with (root / "gh-calls.jsonl").open("a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\\n")
tag = sys.argv[2].endswith("/tags/v0.5.0")
ref = "tags/v0.5.0" if tag else "heads/main"
assert sys.argv[1:] == ["api", "repos/EffortlessMetrics/shipper/git/ref/" + ref, "--jq", ".object.sha"]
if os.environ.get("GH_TOKEN") != "fixture-read-token-not-a-credential":
    print("fixture gh: missing explicit read token", file=sys.stderr)
    sys.exit(4)
response = os.environ["FIXTURE_RESPONSE"]
if tag != response.startswith("tag_"):
    response = "valid"
elif tag:
    response = response[4:]
if response == "auth_failure":
    print("fixture gh: HTTP 401", file=sys.stderr)
    sys.exit(1)
if response == "api_missing":
    print("fixture gh: HTTP 404", file=sys.stderr)
    sys.exit(1)
observed = os.environ["FIXTURE_TAG_OBJECT" if tag else "APPROVED_SHA"]
print({"valid": observed, "empty": "", "null": "null", "malformed": "not-a-sha", "drift": "d" * 40}[response])
''')
        write_executable(shims / "cargo", "#!" + sys.executable + "\n" + '''
import json, os, pathlib, sys
root = pathlib.Path(os.environ["FIXTURE_ROOT"])
with (root / "cargo-calls.jsonl").open("a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\\n")
assert "GH_TOKEN" not in os.environ
if sys.argv[1:] == ["metadata", "--format-version", "1", "--no-deps"]:
    print((root / "metadata.json").read_text())
elif sys.argv[1:3] == ["xtask", "release-identity"]:
    os.execv(os.environ["FIXTURE_XTASK"], [os.environ["FIXTURE_XTASK"]] + sys.argv[2:])
else:
    raise SystemExit("unexpected cargo command; publication is prohibited")
''')
        write_executable(shims / "shipper", "#!" + sys.executable + "\n" + '''
import json, os, pathlib, sys
root = pathlib.Path(os.environ["FIXTURE_ROOT"])
with (root / "shipper-calls.jsonl").open("a") as stream:
    stream.write(json.dumps(sys.argv[1:]) + "\\n")
assert sys.argv[1:] == ["plan", "--registry", "crates-io", "--state-dir", ".shipper", "--format", "json"]
assert (root / ".shipper/release-identity.json").is_file()
print('{"fixture_plan": true}')
''')
        env.update({
            "PATH": str(shims) + os.pathsep + os.environ["PATH"],
            "FIXTURE_ROOT": str(root), "FIXTURE_XTASK": str(xtask),
            "FIXTURE_RESPONSE": response, "GITHUB_EVENT_NAME": event,
            "GITHUB_REPOSITORY": "EffortlessMetrics/shipper", "GITHUB_REF_NAME": "v0.5.0",
            "GITHUB_ACTIONS": "true", "GITHUB_OUTPUT": str(root / "outputs"),
            "APPROVED_SHA": sha, "APPROVED_TREE": tree, "APPROVED_VERSION": "0.5.0",
            "APPROVAL_RECORD_REF": "fixture#477", "APPROVAL_RECORD_SHA": "fixture-record",
            "APPROVED_REGISTRY": "crates-io", "APPROVED_AUTH_POSTURE": "trusted_publishing",
            "APPROVED_PREFLIGHT_PLAN_ID": "a" * 64,
            "APPROVED_PREFLIGHT_AUTHORITY": "require_proven",
        })
        env.update(step_environment)
        env.update(FIXTURE_TAG_OBJECT=tag_object, APPROVED_TAG_OBJECT=tag_object)
        if drift in ("changed_annotation", "changed_oid", "changed_date_ref"):
            assert validator_only and consumer == "gate"
            # Two objects on the same commit and date. Simulate the name
            # changing between the live read, local lookup and annotation.
            checked([git, "tag", "-a", "other", "-m", "different tag"], root, env)
            other_oid = checked([git, "rev-parse", "refs/tags/other"], root, env)
            if drift != "changed_date_ref":
                env["FIXTURE_TAG_OBJECT"] = other_oid
            if drift != "changed_oid":
                env.update(SHIM_GIT=git, OTHER_OID=other_oid, TAG_DRIFT=drift)
                write_executable(shims / "git", "#!" + sys.executable + "\n" + """
import os, sys
cmd = sys.argv[1:]
if os.environ["TAG_DRIFT"] == "changed_annotation" and cmd[-2:] == ["--verify", "refs/tags/v0.5.0"]:
    print(os.environ["OTHER_OID"])
elif "for-each-ref" in cmd:
    # Match the first lookup for the annotation-only case. Reading the
    # annotation by name would now let every other check succeed.
    cmd[-1] = "refs/tags/other"
    os.execv(os.environ["SHIM_GIT"], ["git", *cmd])
else:
    os.execv(os.environ["SHIM_GIT"], ["git", *cmd])
""")
        if consumer == "before_resume":
            env.update(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_NAME="main")
        if consumer == "resume":
            env.update(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_NAME="main")
            retained = {
                "schema_version": "shipper.release_identity.v1", "approved_version": "0.5.0",
                "approved_sha": sha, "approved_tree": tree, "tag": "v0.5.0", "tag_object": tag_object,
                "registry": "crates-io", "auth_posture": "trusted_publishing",
                "approval_record_ref": "fixture#477", "approval_record_sha": "fixture-record",
            }
            if drift != "missing_policy":
                retained["preflight_authority_policy"] = (
                    "public_owners_unverified" if drift == "changed_policy" else env["APPROVED_PREFLIGHT_AUTHORITY"])
            if drift == "retagged":
                retained["tag_object"] = "c" * 40
            if drift == "missing_object":
                del retained["tag_object"]
            if drift == "wrong_tag":
                retained["tag"] = "v0.4.0"
            (root / ".shipper").mkdir()
            (root / ".shipper/release-identity.json").write_text(json.dumps(retained))
        elif drift == "retagged":
            env["APPROVED_TAG_OBJECT"] = "c" * 40
        elif drift == "missing_object":
            env["APPROVED_TAG_OBJECT"] = ""
        elif drift == "wrong_tag":
            env["GITHUB_REF_NAME"] = "v0.4.0"
        if drift in ("APPROVED_SHA", "APPROVED_TREE"):
            env[drift] = "c" * 40
        elif drift == "foreign":
            # Even if all Git queries would report the expected identity,
            # the release files and Cargo metadata are read from cwd.
            other = root / "approved"
            checked([git, "clone", "-q", "--local", str(root), str(other)], root, env)
            checked([git, "commit", "--allow-empty", "-qm", "different checkout"], root, env)
            env.update(GIT_DIR=str(other / ".git"), GIT_WORK_TREE=str(other), GIT_INDEX_FILE=str(other / ".git/index"))
        elif drift in ("config", "symlink"):
            config = root / ".shipper.toml"
            if drift == "config":
                config.write_text("[registry]\n")
            else:
                config.symlink_to(root / "missing")
        elif drift in ("staged", "unstaged", "hidden", "assumed"):
            lock = root / "Cargo.lock"
            if drift in ("hidden", "assumed"):
                flag = "--skip-worktree" if drift == "hidden" else "--assume-unchanged"
                checked([git, "update-index", flag, "Cargo.lock"], root, env)
            lock.write_text("version = 3\n", encoding="utf-8")
            if drift == "staged":
                checked([git, "add", "Cargo.lock"], root, env)
                lock.write_text("version = 4\n", encoding="utf-8")
        if validator_only:
            # Supply the fixture's observed inputs directly so a refusal in the
            # shell cannot hide a missing check in the standalone Rust validator.
            invocation = 'check_live_refs "$APPROVED_VERSION" "$APPROVED_SHA"'
            assert consumer == "gate" and invocation in script
            script = script.replace(invocation, 'tag=v0.5.0; tag_object="$FIXTURE_TAG_OBJECT"; tag_date=2026-10-28; main_sha="$APPROVED_SHA"')
        else:
            source = workflow.split("      - name: Check source before running the validator\n", 1)[1]
            source = source.split("        run: &check_release_source |\n", 1)[1].split("\n      - ", 1)[0]
            assert "${{" not in source
            script = "(\n" + source + "\n)\n" + script
        result = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script], cwd=root, env=env, text=True, capture_output=True, timeout=10)
        identity_path = root / CONSUMERS[consumer][2]
        identity = json.loads(identity_path.read_text()) if identity_path.exists() else None
        outputs = (root / "outputs").read_text() if (root / "outputs").exists() else ""
        calls = {}
        for name in ["gh", "cargo", "shipper"]:
            path = root / (name + "-calls.jsonl")
            calls[name] = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return result, identity, outputs, calls, sha


def test(workflow, xtask):
    test_protected_handoff(workflow)
    assert "approved_tag_object: ${{ steps.identity.outputs.approved_tag_object }}" in workflow
    for tag_kind in ("annotated", "lightweight", "alias", "nested"):
        result, identity, outputs, calls, _ = run_case(workflow, xtask, validator_only=True, tag_kind=tag_kind)
        assert not calls["gh"] and not calls["shipper"]
        if tag_kind == "annotated":
            assert result.returncode == 0 and identity and outputs, result.stderr
        else:
            assert result.returncode != 0 and "annotated release tag" in result.stderr, result.stderr
            assert not identity and not outputs and len(calls["cargo"]) == 1
    for drift in ("changed_annotation", "changed_oid", "changed_date_ref"):
        result, identity, outputs, calls, _ = run_case(workflow, xtask, drift=drift, validator_only=True)
        assert result.returncode != 0 and not identity and not outputs, (drift, result.stderr)
        assert len(calls["cargo"]) == 1 and not calls["gh"] and not calls["shipper"]
    for drift in ("foreign", "unstaged", "staged", "hidden", "assumed"):
        result, identity, outputs, calls, _ = run_case(workflow, xtask, drift=drift, validator_only=True)
        assert result.returncode != 0 and not identity and not outputs and not calls["shipper"]
        assert calls["cargo"][0][:2] == ["xtask", "release-identity"]
        assert len(calls["cargo"]) == 1, "the validator must refuse before reading package metadata"
    for drift in ("APPROVED_SHA", "APPROVED_TREE", "foreign", "staged", "unstaged", "hidden", "assumed", "config", "symlink"):
        result, identity, outputs, calls, _ = run_case(workflow, xtask, drift=drift)
        assert result.returncode != 0 and not identity and not outputs and not any(calls.values())
    for drift in ("missing_policy", "changed_policy"):
        result, identity, outputs, calls, _ = run_case(workflow, xtask, consumer="resume", drift=drift)
        assert result.returncode != 0 and not identity and not outputs and not calls["shipper"], drift
    for consumer in CONSUMERS:
        for tag_kind in ("annotated", "lightweight", "alias", "nested"):
            result, identity, outputs, calls, sha = run_case(workflow, xtask, consumer=consumer, tag_kind=tag_kind)
            if tag_kind != "annotated":
                assert result.returncode != 0 and "annotated release tag" in result.stderr, (consumer, tag_kind, result.stderr)
                assert not identity and not outputs and not calls["shipper"] and not calls["cargo"]
                continue
            assert result.returncode == 0, (consumer, result.stderr)
            assert len(calls["gh"]) == 2
            assert len(calls["shipper"]) == (1 if consumer == "plan" else 0)
            if consumer == "attach" or consumer.startswith("before_"):
                assert not calls["cargo"] and not outputs and not identity
                continue
            assert identity["approved_sha"] == sha and identity["tag"] == "v0.5.0"
            if consumer == "gate":
                assert "approved_preflight_plan_id=" + "a" * 64 + "\n" in outputs
            assert identity["tag_object"] != sha
            assert (f"approved_sha={sha}\n" in outputs) == (consumer == "gate")
            assert (f'approved_tag_object={identity["tag_object"]}\n' in outputs) == (consumer == "gate")
            if consumer == "resume":
                assert outputs == f'tag_object={identity["tag_object"]}\n'
            assert "--main-sha" in calls["cargo"][0] and "--tag-date" in calls["cargo"][0]
            args = calls["cargo"][0]
            assert args[args.index("--tag-object") + 1] == identity["tag_object"]
        for drift in ("wrong_tag", "retagged", "missing_object"):
            if consumer == "gate" and drift != "wrong_tag":
                continue
            if consumer == "before_resume" and drift == "wrong_tag":
                continue  # Dispatch runs on main. The retained tag was validated by the prior step.
            result, identity, outputs, calls, _ = run_case(workflow, xtask, consumer=consumer, drift=drift)
            assert result.returncode != 0 and not identity and not outputs and not calls["shipper"], (consumer, drift)
        for response, needle in [
            ("auth_failure", "HTTP 401"), ("api_missing", "HTTP 404"),
            ("empty", "40-character hexadecimal SHA"), ("null", "40-character hexadecimal SHA"),
            ("malformed", "40-character hexadecimal SHA"), ("drift", "release-authority main mismatch"),
            ("tag_auth_failure", "HTTP 401"), ("tag_api_missing", "HTTP 404"),
            ("tag_empty", "Live tag differs"), ("tag_null", "Live tag differs"),
            ("tag_malformed", "Live tag differs"), ("tag_drift", "Live tag differs"),
        ]:
            result, identity, outputs, calls, _ = run_case(workflow, xtask, consumer=consumer, response=response)
            assert result.returncode != 0 and needle in result.stderr, (consumer, response, result.stderr)
            assert identity is None and not outputs and not calls["shipper"], (consumer, response)
            assert len(calls["gh"]) == (1 if response in ("auth_failure", "api_missing") else 2)
        result, identity, outputs, calls, _ = run_case(workflow, xtask, consumer=consumer, strip_binding=True)
        assert result.returncode != 0 and "missing explicit read token" in result.stderr
        assert identity is None and not outputs and not calls["cargo"] and not calls["shipper"]
    result, identity, outputs, calls, _ = run_case(workflow, xtask, event="workflow_dispatch", strip_binding=True)
    assert result.returncode == 0 and identity["tag"] is None, result.stderr
    assert not calls["gh"] and "--main-sha" not in calls["cargo"][0]
    print("Passed checkout, tag-object, resume, attachment and non-tag controls, including standalone validator refusals.")


def test_auth_evidence(workflow):
    jobs = ("publish-crates-io", "release-rehearse", "release-resume")
    expressions = {
        "SHIPPER_RELEASE_AUTH_ACTION_OUTCOME": "${{ steps.auth.outcome }}",
        "SHIPPER_RELEASE_AUTH_TOKEN_MINTED": "${{ steps.auth.outputs.token != '' }}",
        "SHIPPER_RELEASE_AUTH_FALLBACK_CONFIGURED": "${{ secrets.CARGO_REGISTRY_TOKEN != '' }}",
        "SHIPPER_RELEASE_AUTH_RUN_ID": "${{ github.run_id }}",
        "SHIPPER_RELEASE_AUTH_RUN_ATTEMPT": "${{ github.run_attempt }}",
        "SHIPPER_RELEASE_AUTH_EVENT_COMMIT": "${{ github.sha }}",
        "APPROVED_SHA": "${{ needs.release-identity-gate.outputs.approved_sha }}",
        "APPROVED_TREE": "${{ needs.release-identity-gate.outputs.approved_tree }}",
    }
    sentinel = "dummy-sensitive-fixture-value-never-emitted"
    count = 0
    with tempfile.TemporaryDirectory(prefix="shipper-release-auth-") as temp:
        root = Path(temp)
        env = {"PATH": os.environ["PATH"], "HOME": temp, "GIT_CONFIG_NOSYSTEM": "1",
               "GIT_CONFIG_GLOBAL": os.devnull, "LC_ALL": "C"}
        checked(["git", "init", "--quiet"], root, env)
        for version in ("event", "approved"):
            (root / "version").write_text(version)
            checked(["git", "add", "version"], root, env)
            checked(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "commit", "-qm", version], root, env)
        event = checked(["git", "rev-parse", "HEAD^"], root, env)
        sha = checked(["git", "rev-parse", "HEAD"], root, env)
        tree = checked(["git", "rev-parse", "HEAD^{tree}"], root, env)
        event_tree = checked(["git", "rev-parse", "HEAD^^{tree}"], root, env)
        checked(["git", "checkout", "--quiet", "--detach", sha], root, env)
        assert event != sha and event_tree != tree

        def run(script, cwd, inputs):
            state = cwd / ".shipper"
            state.mkdir(exist_ok=True)
            (state / "state.json").write_text("unrelated-state")
            evidence = state / "auth-evidence.json"
            evidence.write_text('{"run_id":"predecessor"}')
            result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script], cwd=cwd,
                                    env={**env, "CARGO_REGISTRY_TOKEN": sentinel, **inputs},
                                    text=True, capture_output=True, timeout=10)
            assert sentinel not in result.stdout + result.stderr
            assert (state / "state.json").read_text() == "unrelated-state"
            assert {path.name for path in state.iterdir()} <= {"state.json", "auth-evidence.json"}
            text = evidence.read_text() if evidence.exists() else None
            assert text is None or sentinel not in text
            return result, json.loads(text) if text is not None else None

        for name in jobs:
            job = re.search(r"(?ms)^  " + re.escape(name) + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
            mint = job.index("      - name: Mint crates.io token (Trusted Publishing)")
            emitter = job.index("      - name: Record release auth evidence")
            assert job.index("cargo xtask release-identity") < mint < emitter, name
            step = job[emitter:].split("\n      - ", 1)[0]
            before, body = step.split("        run: |\n", 1)
            assert re.findall(r"^        if: (.+)$", before, re.M) == [
                "always() && (steps.auth.outcome == 'success' || steps.auth.outcome == 'failure')"
            ], name
            assert dict(re.findall(r"^          ([A-Z_]+): (.+)$", before, re.M)) == expressions, name
            if name == "release-resume":
                assert "steps.auth-evidence.outcome != 'success' && '!.shipper/auth-evidence.json'" in job
            script = "\n".join(line[10:] for line in body.splitlines() if line.startswith("          "))
            common = {"APPROVED_SHA": sha, "APPROVED_TREE": tree,
                      "SHIPPER_RELEASE_AUTH_EVENT_COMMIT": event,
                      "SHIPPER_RELEASE_AUTH_RUN_ID": "99", "SHIPPER_RELEASE_AUTH_RUN_ATTEMPT": "2"}
            for selected, outcome, minted, fallback in [
                ("trusted_publishing", "success", "true", "true"),
                ("fallback_secret", "failure", "false", "true"),
                ("missing", "failure", "false", "false"),
            ]:
                inputs = {**common, "SHIPPER_RELEASE_AUTH_ACTION_OUTCOME": outcome,
                          "SHIPPER_RELEASE_AUTH_TOKEN_MINTED": minted,
                          "SHIPPER_RELEASE_AUTH_FALLBACK_CONFIGURED": fallback}
                result, receipt = run(script, root, inputs)
                assert result.returncode == 0, (name, selected, result.stderr)
                assert (receipt["job"], receipt["commit"], receipt["tree"], receipt["workflow_event_commit"],
                        receipt["run_id"], receipt["run_attempt"], receipt["selected_token_source"]) == (
                            name, sha, tree, event, "99", "2", selected)
                assert receipt["schema_version"] == "shipper.release_auth_evidence.v1"
                assert receipt["auth_action"]["outcome"] == outcome
                assert receipt["auth_action"]["token_minted"] == (minted == "true")
                assert receipt["fallback"] == {"configured": fallback == "true", "used": selected == "fallback_secret"}
                count += 1
            for field, wrong in [("APPROVED_SHA", event), ("APPROVED_TREE", event_tree)]:
                for value in (None, wrong):
                    inputs = dict(common, SHIPPER_RELEASE_AUTH_ACTION_OUTCOME="failure")
                    if value is None:
                        del inputs[field]
                    else:
                        inputs[field] = value
                    result, receipt = run(script, root, inputs)
                    assert result.returncode != 0 and "does not match approval" in result.stdout, (name, field, value)
                    assert receipt is None, (name, field, value)
                    count += 1

        # Exercise a missing actual HEAD outside the detached checkout.
        with tempfile.TemporaryDirectory(prefix="shipper-release-auth-no-git-") as empty:
            result, receipt = run(script, Path(empty), common)
            assert result.returncode != 0 and receipt is None
            count += 1
    print(f"Passed {count} actual auth-emitter cases for checkout attribution, fallback and stale receipts.")


def test_retained_preflight(workflow, xtask, state, bash):
    """Exercise the real resume guard on the validated publish fixture, before any auth."""
    job = workflow.split("  release-resume:\n", 1)[1]
    title = "      - name: Verify retained plan and preflight before resume\n"
    assert job.index("--artifact .shipper/release-identity.json") < job.index(title)
    assert job.index(title) < job.index("uses: rust-lang/crates-io-auth-action")
    step = job.split(title, 1)[1].split("\n      - ", 1)[0]
    before, body = step.split("        run: |\n", 1)
    assert before.strip() == "shell: bash" and "CARGO_REGISTRY_TOKEN" not in body
    shims = r'''
shipper() {
    [[ "$*" == "plan --registry crates-io --state-dir $RUNNER_TEMP/shipper-current --format json" ]] || exit 81
    printf '%s' "$CURRENT"
}
cargo() {
    [[ "$*" == "xtask verify-release-preflight --current-plan $RUNNER_TEMP/shipper-current.json" ]] || exit 82
    "$XTASK" "${@:2}"
}
'''
    command = shims + "\n".join(line[10:] for line in body.splitlines() if line.startswith("          "))
    for case in ("match", "unapproved", "missing", "failed", "workspace", "order", "edge", "config", "trailing"):
        with tempfile.TemporaryDirectory(prefix="shipper-resume-") as temp:
            root = Path(temp) / ".shipper"
            # Copy only the checkpoint data. The test PATH may contain host tool symlinks.
            root.mkdir()
            for name in ("release-identity.json", "plan.txt", "preflight.json", "preflight_workspace_verify.txt"):
                if case != "missing" or name != "preflight.json":
                    (root / name).write_bytes((state / name).read_bytes())
            current = json.loads((root / "plan.txt").read_text())
            current["packages"][0]["manifest_path"] = "/fresh/checkout/Cargo.toml"
            if case == "failed":
                (root / "preflight.json").write_text("{}")
            elif case == "workspace":
                (root / "preflight_workspace_verify.txt").write_text("exit_code=1")
            elif case == "order":
                current["packages"].reverse()
            elif case == "edge":
                current["packages"][-1]["dependencies"] = [current["packages"][0]["name"]]
            elif case == "config":
                (Path(temp) / ".shipper.toml").symlink_to("absent")
            env = dict(PATH=temp, RUNNER_TEMP=temp, XTASK=str(xtask),
                       APPROVED_PREFLIGHT_PLAN_ID="0" * 64 if case == "unapproved" else current["plan_id"],
                       CURRENT=json.dumps(current) + ("{}" if case == "trailing" else ""))
            original = {p.name: p.read_bytes() for p in root.iterdir()}
            result = subprocess.run([bash, "--noprofile", "--norc", "-c", command], env=env,
                                    cwd=temp, text=True, capture_output=True, timeout=10)
            assert result.returncode not in (81, 82, 127), (case, result)
            assert (result.returncode == 0) == (case == "match"), (case, result)
            assert {p.name: p.read_bytes() for p in root.iterdir()} == original
    print("Passed nine recovered preflight and approved-checkout controls.")


def test_fresh_recovery(workflow, xtask, state, bash):
    job = workflow.split("  release-resume:\n", 1)[1]

    def body(name):
        step = job.split("      - name: " + name + "\n", 1)[1].split("\n      - ", 1)[0]
        return step.split("        run: |\n", 1)[1]

    snapshot = body("Snapshot recovery inputs")
    assess = body("Assess recovery against the approved checkpoint")
    resume = body("shipper resume")
    assert job.index(snapshot) < job.index("Mint crates.io token") < job.index(assess) < job.index(resume)
    assert resume.index("recovery.py check") < resume.index("invoked=true")
    shims = r'''
python() { "$PYTHON" "$@"; }
cargo() {
    [[ "$1 $2" == "xtask verify-release-preflight" && -z "${CARGO_REGISTRY_TOKEN+x}" ]] || exit 83
    "$XTASK" "${@:2}"
}
shipper() {
    case "$1" in
        status) [[ "$*" == "status --durable --registry crates-io --state-dir .shipper --format json" ]] || exit 83
                printf '%s' "$STATUS" ;;
        preflight)
            [[ "$*" == "preflight --registry crates-io --state-dir $fresh --policy safe --strict-ownership --verify-mode workspace --preflight-only --format json" ]] || exit 83
            printf '%s' "$TRANSCRIPT" > "$fresh/preflight_workspace_verify.txt"
            printf '%s' "$AUDIT" > "$fresh/preflight-only-test.events.jsonl"
            printf '%s' "$REPORT" ;;
        resume) printf 'resume\n' >> "$LEDGER" ;;
        *) exit 83 ;;
    esac
}
'''
    positive = ("partial", "controlled", "uploaded", "visible_upload", "acknowledged_failure")
    cases = (*positive, "unknown", "unsafe", "success", "wrong_plan", "wrong_state", "missing_package",
             "lost_completed", "visible_pending", "permanent", "ambiguous", "no_remaining",
             "truncated", "failed", "skipped", "missing_audit", "wrong_global", "no_stamp", "wrong_registry", "duplicate",
             "changed_state", "changed_auth", "changed_assessment", "stale_predecessor")
    for case in cases:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            dst = root / ".shipper"
            dst.mkdir()
            (root / "scripts").symlink_to(Path(__file__).resolve().parents[1])
            for name in ("plan.txt", "release-identity.json", "preflight.json", "preflight_workspace_verify.txt"):
                shutil.copyfile(state / name, dst / name)
            plan = json.loads((dst / "plan.txt").read_bytes())
            (root / "shipper-current.json").write_text(json.dumps(plan))
            report = json.loads((dst / "preflight.json").read_bytes())
            first, second = report["packages"][:2]
            first["already_published"] = case != "lost_completed"
            second["already_published"] = case in ("visible_pending", "visible_upload")
            if case == "failed":
                report["finishability"] = report["outcome"]["status"] = "failed"
            if case == "skipped":
                second["dry_run_status"] = "skipped"
            items = {p["name"] + "@0.5.0": dict(name=p["name"], version=p["version"], state=dict(state="pending"))
                     for p in plan["packages"]}
            completed, pending = list(items.values())[:2]
            completed["state"]["state"] = "published"
            if case in ("uploaded", "visible_upload"):
                pending["state"]["state"] = "uploaded"
            if case in ("permanent", "acknowledged_failure", "controlled"):
                pending["state"] = {"state": "failed", "class": {
                    "permanent": "permanent", "controlled": "retryable", "acknowledged_failure": "ambiguous"}[case]}
            if case == "ambiguous":
                pending["state"]["state"] = "ambiguous"
            if case == "no_remaining":
                for item, package in zip(items.values(), report["packages"], strict=True):
                    item["state"]["state"] = "published"
                    package["already_published"] = True
            if case == "missing_package":
                items.popitem()
            (dst / "state.json").write_text(json.dumps(dict(plan_id="wrong" if case == "wrong_state" else plan["plan_id"], packages=items)))
            (dst / "events.jsonl").write_text("{}\n")
            (dst / "auth-evidence.json").write_text("{}")
            outcome = dict(status="interrupted", plan_id=plan["plan_id"], publication_performed=False,
                           next_action=dict(kind="resume"), safe_to_resume=dict(value=case != "unsafe"))
            if case == "unknown":
                outcome["status"] = "unknown"
            if case in ("success", "controlled"):
                outcome.update(status="terminal", execution_result="success" if case == "success" else "partial_failure")
            if case == "wrong_plan":
                outcome["plan_id"] = "wrong"
            policy = dict(posture="public_default", allow_private=False, allow_loopback=False,
                          credential_authority="https://crates.io:443", index_authority="https://index.crates.io:443")
            if case == "wrong_registry":
                policy["credential_authority"] = "https://example.invalid"
            events = [dict(type="preflight_started"), dict(type="registry_policy_applied", evidence=policy),
                      dict(type="preflight_workspace_verify", status="passed", passed=True, output=report["dry_run_output"])]
            events.extend(dict(type="preflight_ownership_check", crate_name=p["name"], owners_query_status="passed",
                               verified=p["ownership_verified"]) for p in report["packages"])
            events.append(dict(type="preflight_complete", finishability=report["finishability"]))
            rows = [dict(event_type=e, timestamp="2026-01-01T00:00:00Z",
                         package=e["crate_name"] + "@0.5.0" if "crate_name" in e else "all") for e in events]
            if case == "wrong_global":
                rows[0]["package"] = "shipper"
            if case == "no_stamp":
                del rows[-1]["timestamp"]
            audit = "".join(json.dumps(row) + "\n" for row in rows)
            ledger = root / "ledger"
            output = root / "output"
            env = dict(PATH=os.defpath, PYTHON=sys.executable, RUNNER_TEMP=temp, XTASK=str(xtask), LEDGER=str(ledger),
                       GITHUB_RUN_ID="42", GITHUB_OUTPUT=str(output), APPROVED_MAX_ATTEMPTS="3",
                       APPROVED_PREFLIGHT_PLAN_ID=plan["plan_id"], PREDECESSOR="41:1:123:sha256:" + "a" * 64,
                       REPORT=json.dumps(report), AUDIT="" if case == "missing_audit" else audit,
                       STATUS=json.dumps(dict(schema_version="shipper.status.durable.v1", outcome=outcome)),
                       TRANSCRIPT=WORKSPACE_TRANSCRIPT[:-1] if case == "truncated" else WORKSPACE_TRANSCRIPT)
            if case == "duplicate":
                env["STATUS"] = '{"outcome":{},' + env["STATUS"][1:]

            def run(script):
                result = subprocess.run([bash, "-c", shims + script], cwd=root, env=env, text=True, capture_output=True, timeout=15)
                assert result.returncode not in (83, 127), (case, result.stderr)
                return result

            before = {p: p.read_bytes() for p in dst.iterdir()}
            assert run(snapshot).returncode == 0
            env.update(CHECKPOINT_SHA256=output.read_text().strip().split("=")[1], CARGO_REGISTRY_TOKEN="fixture")
            result = run(assess)
            assert all(p.read_bytes() == data for p, data in before.items())
            if result.returncode == 0:
                env["ASSESSMENT_SHA256"] = output.read_text().splitlines()[-1].split("=")[1]
                if case.startswith("changed_"):
                    (dst / {"changed_state": "state.json", "changed_auth": "auth-evidence.json",
                            "changed_assessment": "recovery-42.json"}[case]).write_text('{"changed":true}')
                if case == "stale_predecessor":
                    env["PREDECESSOR"] = "40:1:123:sha256:" + "a" * 64
                result = run(resume)
            assert (result.returncode == 0) == (case in positive), (case, result.stderr)
            assert (ledger.read_text() if ledger.exists() else "") == ("resume\n" if case in positive else ""), case
    print(f"Passed {len(cases)} fresh recovery workflow controls.")


def test_release_preflight(workflow, xtask):
    """Execute both production steps, with an exit-zero reporting CLI and the actual validator."""
    bash = shutil.which("bash")
    assert bash
    count = 0
    failures = []
    proof_cases = {
        f"proof_{policy}_{proof}_{mutation}": (policy, proof, mutation)
        for policy in ("require_proven", "public_owners_unverified")
        for proof in ("registry_version_checks", "owners_query")
        for mutation in ("missing", "failed", "skipped", "unknown", "duplicate", "reversed", "partial", "foreign")
    }
    extra_cases = {
        f"extra_{policy}_{mutation}": (policy, mutation)
        for policy in ("require_proven", "public_owners_unverified")
        for mutation in ("failed", "unsupported", "pacing_failed", "pacing_packages", "pacing_duplicate")
    }
    transcript_cases = {
        f"transcript_{policy}_{mutation}": (policy, mutation)
        for policy in ("require_proven", "public_owners_unverified")
        for mutation in ("header_only", "stdout_missing", "stderr_missing", "truncated", "sidecar_other", "sidecar_unavailable", "sidecar_missing", "newline_boundary", "fake_footer", "legacy_size", "wrong_size")
    }
    auth_cases = {
        f"auth_observation_{policy}_{mutation}": (policy, mutation)
        for policy in ("require_proven", "public_owners_unverified")
        for mutation in ("missing", "null", "unknown", "trusted_publishing")
    }
    positive_cases = {"pass", "fallback", "authority_gap_allowed", "pacing_pass", "portable_posix", "portable_windows", "utf8_transcript"}
    for name in ("publish-crates-io", "release-rehearse"):
        job = re.search(r"(?ms)^  " + name + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]

        def script(title):
            step = job.split("      - name: " + title + "\n", 1)[1].split("\n      - ", 1)[0]
            before, body = step.split("        run: |\n", 1)
            assert "continue-on-error:" not in before and "if:" not in before
            return "\n".join(line[10:] for line in body.splitlines() if line.startswith("          "))

        plan_gate = "Verify approved release plan"
        assert job.index("tee .shipper/plan.txt") < job.index(plan_gate) < job.index("uses: rust-lang/crates-io-auth-action")
        auth = "Enforce approved authentication posture"
        title = "shipper preflight" + (" (dry-run)" if name == "release-rehearse" else "")
        assert job.index("      - name: " + auth) < job.index("      - name: " + title)
        if name == "publish-crates-io":
            assert job.index("      - name: " + title) < job.index("      - name: shipper publish\n")
        assert "APPROVED_AUTH_POSTURE: ${{ needs.release-identity-gate.outputs.approved_auth_posture }}" in job
        assert "TOKEN_MINTED: ${{ steps.auth.outputs.token != '' }}" in job
        assert "FALLBACK_CONFIGURED: ${{ secrets.CARGO_REGISTRY_TOKEN != '' }}" in job
        step = job.split("      - name: " + title + "\n", 1)[1].split("\n      - ", 1)[0]
        assert "CARGO_REGISTRY_TOKEN: ${{ steps.auth.outputs.token || secrets.CARGO_REGISTRY_TOKEN }}" in step

        # Use only shell builtins, sha256sum and the exact xtask under test. No real
        # registry, token, Cargo or publication command can be reached.
        shims = r'''
shipper() {
    if [[ "$1" == "publish" ]]; then
        printf 'upload\n' >> "$PUBLISH_LEDGER"
        return 0
    fi
    [[ "$*" == "preflight --registry crates-io --state-dir .shipper --policy safe --strict-ownership --verify-mode workspace --preflight-only --format json" ]] || exit 81
    [[ "$CARGO_REGISTRY_TOKEN" == "fixture" ]] || exit 82
    printf '%s\n' "$REPORT"
    if [[ -n "$DRY_RUN" ]]; then
        printf '%s' "$DRY_RUN" > .shipper/preflight_workspace_verify.txt
    fi
    return "$CLI_EXIT"
}
cargo() {
    [[ -z "${CARGO_REGISTRY_TOKEN+x}" ]] || exit 83
    [[ "$*" == "xtask verify-release-preflight" || "$*" == "xtask verify-release-plan" ]] || exit 83
    "$XTASK" "$2"
}
'''
        command = "\n".join([shims, script(plan_gate), """
if [[ "$CASE" == "late_config" ]]; then
    printf '[registry]\\n' > .shipper.toml
elif [[ "$CASE" == "changed_identity" ]]; then
    printf '%s' "$OTHER_IDENTITY" > .shipper/release-identity.json
elif [[ "$CASE" == "changed_plan" ]]; then
    printf ' ' >> .shipper/plan.txt
fi
export CARGO_REGISTRY_TOKEN="$SELECTED"
""", script(auth), script(title), "shipper publish"])
        cases = [
            "pass", "fallback", "auth_drift", "missing_token", "blank_token", "nonzero", "malformed",
            "empty", "trailing", "failed", "not_proven", "status", "schema", "plan_id",
            "matching_invalid_id", "renumbered", "unapproved", "no_approval",
            "token", "failed_checks", "gaps", "published", "wrong_order", "wrong_version",
            "same_duplicate", "incomplete", "wrong_registry", "missing_field", "plan_count",
            "dry_run", "new", "owner", "missing_workspace", "failed_workspace", "stale", "retained",
            "api", "index", "bad_sha", "bad_tree", "bad_auth", "bad_record", "both_reversed",
            "late_config", "changed_identity", "changed_plan", "skipped", "package_skipped",
            "missing_status", "skipped_status", "unknown_status", "failed_status", "missing_proof", "contradictory_proof",
            "missing_owners_query", "authority_gap_allowed", "authority_gap_default", "authority_gap_other",
            "authority_gap_wrong_packages", "authority_gap_missing_query", "authority_gap_skipped_dry_run",
            "authority_gap_verified", "authority_gap_bad_policy", "authority_gap_duplicate", "authority_gap_proven",
            "pacing_pass", "portable_posix", "portable_windows", "utf8_transcript",
        ]
        cases.extend(proof_cases)
        cases.extend(extra_cases)
        cases.extend(transcript_cases)
        cases.extend(auth_cases)
        for case in cases:
            with tempfile.TemporaryDirectory(prefix="shipper-preflight-") as temp:
                state = Path(temp) / ".shipper"
                state.mkdir()
                identity = dict(schema_version="shipper.release_identity.v1", approved_version="0.5.0",
                                approved_sha="a" * 40, approved_tree="b" * 40, registry="crates-io",
                                auth_posture="trusted_publishing", approval_record_ref="record",
                                approval_record_sha="ref")
                packages = [dict(name=p, version="0.5.0", order=i, dependencies=[])
                            for i, p in enumerate(PACKAGES, 1)]
                summary = workspace_summary()
                material = "https://crates.io\n" + "".join(f"{p}@0.5.0\n" for p in PACKAGES)
                plan_id = hashlib.sha256(material.encode()).hexdigest()
                plan = dict(schema_version="shipper.plan.v1", plan_id=plan_id, packages=packages,
                            outcome=dict(status="planned", publication_performed=False),
                            registry=dict(name="crates-io", api_base="https://crates.io"),
                            publishable_count=len(packages))
                checked = [dict(**p, already_published=False, is_new_crate=False, dry_run_passed=True,
                                auth_type="token",
                                ownership_verified=True, owners_query_status="passed", dry_run_status="passed", dry_run_output=summary) for p in packages]
                report = dict(schema_version="shipper.preflight.v1", plan_id=plan["plan_id"],
                              finishability="proven", token_detected=True, failed_checks=[], gaps=[], dry_run_output=summary,
                              outcome=dict(status="proven", publication_performed=False), packages=checked,
                              proofs=[dict(id="local_dry_run", status="passed", packages=[p["name"] + "@" + p["version"] for p in packages]),
                                      dict(id="registry_version_checks", status="completed", packages=[p["name"] + "@" + p["version"] for p in packages]),
                                      dict(id="owners_query", status="completed", packages=[p["name"] + "@" + p["version"] for p in packages])])
                extra_policy = (proof_cases.get(case) or extra_cases.get(case) or transcript_cases.get(case) or auth_cases.get(case) or (None,))[0]
                if case.startswith("authority_gap_") or extra_policy == "public_owners_unverified":
                    identity["preflight_authority_policy"] = "public_owners_unverified"
                    report["finishability"] = report["outcome"]["status"] = "not_proven"
                    for package in checked:
                        package["ownership_verified"] = False
                    report["gaps"] = [dict(id="ownership_unverified", status="not_proven",
                                           packages=[p["name"] + "@" + p["version"] for p in packages])]
                    if case == "authority_gap_default":
                        del identity["preflight_authority_policy"]
                    elif case == "authority_gap_other":
                        report["gaps"].append(dict(id="unknown_gap", status="not_proven", packages=[]))
                    elif case == "authority_gap_wrong_packages":
                        report["gaps"][0]["packages"].pop()
                    elif case == "authority_gap_missing_query":
                        checked[0]["owners_query_status"] = "unknown"
                    elif case == "authority_gap_skipped_dry_run":
                        checked[0]["dry_run_status"] = "skipped"
                        checked[0]["dry_run_passed"] = False
                    elif case == "authority_gap_verified":
                        checked[0]["ownership_verified"] = True
                    elif case == "authority_gap_bad_policy":
                        identity["preflight_authority_policy"] = "allow_any_gap"
                    elif case == "authority_gap_duplicate":
                        report["gaps"].append(report["gaps"][0].copy())
                    elif case == "authority_gap_proven":
                        report["finishability"] = report["outcome"]["status"] = "proven"
                        report["gaps"] = []
                        for package in checked:
                            package["ownership_verified"] = True
                if case == "missing_status":
                    del checked[0]["dry_run_status"]
                elif case in ("skipped_status", "unknown_status", "failed_status"):
                    checked[0]["dry_run_status"] = case.removesuffix("_status")
                elif case == "missing_proof":
                    report["proofs"].pop(0)
                elif case == "contradictory_proof":
                    report["proofs"].append(dict(report["proofs"][0], status="skipped"))
                elif case == "missing_owners_query":
                    del checked[0]["owners_query_status"]
                if case in auth_cases:
                    mutation = auth_cases[case][1]
                    if mutation == "missing":
                        del checked[-1]["auth_type"]
                    else:
                        checked[-1]["auth_type"] = None if mutation == "null" else mutation
                if case in proof_cases:
                    _, proof, mutation = proof_cases[case]
                    item = next(item for item in report["proofs"] if item["id"] == proof)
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
                        item["packages"][0] = "foreign@0.5.0"
                if case in extra_cases or case == "pacing_pass":
                    mutation = extra_cases.get(case, (None, "pacing_pass"))[1]
                    item = dict(id="registry_pacing_estimate", status="completed", packages=[])
                    if mutation in ("failed", "unsupported"):
                        item["id"] = "unsupported_proof"
                    if mutation in ("failed", "pacing_failed"):
                        item["status"] = "failed"
                    if mutation == "pacing_packages":
                        item["packages"] = ["shipper@0.5.0"]
                    report["proofs"].append(item)
                    if mutation == "pacing_duplicate":
                        report["proofs"].append(copy.deepcopy(item))
                if case in ("failed", "not_proven"):
                    report["finishability"] = report["outcome"]["status"] = case
                elif case == "status":
                    report["outcome"]["status"] = "failed"
                elif case == "schema":
                    report["schema_version"] = "unknown"
                elif case == "plan_id":
                    report["plan_id"] = "1" * 64
                elif case == "matching_invalid_id":
                    report["plan_id"] = plan["plan_id"] = "1" * 64
                elif case == "renumbered":
                    for items in (packages, checked):
                        items.reverse()
                        for position, item in enumerate(items, 1):
                            item["order"] = position
                elif case == "token":
                    report["token_detected"] = False
                elif case in ("failed_checks", "gaps"):
                    report[case] = [{}]
                elif case == "wrong_order":
                    checked.reverse()
                elif case == "wrong_version":
                    checked[0]["version"] = packages[0]["version"] = "0.4.0"
                elif case == "same_duplicate":
                    checked[0] = checked[1]
                    packages[0] = packages[1]
                elif case == "incomplete":
                    checked.pop()
                elif case == "wrong_registry":
                    plan["registry"]["name"] = "other"
                elif case in ("api", "index"):
                    plan["registry"][case + "_base"] = "https://elsewhere.invalid"
                elif case in ("bad_sha", "bad_tree", "bad_auth", "bad_record"):
                    identity[dict(bad_sha="approved_sha", bad_tree="approved_tree", bad_auth="auth_posture",
                                  bad_record="approval_record_ref")[case]] = ""
                elif case == "both_reversed":
                    packages.reverse()
                    checked.reverse()
                elif case == "skipped":
                    report["dry_run_output"] = "workspace dry-run skipped"
                    for package in checked:
                        package["dry_run_output"] = report["dry_run_output"]
                elif case == "package_skipped":
                    checked[0]["dry_run_output"] = "workspace dry-run skipped"
                elif case == "missing_field":
                    del checked[0]["dry_run_passed"]
                elif case == "plan_count":
                    plan["publishable_count"] = 0
                elif case in ("dry_run", "new", "owner", "published"):
                    key = dict(dry_run="dry_run_passed", new="is_new_crate",
                               owner="ownership_verified", published="already_published")[case]
                    checked[-1][key] = not checked[-1][key]
                elif case in ("stale", "retained"):
                    path = "preflight_workspace_verify.txt" if case == "stale" else "state.json"
                    (state / path).write_text("old")
                if case == "fallback":
                    identity["auth_posture"] = "fallback_secret"
                dry_run = WORKSPACE_TRANSCRIPT
                if case in transcript_cases:
                    mutation = transcript_cases[case][1]
                    if mutation == "header_only":
                        dry_run = "workspace dry-run: exit_code=0\n"
                    elif mutation == "stdout_missing":
                        dry_run = dry_run.replace("--- stdout ---", "x" * len("--- stdout ---"))
                    elif mutation == "stderr_missing":
                        dry_run = dry_run.replace("--- stderr ---", "x" * len("--- stderr ---"))
                    elif mutation == "truncated":
                        dry_run = dry_run.rstrip("\n")
                    elif mutation in ("newline_boundary", "fake_footer"):
                        full = "workspace dry-run: exit_code=0\n\n--- stdout ---\nréussi 🦀\n\n--- stderr ---\nfirst\nshipper workspace dry-run complete\nlast\n"
                        summary = workspace_summary(transcript=full)
                        dry_run = full.split("shipper workspace dry-run complete", 1)[0] if mutation == "newline_boundary" else full.rsplit("last\n", 1)[0]
                    elif mutation == "legacy_size":
                        summary = summary.replace(f"; sidecar_bytes={len(WORKSPACE_TRANSCRIPT.encode('utf-8'))}", "")
                    elif mutation == "wrong_size":
                        summary = summary.replace(f"sidecar_bytes={len(WORKSPACE_TRANSCRIPT.encode('utf-8'))}", "sidecar_bytes=1")
                    else:
                        sidecar = {"sidecar_other": "another.txt", "sidecar_unavailable": "unavailable", "sidecar_missing": ""}[mutation]
                        summary = workspace_summary(sidecar)
                if case in ("portable_posix", "portable_windows"):
                    sidecar = "/old/checkout/.shipper/preflight_workspace_verify.txt" if case == "portable_posix" else r"C:\old\checkout\.shipper\preflight_workspace_verify.txt"
                    summary = workspace_summary(sidecar)
                if case == "utf8_transcript":
                    dry_run = "workspace dry-run: exit_code=0\n\n--- stdout ---\nréussi 🦀\n\n--- stderr ---\nfirst\nlast\n"
                    summary = workspace_summary(transcript=dry_run)
                if case in transcript_cases or case in ("portable_posix", "portable_windows", "utf8_transcript"):
                    report["dry_run_output"] = summary
                    for package in checked:
                        package["dry_run_output"] = summary
                (state / "release-identity.json").write_text(json.dumps(identity))
                (state / "plan.txt").write_text(json.dumps(plan))
                output = json.dumps(report)
                selected = "  \t" if case == "blank_token" else "fixture"
                # Linux uses GNU sha256sum. The fixture also runs on macOS.
                if checksum := shutil.which("sha256sum") or shutil.which("gsha256sum"):
                    (state / "sha256sum").symlink_to(checksum)
                else:
                    shasum = shutil.which("shasum")
                    assert shasum, "release gate tests need sha256sum or shasum"
                    write_executable(state / "sha256sum", f'#!/bin/sh\nexec {shlex.quote(shasum)} -a 256 "$@"\n')
                env = dict(PATH=str(state), XTASK=str(xtask), SELECTED=selected, CASE=case, RUNNER_TEMP=temp,
                           APPROVED_PREFLIGHT_PLAN_ID={"unapproved": "0" * 64, "no_approval": ""}.get(case, plan_id),
                           PUBLISH_LEDGER=str(Path(temp) / "publish-ledger"),
                           OTHER_IDENTITY=json.dumps(dict(identity, approved_tree="d" * 40)),
                           APPROVED_AUTH_POSTURE=identity["auth_posture"],
                           TOKEN_MINTED=str(case not in ("auth_drift", "missing_token", "fallback")).lower(),
                           FALLBACK_CONFIGURED=str(case != "missing_token").lower(),
                           REPORT={"malformed": "{", "empty": "", "trailing": output + output}.get(case, output),
                           DRY_RUN="" if case == "missing_workspace" else dry_run.replace("exit_code=0", "exit_code=1") if case == "failed_workspace" else dry_run,
                           CLI_EXIT="1" if case == "nonzero" else "0")
                result = subprocess.run([bash, "--noprofile", "--norc", "-c", command], cwd=temp,
                                        env=env, text=True, capture_output=True, timeout=10)
                assert result.returncode not in (81, 82, 83), (name, case, result)
                published = (Path(temp) / "publish-ledger").exists()
                if (result.returncode == 0) != (case in positive_cases) or published != (case in positive_cases):
                    failures.append(dict(job=name, case=case, exit=result.returncode,
                                         publication_marker=published, stderr=result.stderr[-500:]))
                if case in ("auth_drift", "missing_token", "blank_token", "stale", "retained",
                            "api", "index", "wrong_registry", "late_config", "bad_record", "bad_sha",
                            "bad_tree", "bad_auth", "plan_count", "both_reversed",
                            "matching_invalid_id", "renumbered", "unapproved", "no_approval"):
                    assert not (state / "preflight.json").exists()
                if name == "publish-crates-io" and case in ("pass", "authority_gap_allowed"):
                    test_retained_preflight(workflow, xtask, state, bash)
                    if case == "authority_gap_allowed":
                        test_fresh_recovery(workflow, xtask, state, bash)
                if case in ("stale", "retained"):
                    assert (state / path).read_text() == "old"
                count += 1
    print(f"Exercised {count} actual-step preflight and authentication checks; {len(failures)} unexpected results.")
    assert not failures, json.dumps(failures, indent=2)


def test_execution_config_drift(workflow):
    for name in ("publish", "resume"):
        step = workflow.split("      - name: shipper " + name + "\n", 1)[1].split("\n      - ", 1)[0]
        body = step.split("        run: |\n", 1)[1]
        assert "${{" not in body
        if name == "resume":
            assert "APPROVED_MAX_ATTEMPTS: ${{ steps.predecessor.outputs.max_attempts }}" in step
        script = r'''
python() { [[ "$*" == "-IB scripts/release/recovery.py check" ]] || exit 82; }
shipper() {
    [[ "$1" = "$OPERATION" && " $* " = *" --max-attempts $EXPECTED_LIMIT "* ]] || exit 82
    exit "$CLI_EXIT"
}
''' + body
        with tempfile.TemporaryDirectory(prefix="shipper-execution-") as temp:
            config = Path(temp) / ".shipper.toml"
            for fixture in ("success", "failure", "blank", "symlink", "file"):
                output = Path(temp) / fixture
                if fixture == "symlink":
                    config.symlink_to(Path(temp) / "missing")
                elif fixture == "file":
                    config.unlink()
                    config.write_text("[registry]\n")
                env = dict(PATH=temp, GITHUB_OUTPUT=str(output), OPERATION=name,
                           CLI_EXIT="0" if fixture == "success" else "81",
                           CARGO_REGISTRY_TOKEN=" " if fixture == "blank" else "fixture",
                           APPROVED_MAX_ATTEMPTS="13", EXPECTED_LIMIT="13" if name == "resume" else "12")
                result = subprocess.run([shutil.which("bash"), "-c", script], cwd=temp,
                                        env=env,
                                        text=True, capture_output=True, timeout=5)
                if fixture in ("success", "failure"):
                    assert result.returncode == int(env["CLI_EXIT"]), (fixture, name, result)
                    assert output.read_text() == "invoked=true\n"
                else:
                    assert result.returncode == 1 and not output.exists(), (fixture, name, result)
                if fixture in ("symlink", "file"):
                    assert "Unexpected workspace configuration" in result.stdout
    print("Passed configuration, token, cumulative ceiling and invocation checks for publish and resume.")


def test_release_policy(workflow):
    # Reuse the CI policy contract and bounded Actions layout reader. The
    # advisory report rewrites individual files, so run it before enforcement.
    ci = runpy.run_path(str(Path(__file__).with_name("check-full-ci-hosted.py")))
    sections = ci["sections"]
    jobs = sections(sections(workflow, 0)["jobs"], 2)
    steps = ci["job_steps"](jobs, "release-proof-gate")
    proof, upload = steps[-2:]
    assert set(proof) == {"name", "env", "run"} and proof["run"].startswith("|\n")
    assert "continue-on-error" not in sections(jobs["release-proof-gate"], 4)
    assert upload["if"] == "always()" and upload["uses"].startswith("actions/upload-artifact@")
    artifact = sections(upload["with"], 10)
    assert artifact["path"] == "target/policy/" and artifact["if-no-files-found"] == "error"
    policy = [
        "cargo xtask policy-report",
        "cargo xtask package-surface",
        "cargo xtask check-lint-policy",
        "cargo xtask no-panic check --mode blocking",
        *(line for line in ci["POLICY_CHECKS"] if line.startswith("cargo xtask ")),
    ]
    package = "cargo package --workspace --locked --exclude xtask"
    script = r'''
cargo() {
    printf '%s\n' "cargo $*"
    if [[ "cargo $*" == "$FAIL" ]]; then return 42; fi
}
''' + proof["run"].split("\n", 1)[1]
    with tempfile.TemporaryDirectory(prefix="shipper-policy-") as temp:
        for failure in ["", *policy]:
            result = subprocess.run([shutil.which("bash"), "-c", script], cwd=temp,
                                    env=dict(PATH=temp, FAIL=failure), text=True, capture_output=True, timeout=5)
            calls = [line for line in result.stdout.splitlines() if line.startswith(("cargo xtask ", "cargo package "))]
            expected = policy[:policy.index(failure) + 1] if failure else [*policy, package]
            assert result.returncode == (42 if failure else 0) and calls == expected, (failure, result)
    for path in ("docs/release-runbook.md", "docs/release/release-preparation-checklist.md"):
        blocks = re.findall(r"```bash\n(.*?)\n```", Path(path).read_text(encoding="utf-8"), re.S)
        block, = [block for block in blocks if package in block]
        assert [line for line in block.splitlines() if line.startswith("cargo xtask ")] == policy, path
    print("Passed reversible policy commands, failure propagation and both release recipes.")


def test_installed_facade(workflow):
    for job_name in ("publish-crates-io", "release-rehearse", "release-resume"):
        job = re.search(r"(?ms)^  " + job_name + r":\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
        step = job.split("      - name: Verify installed shipper\n", 1)[1].split("\n      - ", 1)[0]
        assert "APPROVED_VERSION: ${{ needs.release-identity-gate.outputs.approved_version }}" in step
        script = "\n".join(line[10:] for line in step.split("        run: |\n", 1)[1].splitlines()
                           if line.startswith("          "))
        with tempfile.TemporaryDirectory(prefix="shipper-facade-") as temp:
            root = Path(temp)
            path = root / "shipper-install/bin"
            path.mkdir(parents=True)
            for version, exit_code, wrong_path in [("0.5.0", 0, False), ("0.4.0", 0, False),
                                                   ("0.5.0", 1, False), ("0.5.0", 0, True)]:
                binary = root / "shipper" if wrong_path else path / "shipper"
                write_executable(binary, f'#!/bin/sh\n[ "$*" = "--version" ] || exit 2\necho shipper {version}\nexit {exit_code}\n')
                env = dict(RUNNER_TEMP=temp, PATH=str(binary.parent), APPROVED_VERSION="0.5.0")
                result = subprocess.run([shutil.which("bash"), "-c", script], cwd=root, env=env,
                                        text=True, capture_output=True, timeout=5)
                assert (result.returncode == 0) == (version == "0.5.0" and not exit_code and not wrong_path)
    print("Passed installed binary selection, approved version and process outcome checks.")


def test_public_versions(workflow):
    """Run the post-publish step with the real verifier and no network or Cargo on PATH."""
    job = workflow.split("  publish-crates-io:\n", 1)[1].split("\n  create-release:", 1)[0]
    step = job.split("      - name: Verify crates on crates.io\n", 1)[1].split("\n      - ", 1)[0]
    before, body = step.split("        run: |\n", 1)
    assert before.strip() == "if: steps.publish.outcome == 'success'"
    version = "0.5.0"
    expression = "${{ needs.release-identity-gate.outputs.approved_version }}"
    assert expression in body
    script = body.replace(expression, version)
    assert "${{" not in script
    shims = r'''
curl() {
    url="${!#}"
    printf '%s\n' "$url" >> requests
    case "$url" in
        https://crates.io/api/v1/crates/*) [[ -n "$API" ]] || return 22
            name="${url%/*}"; name="${name##*/}"; reply="$API" ;;
        https://index.crates.io/sh/ip/*) [[ -n "$INDEX" ]] || return 22
            name="${url##*/}"; reply="$INDEX" ;;
        *) return 22 ;;
    esac
    printf '%s\n' "${reply//CRATE/$name}"
}
cargo() {
    [[ "$*" == "install shipper --version =0.5.0 --registry crates-io --locked --root $RUNNER_TEMP/shipper-public-install" ]] || exit 81
    printf 'install\n' >> requests
}
'''
    api = '{"version":{"crate":"CRATE","num":"0.5.0","yanked":false}}'
    row = '{"name":"CRATE","vers":"0.5.0","yanked":false}'
    other = row.replace("0.5.0", "0.4.0")
    cases = [
        ("api", api, "", True),
        ("fallback", "", other + "\n" + row, True),
        ("unavailable", "", "", False),
        ("malformed-api", "{", row, False),
        ("duplicate-key-api", api.replace('"crate"', '"crate":"peer","crate"'), row, False),
        ("duplicate-yanked-api", api.replace('"yanked"', '"yanked":true,"yanked"'), row, False),
        ("non-json-api", api.replace('{"version"', '{"bad":NaN,"version"'), row, False),
        ("multiple-api", api + "\n" + api, row, False),
        ("wrong-api-crate", api.replace("CRATE", "peer"), row, False),
        ("wrong-api-version", api.replace("0.5.0", "0.4.0"), row, False),
        ("yanked-api", api.replace("false", "true"), row, False),
        ("missing-yanked-api", api.replace(',"yanked":false', ''), row, False),
        ("wrong-api-field", api.replace('"crate"', '"name"'), row, False),
        ("wrong-index-crate", "", row.replace("CRATE", "peer"), False),
        ("mixed-index", "", other.replace("CRATE", "peer") + "\n" + row, False),
        ("wrong-index-version", "", other, False),
        ("yanked-index", "", row.replace("false", "true"), False),
        ("untyped-index", "", row.replace("false", "0"), False),
        ("missing-yanked-index", "", row.replace(',"yanked":false', ''), False),
        ("duplicate-key-index", "", row.replace('"yanked"', '"yanked":true,"yanked"'), False),
        ("adjacent-index", "", other + row, False),
        ("duplicate-index", "", row + "\n" + row, False),
        ("conflicting-index", "", row + "\n" + row.replace("false", "true"), False),
        ("malformed-index", "", row + "\n{", False),
    ]
    with tempfile.TemporaryDirectory(prefix="shipper-public-versions-") as temp:
        root = Path(temp)
        (root / "python").symlink_to(sys.executable)
        (root / "scripts/release").mkdir(parents=True)
        for name in ("verify_binary.py", "verify_crate.py"):
            shutil.copyfile(Path("scripts/release") / name, root / "scripts/release" / name)
        binary = root / "shipper-public-install/bin/shipper"
        binary.parent.mkdir(parents=True)
        write_executable(binary, '#!/bin/sh\n[ "$*" != "--version" ] || echo shipper 0.5.0\n')
        requests = root / "requests"
        for case, response, fallback, success in cases:
            requests.write_text("")
            result = subprocess.run([shutil.which("bash"), "--noprofile", "--norc", "-c", shims + script],
                                    env=dict(PATH=temp, RUNNER_TEMP=temp, API=response, INDEX=fallback),
                                    cwd=root, text=True, capture_output=True, timeout=30)
            calls = requests.read_text().splitlines()
            assert (result.returncode == 0) == success, (case, calls, result)
            if success:
                expected = [f"https://crates.io/api/v1/crates/{c}/{version}" for c in PACKAGES]
                if not response:
                    expected += [f"https://index.crates.io/sh/ip/{c}" for c in PACKAGES]
                assert calls[-1] == "install" and sorted(calls[:-1]) == sorted(expected), (case, calls)
            else:
                assert "install" not in calls and "::error::" in result.stdout + result.stderr, (case, result)
                assert len(calls) == (1 if response else 2), (case, calls)
    print(f"Passed {len(cases)} post-publish version and install gate checks.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--xtask", type=Path)
    mode.add_argument("--auth-only", action="store_true")
    parser.add_argument("--workflow", type=Path, default=Path(".github/workflows/release.yml"))
    args = parser.parse_args()
    workflow = args.workflow.read_text(encoding="utf-8")
    test_auth_evidence(workflow)
    if args.xtask is not None:
        test_release_policy(workflow)
        test_installed_facade(workflow)
        test_execution_config_drift(workflow)
        test_public_versions(workflow)
        test_release_preflight(workflow, args.xtask.resolve(strict=True))
        test(workflow, args.xtask.resolve(strict=True))


if __name__ == "__main__":
    main()
