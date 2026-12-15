"""Validate one successful public registry response before release creation."""

from pathlib import Path
import runpy
import sys


proof = runpy.run_path(str(Path(__file__).with_name("verify_binary.py")))
decode = proof["decode"]
require = proof["require"]


def verify(source, crate, version, body):
    if source == "api":
        result = decode(body)
        require(isinstance(result, dict) and isinstance(result.get("version"), dict),
                "expected a crates.io version response")
        record = result["version"]
        require(record.get("crate") == crate and record.get("num") == version
                and record.get("yanked") is False, "missing, mismatched or yanked version")
        return

    require(source == "index", "unexpected registry source")
    matches = []
    for line in body.split("\n"):
        if not line.strip(" \t\r"):
            continue
        record = decode(line)
        require(isinstance(record, dict) and record.get("name") == crate
                and isinstance(record.get("vers"), str) and isinstance(record.get("yanked"), bool),
                "invalid or wrong-crate sparse index record")
        if record["vers"] == version:
            matches.append(record)
    require(len(matches) == 1 and matches[0]["yanked"] is False,
            "missing, duplicate or yanked version")


if __name__ == "__main__":
    source, crate, version = sys.argv[1:]
    try:
        verify(source, crate, version, sys.stdin.buffer.read().decode("utf-8"))
    except ValueError as error:
        sys.exit(f"::error::{source} did not confirm {crate}@{version}: {error}")
