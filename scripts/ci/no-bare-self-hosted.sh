#!/usr/bin/env bash
set -euo pipefail

# Check every workflow, including dormant jobs and the release matrix.
exec python3 scripts/ci/check-source-guards.py runners --test
