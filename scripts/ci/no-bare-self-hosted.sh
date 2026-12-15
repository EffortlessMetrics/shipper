#!/usr/bin/env bash
set -euo pipefail

# Use the same interpreter as the route normalizer on both runner types.
exec python3 scripts/ci/check-source-guards.py runners --test
