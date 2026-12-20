#!/usr/bin/env bash
set -euo pipefail

# Check every workflow, including dormant jobs and the release-only exception.
exec python3 scripts/ci/check-source-guards.py runners --test
