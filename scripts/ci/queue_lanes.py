"""Select hosted jobs for one verified PR. Never emit source paths or raw labels."""

from fnmatch import fnmatchcase
import re

from queue_proof import require


CARGO = ("Cargo.toml", "Cargo.lock")
GUARDS = ("scripts/ci/no-bare-self-hosted.sh", "scripts/ci/check-source-guards.py")
PATHS = {
    "architecture": (*GUARDS, "crates/shipper-core/src/*", "crates/shipper/src/*",
                     ".github/workflows/architecture-guard.yml"),
    "workflows": (*GUARDS, ".github/workflows/*", ".github/actionlint.y*ml", ".github/jactionlint.*",
                  ".github/dependabot.*", "action.yml", "action.yaml", "*/action.yml", "*/action.yaml",
                  "xtask/tests/routed_draft_admission.rs", "xtask/tests/runner_guard_routing.rs",
                  "scripts/ci/*queue_*.py"),
    "fuzz": (*CARGO, "rust-toolchain.toml", ".cargo/*", "crates/*", "fuzz/*",
             "scripts/ci/*fuzz_campaign.py", ".github/workflows/fuzz.yml"),
    "interrupt": (".github/workflows/live-runner-interruption-rehearsal.yml",
                  "scripts/ci/check-live-interruption-routing.py", "scripts/ci/check-full-ci-hosted.py",
                  "crates/shipper-cli/tests/e2e_rehearse.rs", "crates/shipper-core/src/engine/*",
                  "crates/shipper-core/src/state/*"),
    "coverage": (*CARGO, "crates/*", ".github/workflows/coverage.yml", "codecov.yml"),
    "ripr": (*CARGO, "crates/*", "xtask/*", "ripr.toml", "policy/ripr-suppressions.toml",
             ".github/workflows/ripr.yml"),
}
LABELS = {"coverage", "full-ci", "mutation"}


def triggers(text):
    """Accept the repository's explicit block layout, failing on ambiguous events."""
    roots, events = set(), {}
    reading, current = False, None
    for raw in text.splitlines():
        line = raw.rstrip()
        if not line or line.lstrip().startswith("#"):
            continue
        if not line.startswith(" "):
            # End the previous block on every dedent, including quoted keys.
            key = re.fullmatch(r"([a-z][a-z-]*):(?: .*)?", line)
            require(key and key[1] not in roots, "unsupported or duplicate workflow field")
            roots.add(key[1])
            reading = key[1] == "on"
            require(not reading or line == "on:", "expected an explicit event block")
        elif reading:
            if line.startswith("    "):
                require(current, "missing workflow event")
                events[current].append(line)
            else:
                match = re.fullmatch(r"  ([a-z_]+):", line)
                require(match and match[1] not in events, "unsupported or duplicate event")
                current = match[1]
                events[current] = []
    require(events, "no workflow events")
    return {name: "\n".join(body) for name, body in events.items()}


def selected(paths):
    # fnmatchcase treats '/' as ordinary text, so a suffix '*' includes subdirectories.
    jobs = set()
    for path in paths:
        for job, patterns in PATHS.items():
            if job == "fuzz" and path.startswith(("crates/shipper-cli/src/", "crates/shipper-cli/tests/")):
                continue
            if any(fnmatchcase(path, pattern) for pattern in patterns):
                jobs.add(job)
    return sorted(jobs)


def plan(pr, repo):
    labels = pr["labels"]
    require(labels["pageInfo"]["hasNextPage"] is False, "incomplete label inventory")
    enabled = LABELS.intersection(item["name"].casefold() for item in labels["nodes"])
    count = pr["changedFiles"]
    require(type(count) is int and count >= 0, "unknown change count")
    # GitHub's list-files endpoint stops at 3,000. Never silently omit a lane.
    if count > 3_000:
        return dict(lanes=sorted(PATHS), labels=sorted(enabled))
    files = []
    for page in range(1, (count + 99) // 100 + 1):
        files.extend(repo(f"pulls/{pr['number']}/files?per_page=100&page={page}"))
    paths = {item["filename"] for item in files}
    require(len(paths) == len(files) == count, "incomplete or repeated file inventory")
    paths.update(item["previous_filename"] for item in files if "previous_filename" in item)
    return dict(lanes=selected(paths), labels=sorted(enabled))
