#!/usr/bin/env bash
# Build entirely on Gnomon. Both checkouts stay untouched. Use git archive so
# the runner can test its exact signed commit before publishing it.
set -euo pipefail
case ${3-} in
    '') mode=camera ;;
    --desktop) mode=desktop ;;
    --staged-desktop) mode=staged-desktop ;;
    --continuity-desktop) mode=continuity-desktop ;;
    --gop) mode=gop ;;
    --matched) mode=matched ;;
    --continuity) mode=continuity ;;
    *) echo "expected --staged-desktop, --desktop, --continuity-desktop, --matched, --continuity, --gop or no mode" >&2; exit 2 ;;
esac
git -C "$1" archive "$2" | ssh -o BatchMode=yes -o ConnectTimeout=10 gnomon "mode=$mode" '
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
    if [[ $mode == desktop || $mode == continuity || $mode == continuity-desktop || $mode == staged-desktop ]]; then
        git -C "$tmp/source" apply "$tmp/source/tests/lib/gnomon-initrd.patch"
    fi
    if [[ $mode == matched || $mode == continuity ]]; then
        git apply "$tmp/source/tests/lib/gnomon-matched.patch"
        if [[ $mode == continuity ]]; then
            git apply "$tmp/source/tests/lib/gnomon-live.patch"
        fi
    elif [[ $mode == gop ]]; then
        git apply "$tmp/source/tests/lib/gnomon-gop.patch"
    elif [[ $mode == desktop || $mode == continuity-desktop || $mode == staged-desktop ]]; then
        git apply "$tmp/source/tests/lib/desktop.patch"
        if [[ $mode == continuity-desktop || $mode == staged-desktop ]]; then
            git apply "$tmp/source/tests/lib/gnomon-live-desktop.patch"
        fi
        if [[ $mode == staged-desktop ]]; then
            git apply "$tmp/source/tests/lib/gnomon-staged-desktop.patch"
        fi
        extra+=(.#labSystems.gnomon.halmasuit-production.config.services.halmasuit.niriSession.package)
        # The desktop runner records the host revision alongside the two store paths.
        echo "$host_rev"
    fi
    nix build --no-link --print-out-paths --override-input halmasuit "path:$tmp/source" \
        .#labSystems.gnomon.halmasuit-production.config.system.build.toplevel \
        .#labSystems.gnomon.halmasuit-production.config.system.build.uki "${extra[@]}" > "$tmp/paths"
    if [[ $mode == desktop || $mode == continuity-desktop || $mode == staged-desktop ]]; then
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
