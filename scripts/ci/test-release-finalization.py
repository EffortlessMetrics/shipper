"""Offline operator verification for completed push and resumed release trains."""

import importlib.util
import io
import os
import json
import shutil
import subprocess
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile


ROOT = Path(__file__).resolve().parents[2]
module = importlib.util.spec_from_file_location("finalization", ROOT / "scripts/release/verify_finalization.py")
f = importlib.util.module_from_spec(module)
module.loader.exec_module(f)
SHA, TREE, TAG = "a" * 40, "b" * 40, "c" * 40
VERSION = "0.5.0"
TAG_NAME = "v" + VERSION
PREP = "release-preparation-" + VERSION
FUTURE = "2099-06-01T10:01:00Z"
PAST = "2026-03-05T10:01:00Z"
NAMES = sorted(p.parent.name for p in (ROOT / "crates").glob("shipper*/Cargo.toml"))
CRATES = {name: f.digest(name.encode()) for name in NAMES}


class Finalization(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.start = os.getcwd()
        os.chdir(ROOT)
        self.addCleanup(os.chdir, self.start)
        self.enterContext(patch.dict(os.environ, dict(
            APPROVED_PREFLIGHT_PLAN_ID="d" * 64,
            APPROVED_SHA=SHA, APPROVED_TREE=TREE, APPROVED_VERSION=VERSION, APPROVAL_RECORD_REF="review-476",
            APPROVAL_RECORD_SHA="e" * 40, APPROVED_REGISTRY="crates-io", APPROVED_AUTH_POSTURE="trusted_publishing",
            WORKFLOW_REF=PREP, WORKFLOW_SHA=SHA,
        )))
        self.identity = f.binary["approved_identity"]()
        self.assets = {name: name.encode() for t in f.binary["targets"] for name in f.binary["asset_names"](t)}
        self.manifest = dict(
            schema_version="shipper.reviewed_binaries.v1", identity=self.identity,
            dispatch=dict(repository=f.REPO, workflow_sha=SHA, workflow_ref=f"{f.REPO}/{f.binary['WORKFLOW']}@refs/tags/{PREP}",
                          event="workflow_dispatch", mode="binaries", run_id=20, run_attempt=1),
            bundles={name: dict(expires_at=FUTURE) for name in (
                f.binary["IDENTITY"], f.binary["SUMMARY"], *("shipper-" + t for t in f.binary["targets"]))},
            assets={name: f.digest(data) for name, data in self.assets.items()})
        self.approve()
        self.notes = (ROOT / f"RELEASE_NOTES_{TAG_NAME}.md").read_text(encoding="utf-8")
        self.release = dict(id=500, tag_name=TAG_NAME, target_commitish="main", prerelease=False, draft=False, body=self.notes)
        self.rows = []
        self.checkpoints = []
        self.files = {}
        repository = {"full_name": f.REPO}
        self.api_data = {"runs/20": dict(id=20, head_sha=SHA, run_attempt=1, status="completed", conclusion="success",
                                         repository=repository, head_repository=repository, path=f.binary["WORKFLOW"],
                                         event="workflow_dispatch", head_branch=PREP)}
        self.prep = dict(ref="refs/tags/" + PREP, object=dict(type="commit", sha=SHA))
        self.rerun = None
        self.index_reads = 0
        self.public = dict(self.assets)
        self.plan = dict(schema_version="shipper.plan.v1", plan_id="d" * 64, publishable_count=13,
                         registry=dict(name="crates-io", api_base="https://crates.io"),
                         packages=[dict(name=name, version=VERSION, order=i, dependencies=[]) for i, name in enumerate(NAMES, 1)])
        self.outcome = dict(plan_id=self.plan["plan_id"], status="terminal", execution_result="success",
                            publication_performed=False)
        self.tag_sha = SHA
        self.errors = set()
        self.calls = []
        self.add_checkpoint()
        self.enterContext(patch.dict(f.binary["proof"], source_identity=lambda sha, tree: self.assertEqual((sha, tree), (SHA, TREE))))
        self.enterContext(patch.dict(f.binary, api=self.api, select=self.select))
        self.enterContext(patch.dict(f.binary["listing"].__globals__, api=self.api))
        self.enterContext(patch.object(f, "run", self.command))
        self.enterContext(patch("subprocess.run", side_effect=AssertionError("unexpected live invocation")))

    def approve(self):
        os.environ["APPROVED_BINARY_SET"] = "20:1:sha256:" + f.digest(f.encoded(self.manifest))

    def select(self, path, identity, approved):
        # The six-bundle downloader has its own provider fixture. Exercise
        # the actual reviewed-manifest and staged-byte checks on both edges.
        path.mkdir()
        (path / f.binary["MANIFEST"]).write_bytes(f.encoded(self.manifest))
        for name, data in self.assets.items():
            (path / name).write_bytes(data)
        f.binary["verify_stage"](path, identity, approved)

    def add_checkpoint(self):
        index = len(self.rows)
        run_id = 51 + index
        when = f"2026-03-0{index + 1}T10:00:00Z"
        origin = dict(id=run_id, head_sha=SHA)
        self.rows.append(dict(name=f.STATE, id=run_id + 10, workflow_run=origin, created_at=when, expires_at=FUTURE, expired=False))
        self.checkpoints.append(None)
        repository = {"full_name": f.REPO}
        self.api_data[f"runs/{run_id}"] = dict(**origin, run_attempt=1, status="completed", repository=repository,
                                              head_repository=repository, path=f.binary["WORKFLOW"],
                                              event="workflow_dispatch" if index else "push", head_branch=PREP if index else TAG_NAME)
        job, verb, upload = (("Release resume", "shipper resume", "Upload .shipper/ (post-resume state)") if index else
                             ("Publish to crates.io (via shipper)", "shipper publish", "Upload .shipper/ (final state)"))
        before = ("Bind approved recovery predecessor", "Recheck predecessor after transfer",
                  "Snapshot recovery inputs", "Inspect recovered state", "Verify retained plan and preflight before resume",
                  "Record release auth evidence", "Enforce approved authentication posture",
                  "Assess recovery against the approved checkpoint", "Recheck live release refs before resume") if index else ("shipper preflight",)
        names = [*before, verb, upload, "Record recovery checkpoint"]
        steps = [dict(number=i, name=name, conclusion="success", status="completed", started_at=when, completed_at=when)
                 for i, name in enumerate(names, 1)]
        self.api_data[f"runs/{run_id}/attempts/1/jobs?per_page=100"] = dict(total_count=1, jobs=[
            dict(id=300 + index, name=job, steps=steps, run_id=run_id, run_attempt=1, status="completed", head_sha=SHA)])
        auth = dict(schema_version="shipper.release_auth_evidence.v1", workflow="Release", environment="release",
                    job="release-resume" if index else "publish-crates-io", commit=SHA, tree=TREE, run_id=str(run_id),
                    run_attempt="1", workflow_event_commit=SHA, selected_token_source=self.identity["auth_posture"],
                    auth_action=dict(name="rust-lang/crates-io-auth-action@v1", outcome="success", token_minted=True),
                    fallback=dict(configured=True, used=False))
        if self.identity["auth_posture"] == "fallback_secret":
            auth["auth_action"].update(outcome="failure", token_minted=False)
            auth["fallback"]["used"] = True
        prior = self.files
        self.files = {"release-identity.json": f.encoded(dict(self.identity, tag=TAG_NAME, tag_object=TAG)), "auth-evidence.json": f.encoded(auth),
                      "plan.txt": f.encoded(self.plan), "preflight.json": f.encoded({"plan_id": self.plan["plan_id"]}),
                      "preflight_workspace_verify.txt": b"workspace dry-run: exit_code=0\n",
                      "events.jsonl": b"{}\n" * (index + 1), "receipt.json": b"{}", "lock.guard": b"",
                      "cache/sh/ip/shipper.etag": b"etag",
                      "state.json": f.encoded(dict(plan_id=self.plan["plan_id"], packages={"shipper": dict(attempts=index + 1)}))}
        if index:
            report = dict(dry_run_output="ok", finishability="not_proven", packages=[])
            events = [dict(type="preflight_started"), dict(type="registry_policy_applied", evidence=dict(
                posture="public_default", allow_private=False, allow_loopback=False,
                credential_authority="https://crates.io:443", index_authority="https://index.crates.io:443")),
                dict(type="preflight_workspace_verify", status="passed", passed=True, output="ok"),
                dict(type="preflight_complete", finishability="not_proven")]
            self.recovery_status = dict(schema_version="shipper.status.durable.v1", outcome=dict(
                status="interrupted", plan_id=self.plan["plan_id"], publication_performed=False,
                safe_to_resume=dict(value=True), next_action=dict(kind="resume")))
            fresh = {"status.json": f.encoded(self.recovery_status), "preflight.json": f.encoded(report),
                     "preflight_workspace_verify.txt": b"sample",
                     "audit.jsonl": b"".join(json.dumps(dict(event_type=e, package="all", timestamp="2026-01-01T00:00:00Z")).encode() + b"\n" for e in events)}
            self.files[f"recovery-{run_id}.json"] = f.recovery["record"](
                prior, self.files["auth-evidence.json"], run_id, self.checkpoints[-2], fresh)
        self.pack()

    def pack(self):
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as archive:
            for name, data in self.files.items():
                archive.writestr(name, data)
        row = self.rows[-1]
        data = buffer.getvalue()
        self.api_data[f'artifacts/{row["id"]}/zip'] = data
        row.update(digest="sha256:" + f.digest(data), size_in_bytes=len(data))
        self.checkpoints[-1] = f'{row["workflow_run"]["id"]}:1:{row["id"]}:{row["digest"]}'

    def api(self, path):
        if path.startswith(f"artifacts?name={f.STATE}"):
            return f.encoded(dict(total_count=len(self.rows), artifacts=list(reversed(self.rows))))
        value = self.api_data[path]
        return value if isinstance(value, bytes) else f.encoded(value)

    def command(self, label, command, *, cwd=None, env=None, timeout=None):
        self.calls.append(label)
        if label in self.errors:
            raise ValueError(label + " failed")
        if label == "predecessor durable status":
            return f.encoded(self.recovery_status)
        args = list(map(str, command))
        if args[0] == "gh":
            self.assertEqual(args[1:6], ["api", "--hostname", "github.com", "--method", "GET"])
            if args[6] == f"repos/{f.REPO}":
                return f.encoded(dict(full_name=f.REPO, permissions=dict(push="no drafts" not in self.errors)))
            self.assertTrue(args[6].startswith(f"repos/{f.REPO}/"))
            path = args[6].removeprefix(f"repos/{f.REPO}/")
            if self.release and path in (f"releases/{self.release['id']}/assets?per_page=100", f"releases/{self.release['id']}"):
                assets = [dict(name=name, id=i, size=len(data), state="uploaded", digest="sha256:" + f.digest(data))
                          for i, (name, data) in enumerate(self.public.items(), 1)]
                if path == f"releases/{self.release['id']}":
                    return f.encoded(dict(self.release, assets=[] if "changed" in self.errors else assets))
                return f.encoded(assets)
            if path.startswith("releases/assets/"):
                return list(self.public.values())[int(path.split("/")[-1]) - 1]
            return f.encoded({
                "git/ref/heads/main": dict(ref="refs/heads/main", object=dict(type="commit", sha=SHA)),
                "git/ref/tags/" + TAG_NAME: dict(ref="refs/tags/" + TAG_NAME, object=dict(type="tag", sha=TAG)),
                "git/ref/tags/" + PREP: self.prep,
                "git/tags/" + "d" * 40: dict(sha="d" * 40, tag=PREP, object=dict(type="commit", sha=SHA)),
                "git/tags/" + TAG: dict(sha=TAG, tag=TAG_NAME, object=dict(type="commit", sha=self.tag_sha)),
                "releases?per_page=100": [self.release] if self.release else [],
            }[path])
        if args[0] == "curl":
            name = args[-1].split("/")[-1]
            if args[-1].startswith("https://index.crates.io/sh/ip/"):
                self.index_reads += 1
                version = "0.4.0" if name == "shipper" and "missing" in self.errors else VERSION
                changed = name == "shipper" and "new checksum" in self.errors
                return f.encoded(dict(name=name, vers=version, yanked="yanked" in self.errors,
                                      cksum="0" * 64 if changed else CRATES[name])).replace(b"\n", b"")
            self.assertEqual(args[-1], f"https://github.com/{f.REPO}/releases/download/{TAG_NAME}/{name}")
            if "yank during download" in self.errors:
                self.errors.add("yanked")
            return self.public[name]
        self.assertNotIn("GH_TOKEN", env)
        self.assertNotIn("CARGO_REGISTRY_TOKEN", env)
        if args[0] == "git":
            self.assertEqual(args[1:], ["show", "HEAD:RELEASE_NOTES_v0.5.0.md"])
            return self.notes.encode()
        if args[:2] == ["cargo", "build"]:
            self.assertIn("--locked", args)
        elif args[1:3] == ["verify-release-preflight", "--recovery-dir"]:
            self.assertTrue((cwd / ".shipper/state.json").is_file())
            self.assertEqual({p.name for p in Path(args[3]).iterdir()}, set(f.recovery["FRESH"]))
        elif args[1:] == ["verify-release-preflight"]:
            self.assertEqual(env["APPROVED_PREFLIGHT_PLAN_ID"], self.plan["plan_id"])
            self.assertTrue((cwd / ".shipper/preflight.json").is_file())
        elif args[1] == "plan" and "--help" not in args:
            self.assertEqual(args[1:], ["plan", "--registry", "crates-io", "--format", "json"])
            self.assertIsNone(cwd)
            return f.encoded(self.plan)
        elif args[1] == "status" and "--help" not in args:
            self.assertIn("--durable", args)
            self.assertEqual(args[-2:], ["--registry", "crates-io"])
            return f.encoded(dict(schema_version="shipper.status.durable.v1", outcome=self.outcome))
        elif args == ["cargo", "generate-lockfile"]:
            manifest = f.tomllib.loads((cwd / "Cargo.toml").read_text())
            self.assertEqual(manifest["dependencies"], {k: "=" + VERSION for k in NAMES})
            lock = ""
            for name, checksum in CRATES.items():
                if name == "shipper" and "resolution" in self.errors:
                    continue
                lock += (f'[[package]]\nname="{name}"\nversion="{VERSION}"\nchecksum="{checksum}"\n'
                         'source="registry+https://github.com/rust-lang/crates.io-index"\n')
            (cwd / "Cargo.lock").write_text(lock)
        elif args[0] == "cargo":
            if "yank during install" in self.errors:
                self.errors.add("yanked")
            if "change during install" in self.errors:
                self.errors.add("new checksum")
            if self.rerun:
                self.api_data[self.rerun].update(run_attempt=2, status="in_progress")
            self.assertEqual(args[:-1], ["cargo", "install", "shipper", "--version", "=" + VERSION,
                                         "--registry", "crates-io", "--locked", "--root"])
            exe = Path(args[-1]) / "bin/shipper"
            self.assertFalse(exe.parent.parent.exists())
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"fixture only")
        elif args[1:] == ["--version"]:
            return b"shipper 0.5.0"
        else:
            self.assertEqual(args[2:], ["--help"])
            if "root help" in self.errors:
                return b"Usage: shipper [OPTIONS] <COMMAND>\nCommands: doctor plan preflight publish resume status\n"
            if "other help" in self.errors:
                return b"Usage: shipper plan [OPTIONS]\nSee also doctor plan preflight publish resume status\n"
            return f"Usage: shipper {args[1]} [OPTIONS]\n".encode()
        return b""

    def check(self, expected="complete"):
        output = self.root / str(len(self.calls))
        self.assertEqual(f.verify(self.checkpoints, output, TAG), expected)
        self.output = output
        self.report = output / "finalization.json"
        self.reviewed = f.digest(self.report.read_bytes())
        return f.decode(self.report.read_bytes())["release"]

    def recheck(self, operation):
        return f.verify(self.checkpoints, self.output, TAG, self.reviewed, operation)

    def refuse(self, message):
        output = self.root / str(len(self.calls))
        with self.assertRaisesRegex(ValueError, message):
            f.verify(self.checkpoints, output, TAG)
        self.assertFalse((output / "finalization.json").exists())

    def test_independent_plan_approval_is_required_through_recheck(self):
        for plan_id in ("", "0" * 64):
            with patch.dict(os.environ, APPROVED_PREFLIGHT_PLAN_ID=plan_id):
                self.refuse("independent approval")
        self.check()
        with patch.dict(os.environ, APPROVED_PREFLIGHT_PLAN_ID="0" * 64), self.assertRaisesRegex(
                ValueError, "independent approval"):
            self.recheck("complete")

    def test_push_and_resumed_completion_repeat_without_writes(self):
        first = self.check()
        self.assertEqual(len(first["assets"]), 16)
        self.add_checkpoint()
        self.add_checkpoint()
        self.assertEqual(self.check(), first)
        self.assertEqual(self.check(), first)

    def test_resume_can_complete_missing_steps_only(self):
        self.add_checkpoint()
        release = self.release
        self.release = None
        self.check("create_draft")
        self.assertEqual(self.recheck("create_draft"), "create_draft")
        self.release = dict(release, draft=True)
        name, data = self.public.popitem()
        self.assertEqual(self.check("upload_missing")["missing"], [name])
        self.assertEqual(self.recheck("upload_missing"), "upload_missing")
        self.public[name] = data
        self.check("publish_draft")
        self.assertEqual(self.recheck("publish_draft"), "publish_draft")
        self.release = release
        self.check()
        self.public.pop(name)
        self.assertEqual(self.check("upload_missing")["missing"], [name])

    def test_every_historical_command_precedes_its_own_checkpoint(self):
        self.add_checkpoint()
        self.add_checkpoint()
        for run, command in [(51, "shipper publish"), (52, "shipper resume")]:
            job = self.api_data[f"runs/{run}/attempts/1/jobs?per_page=100"]["jobs"][0]
            steps = job["steps"]
            action = next(s for s in steps if s["name"] == command)
            upload = steps[-2]
            with patch.dict(action, conclusion="failure"):
                self.check()  # A real interrupted producer can precede recovery.
            for change in (dict(status="in_progress"), dict(conclusion="skipped"),
                           dict(number=upload["number"]), dict(completed_at=FUTURE)):
                with self.subTest(run=run, change=change), patch.dict(action, change):
                    self.refuse("invocation|order")
            with patch.dict(job, steps=[s for s in steps if s != action]):
                self.refuse("missing or ambiguous")
            with patch.dict(job, steps=[*steps, action]):
                self.refuse("missing or ambiguous")
            with patch.dict(steps[0], number=steps[-1]["number"]):
                self.refuse("order")
            with patch.dict(steps[-1], number=upload["number"]):
                self.refuse("order")

    def test_immutable_dispatch_ref_and_definition(self):
        self.add_checkpoint()
        self.check()
        self.prep["object"] = dict(type="tag", sha="d" * 40)
        with patch.dict(os.environ, WORKFLOW_REF="refs/tags/" + PREP):
            self.check()
        self.prep["object"] = dict(type="commit", sha="d" * 40)
        self.refuse("workflow")
        self.prep["object"]["sha"] = SHA
        for change in (dict(WORKFLOW_REF="main"), dict(WORKFLOW_SHA="d" * 40), dict(WORKFLOW_REF="refs/heads/main")):
            with patch.dict(os.environ, change):
                self.refuse("workflow")
        for run in ("runs/52", "runs/20"):
            with patch.dict(self.api_data[run], head_branch="main"):
                self.refuse("producer|workflow")
        self.manifest["dispatch"]["workflow_ref"] = f"{f.REPO}/{f.binary['WORKFLOW']}@refs/heads/main"
        self.approve()
        self.refuse("workflow")

    def test_rerun_while_installing(self):
        for run in ("runs/51", "runs/20"):
            self.rerun = run
            with patch.dict(self.api_data[run]):
                self.refuse("producer|binary dispatch")
        self.add_checkpoint()
        self.rerun = "runs/52"
        self.refuse("producer")

    def test_direct_sha_dispatch_only_for_that_exact_commit(self):
        self.add_checkpoint()
        os.environ["WORKFLOW_REF"] = SHA
        self.manifest["dispatch"]["workflow_ref"] = f"{f.REPO}/{f.binary['WORKFLOW']}@{SHA}"
        self.approve()
        self.api_data["runs/20"]["head_branch"] = SHA
        self.api_data["runs/52"]["head_branch"] = None
        self.check()
        self.api_data["runs/52"]["head_branch"] = "main"
        self.refuse("producer")
        self.api_data["runs/52"]["head_branch"] = SHA
        self.manifest["dispatch"]["workflow_ref"] = f"{f.REPO}/{f.binary['WORKFLOW']}@" + "d" * 40
        self.approve()
        self.refuse("workflow")

    def test_recheck_requires_unexpired_authority_and_public_checksums(self):
        self.public.popitem()
        self.check("upload_missing")
        self.errors = {"yanked"}
        with self.assertRaisesRegex(ValueError, "yanked"):
            self.recheck("upload_missing")
        self.errors.clear()
        self.manifest["bundles"][f.binary["SUMMARY"]]["expires_at"] = PAST
        self.approve()
        (self.output / "assets" / f.binary["MANIFEST"]).write_bytes(f.encoded(self.manifest))
        with self.assertRaisesRegex(ValueError, "expired"):
            self.recheck("upload_missing")

    def test_upload_recheck_preserves_draft_visibility(self):
        self.public.popitem()
        for draft in (True, False):
            self.release["draft"] = draft
            self.check("upload_missing")
            self.assertEqual(self.recheck("upload_missing"), "upload_missing")
            self.release["draft"] = not draft
            with self.assertRaisesRegex(ValueError, "release changed"):
                self.recheck("upload_missing")

    def test_late_public_drift_prevents_a_report_and_recheck(self):
        for error in ("yank during install", "change during install", "yank during download"):
            self.errors = {error}
            self.refuse("missing or yanked|public versions changed")
        self.errors.clear()
        self.index_reads = 0
        self.check()
        self.assertEqual(self.index_reads, 26)
        self.errors.add("yank during download")
        with self.assertRaisesRegex(ValueError, "missing or yanked"):
            self.recheck("complete")

    def test_recheck_binds_live_draft_reviewed_report_and_approved_files(self):
        self.release["draft"] = True
        self.check("publish_draft")
        with self.assertRaisesRegex(ValueError, "operation"):
            self.recheck("upload_missing")
        with patch.dict(self.release, id=501), self.assertRaisesRegex(ValueError, "release changed"):
            self.recheck("publish_draft")
        with patch.dict(self.api_data["runs/51"], run_attempt=2), self.assertRaisesRegex(ValueError, "producer"):
            self.recheck("publish_draft")
        with patch.dict(os.environ, APPROVED_BINARY_SET=""), self.assertRaisesRegex(ValueError, "approval"):
            self.recheck("publish_draft")
        path = self.output / "assets" / next(iter(self.assets))
        path.write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "staged"):
            self.recheck("publish_draft")
        path.write_bytes(self.assets[path.name])
        self.assertEqual(f.digest(self.report.read_bytes()), self.reviewed)
        self.report.write_bytes(self.report.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "report"):
            self.recheck("publish_draft")

    def test_refuse_conflicts_instead_of_replacing(self):
        with self.assertRaisesRegex(ValueError, "recorded tag object"):
            f.verify(self.checkpoints, self.root / "bad-tag", "d" * 40)
        self.tag_sha = "f" * 40
        self.refuse("tag does not point")
        self.tag_sha = SHA
        self.release["body"] = "unreviewed"
        self.refuse("existing release")
        self.release["body"] = self.notes
        self.public[next(iter(self.assets))] = b"changed"
        self.refuse("asset differs")

    def test_insufficient_visibility_or_changing_assets(self):
        self.errors = {"no drafts"}
        self.refuse("see drafts")
        self.errors = {"changed"}
        self.refuse("release changed")

    def test_expired_or_substituted_approved_bytes(self):
        self.manifest["bundles"][f.binary["SUMMARY"]]["expires_at"] = PAST
        self.refuse("manifest differs")
        self.approve()
        self.refuse("expired")

    def test_actual_release_state_tar_is_checked_by_contents(self):
        def bundle():
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
                for name, data in self.files.items():
                    member = tarfile.TarInfo(f.STATE + "/" + name)
                    member.size = len(data)
                    tar.addfile(member, io.BytesIO(data))
            return buffer.getvalue()
        self.public[f.PUBLIC_STATE] = bundle()
        self.check()
        self.files["events.jsonl"] = b"wrong checkpoint"
        self.public[f.PUBLIC_STATE] = bundle()
        self.refuse("public state differs")

    def test_reject_stale_missing_and_wrong_producer(self):
        old = self.checkpoints.copy()
        self.add_checkpoint()
        complete = self.checkpoints
        self.checkpoints = old
        self.refuse("newest")
        self.checkpoints = complete
        self.api_data["runs/52"]["run_attempt"] = 2
        self.refuse("producer")
        self.api_data["runs/52"]["run_attempt"] = 1
        self.rows[-1]["expired"] = True
        self.refuse("expired")

    def test_duplicate_and_incomplete_listings(self):
        self.rows.append(self.rows[0])
        self.refuse("duplicate")
        self.rows.pop()
        self.add_checkpoint()
        self.rows[0]["created_at"] = self.rows[1]["created_at"]
        self.refuse("ambiguous")

    def test_recompute_predecessor_advice(self):
        self.add_checkpoint()
        self.recovery_status["outcome"]["status"] = "ambiguous"
        self.refuse("predecessor advice mismatch")
        self.recovery_status["outcome"]["safe_to_resume"]["value"] = False
        self.refuse("unsafe predecessor advice")

    def test_resume_requires_fresh_bound_evidence_even_with_new_archive_digest(self):
        self.add_checkpoint()
        name = "recovery-52.json"
        original = self.files.pop(name)
        self.pack()
        self.refuse("missing recovery assessment")
        for field in ("checkpoint", "auth", "predecessor", "run_id"):
            altered = f.decode(original)
            altered[field] = "other"
            self.files[name] = f.encoded(altered)
            self.pack()
            self.refuse("binding mismatch")
        for key in f.recovery["FRESH"]:
            altered = f.decode(original)
            del altered["assessment"][key]
            self.files[name] = f.encoded(altered)
            self.pack()
            self.refuse("incomplete recovery assessment")
        self.files[name] = original
        self.pack()
        self.errors.add("retained recovery assessment")
        self.refuse("retained recovery assessment")

    def test_checkpoint_and_history_must_match(self):
        self.add_checkpoint()
        self.api_data["artifacts/62/zip"] += b"altered"
        self.refuse("checkpoint download")
        self.files["events.jsonl"] = b"only the suffix"
        self.pack()
        self.refuse("resume lost")
        self.files["events.jsonl"] = b"{}\n{}\n"
        self.files["state.json"] = f.encoded(dict(plan_id=self.plan["plan_id"], packages={"shipper": dict(attempts=0)}))
        self.pack()
        self.refuse("attempts")
        self.files["../state.json"] = b"unexpected"
        self.pack()
        self.refuse("unexpected checkpoint member")

    def test_authority_policy_survives_manifest_and_checkpoint_transfer(self):
        field = "preflight_authority_policy"
        for policy in ("require_proven", "public_owners_unverified"):
            os.environ["APPROVED_PREFLIGHT_AUTHORITY"] = policy
            self.identity[field] = policy
            self.rows.clear()
            self.checkpoints.clear()
            self.add_checkpoint()
            self.add_checkpoint()
            self.approve()
            self.check()
            original = self.files["release-identity.json"]
            for change in (None, "require_proven" if policy != "require_proven" else "public_owners_unverified"):
                altered = dict(self.identity)
                if change is None:
                    del altered[field]
                else:
                    altered[field] = change
                with patch.dict(self.manifest, identity=altered):
                    self.approve()
                    self.refuse("reviewed release identity")
                self.approve()
                self.files["release-identity.json"] = f.encoded(dict(altered, tag=TAG_NAME, tag_object=TAG))
                self.pack()
                self.refuse("retained approval")
                self.files["release-identity.json"] = original
                self.pack()
            self.files["release-identity.json"] = b'{"preflight_authority_policy":"require_proven",' + original[1:]
            self.pack()
            self.refuse("duplicate JSON fields")

    def test_each_checkpoint_requires_the_recorded_tag_object(self):
        self.assertNotIn("tag_object", self.identity)
        self.check()
        for resume in (False, True):
            if resume:
                self.add_checkpoint()
            original = self.files["release-identity.json"]
            for value in (None, SHA, "d" * 40):
                retained = f.decode(original)
                if value is None:
                    del retained["tag_object"]
                else:
                    retained["tag_object"] = value
                self.files["release-identity.json"] = f.encoded(retained)
                self.pack()
                self.refuse("retained approval")
            self.files["release-identity.json"] = original
            self.pack()
            self.check()

    def test_wrong_identity_or_auth_and_missing_receipt(self):
        self.add_checkpoint()
        self.files["release-identity.json"] = f.encoded(dict(self.identity, tag=TAG_NAME, tag_object=TAG, approved_tree="d" * 40))
        self.pack()
        self.refuse("retained approval")
        self.files["release-identity.json"] = f.encoded(dict(self.identity, tag=TAG_NAME, tag_object=TAG))
        auth = self.files["auth-evidence.json"]
        self.files["auth-evidence.json"] = auth.replace(b"trusted_publishing", b"fallback_secret")
        self.pack()
        self.refuse("authentication")
        self.files["auth-evidence.json"] = auth
        self.files.pop("receipt.json")
        self.pack()
        self.refuse("no final receipt")

    def test_no_release_without_full_plan_success(self):
        for change in (dict(status="interrupted"), dict(status="evidence_disagreement"),
                       dict(plan_id="a" * 64), dict(execution_result="partial_failure")):
            with patch.dict(self.outcome, change):
                self.refuse("full-plan")
        self.assertNotIn("public download", self.calls)
        self.api_data["runs/51/attempts/1/jobs?per_page=100"]["jobs"][0]["steps"][1]["conclusion"] = "failure"
        self.refuse("invocation")

    def test_auth_must_match_mint_and_fallback_for_each_posture(self):
        for posture in ("trusted_publishing", "fallback_secret"):
            os.environ["APPROVED_AUTH_POSTURE"] = posture
            self.identity["auth_posture"] = posture
            self.approve()
            self.rows.clear()
            self.checkpoints.clear()
            self.add_checkpoint()
            self.add_checkpoint()
            self.check()
            original = self.files["auth-evidence.json"]
            for key, change in (("auth_action", None), ("fallback", None), ("auth_action", dict(name="unknown")),
                                ("auth_action", dict(outcome="skipped")), ("auth_action", dict(token_minted=1)),
                                ("auth_action", dict(token_minted=posture == "fallback_secret")),
                                ("fallback", dict(used=posture == "trusted_publishing")),
                                ("fallback", dict(configured="false")),
                                (("fallback", dict(configured=False)) if posture == "fallback_secret"
                                 else ("auth_action", dict(outcome="failure")))):
                auth = f.decode(original)
                if change is None:
                    del auth[key]
                else:
                    auth[key].update(change)
                self.files["auth-evidence.json"] = f.encoded(auth)
                self.pack()
                self.refuse("authentication")

    def test_root_or_other_help_is_not_a_subcommand_smoke(self):
        for error in ("root help", "other help"):
            self.errors = {error}
            self.refuse("unexpected help")

    def test_recompute_ordered_plan_and_edges_without_binding_checkout_paths(self):
        def update(plan):
            self.files["plan.txt"] = f.encoded(plan)
            self.files["preflight.json"] = f.encoded(dict(plan_id=plan["plan_id"], packages=plan["packages"]))
            self.pack()
        plan = f.decode(self.files["plan.txt"])
        plan["workspace_root"] = "/other/checkout"
        plan["packages"][0]["manifest_path"] = "/other/checkout/crates/shipper/Cargo.toml"
        update(plan)
        self.check()
        first, last = plan["packages"][0], plan["packages"][-1]
        plan["packages"][0], plan["packages"][-1] = last, first
        first["order"], last["order"] = last["order"], first["order"]
        update(plan)
        self.refuse("approved plan")
        plan = f.decode(f.encoded(self.plan))
        plan["packages"][-1]["dependencies"] = ["shipper@0.5.0"]
        update(plan)
        self.refuse("approved plan")

    def test_missing_yanked_and_resolution_errors_stop_before_install(self):
        for error in ("missing", "yanked", "resolution"):
            self.errors = {error}
            self.refuse("missing or yanked|dependency resolution")
            self.assertNotIn("clean public install", self.calls)

    def test_failed_preflight_install_or_help_never_reaches_assets(self):
        for label in ("retained release preflight", "clean public install", "installed resume help"):
            self.errors = {label}
            self.refuse(label)
        self.assertNotIn("public version", self.calls[:self.calls.index("clean public install")])

    def test_check_producer_step_contract(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.add_checkpoint()
        for key, page in self.api_data.items():
            if "/jobs?" in key:
                job = page["jobs"][0]
                for item in [job, *job["steps"]]:
                    self.assertIn("name: " + item["name"] + "\n", workflow)


class Runbook(unittest.TestCase):
    def test_reviewed_operation_only(self):
        text = (ROOT / "docs/release-runbook.md").read_text().split("### Complete only the missing operation")[1]
        block = 'args=(--checkpoint reviewed)\n' + text.split("```bash\n", 1)[1].split("```", 1)[0]
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            # Only fixture programs and these local text utilities are in PATH.
            bash = shutil.which("bash")
            for tool in ("jq", "cut", "sha256sum"):
                if tool == "sha256sum" and not shutil.which(tool):
                    (root / tool).write_text(f"#!{bash}\nexec {shutil.which('shasum')} -a 256 \"$@\"\n")
                    (root / tool).chmod(0o700)
                else:
                    (root / tool).symlink_to(shutil.which(tool))
            (root / "gh").write_text(f'#!{bash}\nprintf "%s\\n" "$*" >> "$CALLS"\n')
            (root / "gh").chmod(0o700)
            (root / "python3").write_text(
                f'#!{bash}\n'
                '[[ "$*" == "-IB scripts/release/verify_finalization.py --tag-oid $RELEASE_TAG_OID '
                '--output $pass/result --checkpoint reviewed --recheck $REVIEWED_REPORT_SHA256 '
                '--operation $REVIEWED_OPERATION" ]] && [[ "$CURRENT" == yes ]]\n')
            (root / "python3").chmod(0o700)
            calls = root / "calls"
            report = root / "result/finalization.json"
            name = "shipper-test.tar.gz"
            asset = root / "result/assets" / name
            asset.parent.mkdir(parents=True)
            asset.write_bytes(b"fixture")
            notes = (ROOT / f"RELEASE_NOTES_{TAG_NAME}.md").read_bytes()
            for operation, expected in (("create_draft", "release create"), ("upload_missing", "release upload"),
                                        ("publish_draft", "api"), ("complete", ""), ("unexpected", "")):
                report.write_text(json.dumps(dict(release=dict(operation=operation, missing=[name], release_id=500), tag_oid=TAG,
                                                  identity=dict(approved_sha=SHA), notes_sha256=f.digest(notes),
                                                  reviewed_assets={name: f.digest(b"fixture")})))
                env = dict(PATH=temp, CALLS=str(calls), APPROVED_VERSION=VERSION, APPROVED_SHA=SHA,
                           REVIEWED_OPERATION=operation, RELEASE_TAG_OID=TAG)
                env["pass"] = temp
                for conflict in (None, "operation", "stale", "digest"):
                    calls.write_text("")
                    env["CURRENT"] = "no" if conflict == "stale" else "yes"
                    env["REVIEWED_REPORT_SHA256"] = "0" * 64 if conflict == "digest" else f.digest(report.read_bytes())
                    env["REVIEWED_OPERATION"] = "wrong" if conflict == "operation" else operation
                    result = subprocess.run([bash, "--noprofile", "--norc", "-c", block], cwd=ROOT, env=env, capture_output=True)
                    actual = calls.read_text()
                    if conflict or operation == "unexpected":
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(actual)
                        continue
                    self.assertEqual(result.returncode, 0, result.stderr)
                    if not expected:
                        self.assertFalse(actual)
                        continue
                    self.assertEqual(len(actual.splitlines()), 1)
                    if operation == "publish_draft":
                        self.assertEqual(actual.strip(), f"api --method PATCH repos/{f.REPO}/releases/500 -F draft=false")
                        continue
                    self.assertTrue(actual.startswith(f"{expected} {TAG_NAME} --repo {f.REPO} "))
                    self.assertNotIn("--clobber", actual)
                    if operation == "create_draft":
                        self.assertIn("--verify-tag --draft", actual)
                    elif operation == "upload_missing":
                        self.assertTrue(actual.rstrip().endswith(str(asset)))


if __name__ == "__main__":
    unittest.main()
