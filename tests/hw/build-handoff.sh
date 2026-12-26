#!/usr/bin/env bash
# Build entirely on Gnomon. Both checkouts stay untouched. Use git archive so
# the runner can test its exact signed commit before publishing it.
set -euo pipefail
git -C "$1" archive "$2" | ssh -o BatchMode=yes -o ConnectTimeout=10 gnomon '
    set -euo pipefail
    tmp=$(mktemp -d)
    trap "rm -rf -- \"$tmp\"" EXIT
    mkdir "$tmp/source" "$tmp/host"
    tar -xf - -C "$tmp/source"
    git -C "$HOME/nix-config" archive HEAD | tar -xf - -C "$tmp/host"
    cd "$tmp/host"
    git apply "$tmp/source/tests/lib/gnomon-handoff.patch"
    nix build --no-link --print-out-paths --override-input halmasuit "path:$tmp/source" \
        .#labSystems.gnomon.halmasuit-production.config.system.build.toplevel \
        .#labSystems.gnomon.halmasuit-production.config.system.build.uki
'
