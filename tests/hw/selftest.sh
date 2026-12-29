#!/usr/bin/env bash
set -euo pipefail

if (( $# )); then
    cd tests/hw
    exec python3 -B -m unittest "$@"
fi
exec python3 -B -m unittest discover -s tests/hw -t tests/hw -p 'test_*.py'
