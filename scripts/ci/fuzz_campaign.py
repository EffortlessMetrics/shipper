"""Plan, run and check bounded cargo-fuzz campaigns on GitHub-hosted Linux."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time


# Every entry owns at least one reproducible, non-secret starting input.
STAMP = "2026-01-01T00:00:00Z"
REGISTRY = {"name": "crates-io", "api_base": "https://crates.io"}
STATE = json.dumps(dict(state_version="shipper.state.v1", plan_id="demo", registry=REGISTRY,
                        created_at=STAMP, updated_at=STAMP, packages={})).encode()
RECEIPT = json.dumps(dict(receipt_version="shipper.receipt.v2", plan_id="demo", registry=REGISTRY,
                          started_at=STAMP, finished_at=STAMP, packages=[], event_log_path="events",
                          environment=dict(shipper_version="test", os="linux", arch="x86_64"))).encode()
PLAN = json.dumps(dict(plan_version="shipper.plan.v1", plan_id="demo", created_at=STAMP,
                       registry=REGISTRY, packages=[], dependencies={})).encode()
PREFLIGHT = json.dumps(dict(plan_id="demo", token_detected=False, finishability="not_proven",
                            packages=[], timestamp=STAMP)).encode()
EVENT = json.dumps(dict(timestamp=STAMP, event_type=dict(type="execution_started"),
                        package="demo@1.0.0")).encode()
CONFIG = b"[retry]\nmax_attempts = 6\n"
# Two Arbitrary packages with empty name/version hints, then an edge and end markers.
WORKSPACE = b"\x01\x01\x00\x00\x01\x00\x00\x00\x01\x01\x00\x00"

CORE = {
    "load_state": [STATE],
    "resolve_token": [b'[registry]\ntoken = "fixture"\n'],
    "encrypt_decrypt": [b"synthetic state"],
    "retry_strategy": [bytes(range(22))],
    "types_serialization": [STATE, RECEIPT, PREFLIGHT],
    "redact_output": [b"CARGO_REGISTRY_TOKEN=fixture\nok"],
}
# UTC Monday through Sunday. Keep cost and coverage explicit when adding a target.
ROTATION = (
    {
        "auth_token_resolve": [b'test\0[registries.test]\ntoken = "fixture"\n'],
        "cargo_failure_classifier": [b"\x01\x41\x00HTTP 429"],
        "output_sanitizer": [b"CARGO_REGISTRY_TOKEN=zzzzzzz\nCARGO_REGISTRY_TOKEN"],
        "git_context": [b'{"commit":"abcdef0123","dirty":true}'],
    },
    {
        "config_deserialize": [CONFIG, b"{}"],
        "config_parse": [CONFIG],
        "config_parser": [CONFIG],
        "config_runtime_adapter": [bytes(range(50))],
    },
    {
        "plan_builder": [WORKSPACE + PLAN],
        "plan_levels": [b"\x01\x00\x01\x01\x00"],
        "release_levels": [b"\x02\x01\x01\x00\x00"],
        "engine_parallel_chunks": [b"\x02\x01a\x01b\x01c\x00"],
    },
    {
        "state_load": [STATE],
        "execution_state_deserialize": [STATE],
        "execution_core": [b"\x01a\x00\x01b\x00\x01\x01"],
        "event_log_roundtrip": [EVENT, bytes(range(7, 16))],
    },
    {
        "receipt_deserialize": [RECEIPT],
        "receipt_load": [RECEIPT],
        "schema_version": [b"shipper.receipt.v1"],
    },
    {
        "duration_parse": [b"1m 3s"],
        "duration_codec": [b"1h 2m 3s"],
        "sparse_index": [b'a"\x01\x01', b"a\n\x01\x01", b"x\\\x01\x01"],
    },
    {
        "plan_ordering": [WORKSPACE],
        "webhook_payload": [b'{"message":"demo","success":true}', "é".encode()],
        "webhook_payload_construct": [b"example\x001.0.0\x00crates-io"],
    },
)
SEEDS = {name: seeds for group in (CORE, *ROTATION) for name, seeds in group.items()}
WORKERS = 3


def inventory():
    raw = subprocess.check_output(["cargo", "metadata", "--manifest-path", "fuzz/Cargo.toml",
                                   "--no-deps", "--format-version", "1"])
    declared = {t["name"] for p in json.loads(raw)["packages"] if p["name"] == "shipper-fuzz"
                for t in p["targets"] if "bin" in t["kind"]}
    if declared != SEEDS.keys():
        raise ValueError(f"reconcile manifest and fuzz cadence: {sorted(declared ^ SEEDS.keys())}")


def plan(request, duration, day):
    request = request.strip()
    if request == "nightly":
        budgets = {**dict.fromkeys(CORE, 180), **dict.fromkeys(ROTATION[day], 90)}
    else:
        names = {"all": CORE, "inventory": SEEDS}.get(request, [n.strip() for n in request.split(",")])
        if any(name not in SEEDS for name in names):
            raise ValueError("select all, inventory, nightly or comma-separated manifest target names")
        budgets = dict.fromkeys(names, 300)
    if duration:
        if not re.fullmatch("[1-9][0-9]{0,4}", duration):
            raise ValueError("duration must be a positive integer in seconds")
        budgets = dict.fromkeys(budgets, int(duration))
    batches = [dict(list(budgets.items())[i::WORKERS]) for i in range(min(WORKERS, len(budgets)))]
    if max(sum(batch.values()) for batch in batches) > 5 * 3600:
        raise ValueError("allow at most five hours of fuzzing per worker plus build and upload time")
    return batches


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_stats(log, budget):
    # A successful compiler or a replay of fixed inputs cannot produce this footer.
    done = re.findall(r"^Done (\d+) runs in (\d+) second\(s\)$", log, re.M)
    units = re.findall(r"^stat::number_of_executed_units:\s*(\d+)$", log, re.M)
    final = re.findall(r"^#(\d+)\s+DONE\s+cov:\s*(\d+)", log, re.M)
    if len(done) != 1 or len(final) != 1 or units != [done[0][0]] or final[0][0] != done[0][0]:
        raise ValueError("missing or inconsistent libFuzzer final counters")
    count, seconds = map(int, done[0])
    coverage = int(final[0][1])
    if count < 1 or coverage < 1 or seconds < budget:
        raise ValueError("empty or short libFuzzer campaign")
    return dict(executions=count, seconds=seconds, coverage=coverage)


def evidence(directory, name, budget):
    corpus = directory / "corpus"
    for i, seed in enumerate(SEEDS[name]):
        if (corpus / f"seed-{i}").read_bytes() != seed:
            raise ValueError(f"{name}: changed seed {i}")
    files = {p.name: sha(p.read_bytes()) for p in sorted(corpus.iterdir())}
    log = (directory / "fuzz.log").read_bytes()
    text = log.decode(errors="replace")
    crashes = directory / "crashes"
    if crashes.exists() and any(crashes.iterdir()):
        raise ValueError(f"{name}: crash input retained, inspect the artifact")
    if "Test unit written to " in text:
        raise ValueError(f"{name}: crash reported but reproducer missing")
    return dict(target=name, budget=budget, seeds=len(SEEDS[name]), corpus=len(files),
                corpus_sha256=sha(json.dumps(files).encode()), log_sha256=sha(log), crashes=[],
                **read_stats(text, budget))


def execute(directory, name, budget):
    corpus = directory / "corpus"
    crashes = directory / "crashes"
    corpus.mkdir(parents=True)
    crashes.mkdir()
    for i, seed in enumerate(SEEDS[name]):
        (corpus / f"seed-{i}").write_bytes(seed)
    command = ["cargo", "fuzz", "run", name, str(corpus), "--target", "x86_64-unknown-linux-gnu",
               "--", f"-max_total_time={budget}", "-print_final_stats=1", "-timeout=30",
               f"-artifact_prefix={crashes}/"]
    print(f"Running {name}, budget {budget}s", flush=True)
    start = time.monotonic()
    with (directory / "fuzz.log").open("wb") as log:
        result = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT)
    wall = round(time.monotonic() - start, 2)
    if result.returncode:
        raise ValueError(f"{name}: cargo fuzz exited {result.returncode}, inspect fuzz.log and crashes")
    row = evidence(directory, name, budget)
    if wall < budget:
        raise ValueError(f"{name}: process returned before its fuzz budget elapsed")
    print(f"Verified {name}: {row['executions']} runs in {row['seconds']}s", flush=True)
    return dict(**row, wall_seconds=wall)


def subject(slot):
    if os.environ.get("PLAN_ATTEMPT") != os.environ["GITHUB_RUN_ATTEMPT"]:
        raise ValueError("missing or stale planner attempt, re-run all jobs")
    return {"sha": os.environ["GITHUB_SHA"], "run": os.environ["GITHUB_RUN_ID"],
            "attempt": os.environ["GITHUB_RUN_ATTEMPT"], "slot": slot}


def run(root, batch, slot, lockfile=Path("fuzz/Cargo.lock")):
    identity = subject(slot)
    root.mkdir()
    tools = {key: subprocess.check_output(cmd, text=True).strip() for key, cmd in (
        ("rustc", ["rustc", "-Vv"]), ("cargo-fuzz", ["cargo", "fuzz", "--version"]))}
    report = dict(**identity, tools=tools, results={}, failures={})
    for name, budget in batch.items():
        try:
            report["results"][name] = execute(root / name, name, budget)
        except (OSError, ValueError) as error:
            report["failures"][name] = str(error)
            print(f"::error::{name} failed. See the worker artifact.")
        # Keep the separate workspace's resolved dependencies even on a crash.
        if lockfile.is_file():
            lock = lockfile.read_bytes()
            (root / "Cargo.lock").write_bytes(lock)
            if not lock or report.setdefault("lock_sha256", sha(lock)) != sha(lock):
                report["failures"][name] = "empty or changed fuzz lockfile"
        else:
            report["failures"].setdefault(name, "missing fuzz lockfile")
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    if report["failures"]:
        raise ValueError(f"failed targets: {', '.join(report['failures'])}")


def check(root, batches):
    if os.environ["COMPILE_RESULT"] != "success" or os.environ["FUZZ_RESULT"] != "success":
        raise ValueError("compile and every runtime worker must succeed")
    lines = ["## Fuzz results", "", "| Target | Budget (s) | Runs | Fuzz (s) | Wall (s) | Seeds → files |",
             "|---|---:|---:|---:|---:|---:|"]
    toolchains = set()
    for slot, batch in enumerate(batches):
        expected = subject(slot)
        directory = root / f"fuzz-{expected['attempt']}-{slot}"
        report = json.loads((directory / "report.json").read_text())
        if any(report[k] != v for k, v in expected.items()) or report["failures"]:
            raise ValueError(f"worker {slot}: wrong run, attempt, SHA, slot or failed targets")
        tools = report["tools"]
        lock = (directory / "Cargo.lock").read_bytes()
        if "nightly" not in tools["rustc"] or not tools["cargo-fuzz"] or not lock:
            raise ValueError(f"worker {slot}: missing toolchain evidence")
        if sha(lock) != report["lock_sha256"]:
            raise ValueError(f"worker {slot}: lockfile digest disagrees with report")
        toolchains.add((tools["rustc"], tools["cargo-fuzz"], sha(lock)))
        if len(toolchains) != 1:
            raise ValueError("workers used different compilers, cargo-fuzz versions or dependency locks")
        entries = {p.name for p in directory.iterdir()} - {"Cargo.lock", "report.json"}
        if entries != batch.keys() or report["results"].keys() != batch.keys():
            raise ValueError(f"worker {slot}: target list differs from plan")
        for name, budget in batch.items():
            row = report["results"][name].copy()
            wall = row.pop("wall_seconds")
            if not budget <= wall <= 6 * 3600 or row != evidence(directory / name, name, budget):
                raise ValueError(f"{name}: log or corpus disagrees with report")
            lines.append(f"| {name} | {budget} | {row['executions']} | {row['seconds']} | "
                         f"{wall} | {row['seeds']} → {row['corpus']} |")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("plan", "run", "check"))
    parser.add_argument("--targets", default=os.environ.get("REQUESTED_TARGETS", "nightly"))
    parser.add_argument("--duration", default=os.environ.get("REQUESTED_DURATION", ""))
    args = parser.parse_args()
    if args.mode == "plan":
        inventory()
        day = datetime.now(timezone.utc).weekday()
    else:
        # Pin the plan across midnight and rebuild it independently on each worker.
        day = int(os.environ["FUZZ_DAY"])
    batches = plan(args.targets, args.duration, day)
    if args.mode == "plan":
        print(json.dumps(batches, indent=2))
        if "GITHUB_OUTPUT" in os.environ:
            matrix = {"slot": list(range(len(batches)))}
            with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                print(f"matrix={json.dumps(matrix)}\nday={day}", file=output)
                print(f"attempt={os.environ['GITHUB_RUN_ATTEMPT']}", file=output)
        return
    root = Path(os.environ["RUNNER_TEMP"]) / "fuzz-evidence"
    if args.mode == "run":
        slot = int(os.environ["FUZZ_SLOT"])
        run(root, batches[slot], slot)
    else:
        summary = check(root, batches)
        print(summary)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
            output.write(summary)


if __name__ == "__main__":
    main()
