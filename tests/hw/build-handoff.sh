#!/usr/bin/env bash
# Build entirely on Gnomon. Both checkouts stay untouched. Use git archive so
# the runner can test its exact signed commit before publishing it.
set -euo pipefail
case ${3-} in
    '') desktop=0 ;;
    --desktop) desktop=1 ;;
    *) echo "expected --desktop or no mode" >&2; exit 2 ;;
esac
git -C "$1" archive "$2" | ssh -o BatchMode=yes -o ConnectTimeout=10 gnomon "desktop=$desktop" '
    set -euo pipefail
    tmp=$(mktemp -d)
    trap "rm -rf -- \"$tmp\"" EXIT
    mkdir "$tmp/source" "$tmp/host"
    tar -xf - -C "$tmp/source"
    host_rev=$(git -C "$HOME/nix-config" rev-parse HEAD)
    git -C "$HOME/nix-config" archive "$host_rev" | tar -xf - -C "$tmp/host"
    cd "$tmp/host"
    git apply "$tmp/source/tests/lib/gnomon-handoff.patch"
    extra=()
    if [[ $desktop == 1 ]]; then
        git apply "$tmp/source/tests/lib/desktop.patch"
        extra+=(.#labSystems.gnomon.halmasuit-production.config.services.halmasuit.niriSession.package)
        # The desktop runner records the host revision alongside the two store paths.
        echo "$host_rev"
    fi
    nix build --no-link --print-out-paths --override-input halmasuit "path:$tmp/source" \
        .#labSystems.gnomon.halmasuit-production.config.system.build.toplevel \
        .#labSystems.gnomon.halmasuit-production.config.system.build.uki "${extra[@]}" > "$tmp/paths"
    if [[ $desktop == 1 ]]; then
        # Resolve includes relative to the live config on the host. Private
        # fragments must stay out of store paths and remote build logs.
        hosted=$(sed -n "3p" "$tmp/paths")
        test -x "$hosted/bin/niri"
        if ! "$hosted/bin/niri" validate > "$tmp/validate.log" 2>&1; then
            echo "Hosted niri rejected the login config. Check locally with $hosted/bin/niri validate" >&2
            exit 1
        fi
    fi
    head -n 2 "$tmp/paths"
'
