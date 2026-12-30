# halmasuit task runner. Every entry-point is here; CI calls the same recipes.
# `just check` is the canonical local gate.

# Default = list available recipes.
default:
    @just --list

# ── Top-level gates ─────────────────────────────────────────────────────────

# Full local CI gate. Run before every push.
check: lint r14-gate vis-selftest lab-selftest-check nvidia-egl-env-gate gnomon-lab-eval wallpaper-config rust-inputs test

# Fast path checks for the projected Cargo workspace and optional artifacts.
rust-inputs:
    python3 tests/rust-inputs.py
    nix eval .#lib.rustDeps.x86_64-linux.check

# Exercise the same edits through five real NixOS gates without booting.
vm-cache-check:
    python3 tests/rust-inputs.py --vm

wallpaper-config:
    nix build .#checks.x86_64-linux.{wallpaper-config,hexrain-bundles} -L --print-build-logs --no-link

# Pure Nix-eval structural gate: asserts the halmasuit module's
# nvidia branch produces the expected unit shape — env vars, the
# nvidia-devnodes ExecStartPre, AND that the devnodes script is in
# `boot.initrd.systemd.storePaths` (gen-383 regression class). Fast
# (~3s eval, no VM); see tests/halmasuit-nvidia-egl-env.nix for the
# full list of structural invariants under check.
nvidia-egl-env-gate:
    nix build .#checks.x86_64-linux.halmasuit-nvidia-egl-env -L --print-build-logs --no-link

# Pure Nix-eval structural gate for the gnomon lab module
# (nix/lab/module.nix, nixosModules.gnomon-lab): evaluates the module
# against a gnomon-like system with non-default option values and
# asserts every rescue setting (both boot-stage deadlines, the watchdog,
# panic reboot, Wake-on-LAN) is present and wired to its option. Builds
# no system closure; fast, no VM. See tests/gnomon-lab-eval.nix.
gnomon-lab-eval:
    nix build .#checks.x86_64-linux.gnomon-lab-eval -L --print-build-logs --no-link

# R14 epic close-gate (Amendment A9 fold-in, review G3/F3): the
# unprivileged compositor must never transitively link libpam. Exactly
# ONE workspace crate (`halmasuit-session`) links `pam-sys`; `halmasuit`
# with no features must show none. Structurally true today but
# previously unenforced — a future dep edit could regress the
# single-libpam-surface invariant silently. This makes it a hard gate.
r14-gate:
    #!/usr/bin/env bash
    set -euo pipefail
    if cargo tree -p halmasuit --no-default-features -e normal 2>/dev/null | grep -qw pam-sys; then
        echo "R14 VIOLATION (epic close-gate / Amendment A9 fold-in):"
        echo "  halmasuit transitively links pam-sys. The compositor must"
        echo "  hold NO libpam surface — only halmasuit-session may link it."
        cargo tree -p halmasuit --no-default-features -e normal 2>/dev/null | grep -n pam-sys || true
        exit 1
    fi
    echo "R14 close-gate OK: halmasuit (no features) links no pam-sys."

# Synthetic negative-stream proof for the no-flash invariant
# (`assert_no_flash_stream`, epic R3/R9). Runs the contract test in
# tests/lib/visual.py with NO VM/GPU: a clean frame-0-anchored stream
# must pass and every flaw class (incl. the frame-0-anchor
# strengthening — a frame_rendered preceding the wallpaper cff) must be
# rejected. A hard gate so the load-bearing assertion can never
# silently weaken.
vis-selftest:
    python3 tests/lib/visual.py

# Vermissian-side lab runner for gnomon. Runs the named experiments in
# order and stops at the first failure. Refuses while a graphical session
# is logged in on gnomon; never reboots without this command.
lab-run +experiments:
    python3 -B tests/hw/lab.py {{experiments}}

# Synthetic GOP survival checks. The VM uses TCG and one test-only UKI.
lab-gop-test:
    nix build --impure --no-link --builders "" -j 1 --cores 2 -L -f tests/hw/gop native

lab-gop-ovmf:
    nix build --impure --no-link --builders "" -j 1 --cores 2 -L -f tests/hw/gop ovmf

# OVMF only. Supply a 1024x768 BGR0 Hexrain still (design/nvidia-early-frame.md).
[positional-arguments]
lab-gop-frame frame:
    nix build --impure --no-link --builders "" -j 1 --cores 2 -L --argstr frame "$(realpath "$1")" -f tests/hw/gop ovmf

# Offline only. Replay boot import and first-flip decisions before and after lab patches.
[positional-arguments]
lab-nvidia-replay source="":
    bash tests/hw/nvidia-replay.sh "$1"

# Build the camera experiment on Gnomon without signing, installing or rebooting.
lab-build-handoff:
    bash tests/hw/build-handoff.sh . "$(git rev-parse HEAD)"

# Build the isolated DP-3 timing experiment on Gnomon, without installing it.
lab-build-matched:
    bash tests/hw/build-handoff.sh . "$(git rev-parse HEAD)" --matched

# Build the one-shot firmware dissolve and retained DP-3 image without installing it.
lab-build-continuity:
    bash tests/hw/build-handoff.sh . "$(git rev-parse HEAD)" --continuity

# Launches one halmasuit-lab EC2 box from this checkout's HEAD, checks its greeter boot against
# the ec2-greeter profile, and ends the box on every exit path. Pass --login to also log labuser
# in at the greeter and check the ec2-login profile. Refuses while a halmasuit-lab box is already
# listed. Pass --help for the ec2, ssh, and state-root options.
lab-ec2-run *args:
    python3 -B tests/hw/lab_ec2.py {{args}}

# Builds timeline.json on the power-on clock for one lab run directory and
# checks it against a profile (default baseline-greetd; pass --expect PROFILE).
[positional-arguments]
lab-timeline-check run *args:
    python3 -B tests/hw/timeline.py "$@"

# Align a film of the panel with a lab boot. Requires ffmpeg and ffprobe.
[positional-arguments]
lab-camera run video *args:
    python3 -B tests/hw/camera.py "$@"

# Render PNGs at [WIDTHxHEIGHT fit|stretch|center] [MS ...]. Defaults to firmware size.
[positional-arguments]
preview run shader out *args:
    #!/usr/bin/env bash
    set -euo pipefail
    export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    if [[ "$1" != --wallpaper-dma ]]; then export LIBGL_ALWAYS_SOFTWARE=1; fi
    exec cargo run --quiet -p halmasuit --bin halmasuit --features preview -- --preview "$@"

# Build the desktop bundle directly from this checkout.
hexrain-bundle:
    @nix build --no-link --print-out-paths .#hexrain

# Sample the compiled shader's tile angles without drawing any pixels.
test-hexrain-wave:
    #!/usr/bin/env bash
    set -euo pipefail
    bundle=$(just hexrain-bundle)
    python=$(nix build --impure --no-link --print-out-paths --expr \
        'let pkgs = (builtins.getFlake (toString ./.)).inputs.nixpkgs.legacyPackages.x86_64-linux;
         in pkgs.python3.withPackages (p: [ p.moderngl ])')
    export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    native=$(nix build --no-link --print-out-paths .#hexrain-native)
    "$python/bin/python" -B design/hexrain/test_wave.py "$bundle" "$native"

# Two 1440p heads. Sample one three-second turn or the settled desktop.
[positional-arguments]
profile-hexrain mode='boot' pairs='30' rounds='3' bundle='':
    #!/usr/bin/env bash
    set -euo pipefail
    bundle=$4
    if [[ -z "$bundle" ]]; then bundle=$(just hexrain-bundle); fi
    export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    exec cargo run --quiet --locked -p halmasuit --features preview --bin halmasuit -- \
        --preview --profile "$bundle" "$2" "$3" "$1"

# Two offscreen 1440p heads, fixed work per sample. See tests/hw/wallpaper-profile.md.
[positional-arguments]
profile-wallpaper out pairs='120' rounds='3' scene='':
    #!/usr/bin/env bash
    set -euo pipefail
    export HALMASUIT_SCENE="$(realpath "${4:-$HOME/nix-config/modules/desktop/chrome-hexrain}")"
    mkdir -p -- "$(dirname -- "$1")"
    mkdir -m 700 -- "$1"
    out=$(realpath "$1")
    nix eval --offline --impure --json --file tests/hw/wallpaper-profile.nix > "$out/scene.json"
    jq -er .glsl "$out/scene.json" > "$out/hexrain.glsl"
    jq --arg source "$out/hexrain.glsl" '{type:"shader", $source, uniforms}' "$out/scene.json" > "$out/hexrain.json"
    cp tests/fixtures/wallpaper-shader-motion.glsl "$out/cheap.glsl"
    bundle=$(just hexrain-bundle)
    cp -r "$bundle" "$out/multipass"
    export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    cargo run --quiet --locked --offline --release -p halmasuit --bin halmasuit --features preview -- \
        --preview --profile "$out" "$2" "$3" | tee "$out/samples.json"

# Three seconds at 60 fps. Optional WIDTHxHEIGHT fit|stretch|center as for preview.
[positional-arguments]
preview-video run shader movie *geometry:
    #!/usr/bin/env bash
    set -euo pipefail
    if (( $# != 3 )) && [[ $# != 5 || $4 != *x* ]]; then
        echo "usage: just preview-video RUN SHADER MOVIE [WIDTHxHEIGHT fit|stretch|center]" >&2
        exit 2
    fi
    frames=$(mktemp -d)
    trap 'rm -rf "$frames"' EXIT
    times=()
    for ((i=0; i<180; i++)); do times+=("$(((i*1000+30)/60))"); done
    just preview "$1" "$2" "$frames" "${@:4}" "${times[@]}"
    ffmpeg -v error -n -framerate 60 -pattern_type glob -i "$frames/*.png" \
        -c:v libx264 -crf 14 -g 15 -pix_fmt yuv420p -movflags +faststart "$3"

# One VM boot with the desktop shader, saved firmware screen and live shell.
[positional-arguments]
capture-hexrain run out scene='':
    #!/usr/bin/env bash
    set -euo pipefail
    export HALMASUIT_CAPTURE_RUN="$(realpath "$1")"
    scene="${3:-}"
    if [[ -z "$scene" ]]; then scene=$(just hexrain-bundle); fi
    export HALMASUIT_SCENE="$(realpath "$scene")"
    # Preserve the store reference for the initrd builder when using a
    # prebuilt bundle. A plain absolute string is invisible in its sandbox.
    driver=$(nix build --no-link --print-out-paths --impure --expr \
        'let
           scene = builtins.getEnv "HALMASUIT_SCENE";
           source = if builtins.match "/nix/store/.*" scene != null
                    then builtins.storePath scene else builtins.toPath scene;
         in (builtins.getFlake (toString ./.)).lib.recordHexrain source')
    mkdir -m 700 "$2"
    export HALMASUIT_CAPTURE_DIR="$(realpath "$2")"
    vm=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/hexrain.XXXXXXXX")
    trap 'rm -r -- "$vm"' EXIT
    # The test driver appends -nographic when DISPLAY is unset, which
    # overrides egl-headless. QEMU renders to the specified node only.
    (cd "$vm" && DISPLAY= XDG_RUNTIME_DIR="$vm" "$driver/bin/nixos-test-driver") 2>&1 | tee "$2/driver.log"
    python3 -B tests/hw/recording.py "$2"

# Git flakes omit untracked files. Run directly if discovery, imports or
# fixture scrubbing could see more in the checkout than in the flake.
lab-selftest-check:
    #!/usr/bin/env bash
    set -euo pipefail
    # Ignore generated bytecode only at the three import roots. Keep every fixture.
    extra=$(git ls-files --others -- tests/hw tests/lib nix/lab ':(exclude,glob)*/*/__pycache__/*.pyc')
    if [[ -n "$extra" ]]; then
        exec just lab-selftest
    fi
    exec nix build --no-link -L .#checks.x86_64-linux.lab-selftest

# Run all lab selftests or named unittest cases directly, without the cache.
[positional-arguments]
lab-selftest *tests:
    @bash tests/hw/selftest.sh "$@"

# Lint everything (format + clippy + dep policy + spelling + dead deps).
lint:
    cargo fmt --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo deny check
    cargo machete
    typos

# Auto-format Rust sources.
fmt:
    cargo fmt

# Run unit + integration tests via nextest. Zero tests is fine while the
# workspace is still scaffolding; nextest is strict about this by default.
test:
    python3 -B tests/vm-batch-test.py
    bash packaging/arch/check
    PYTHONPATH=tests/lib python3 -B tests/arch/test_login.py
    python3 -B -m unittest discover -s tools/backdrops
    python3 -B -m unittest discover -s tests/film
    cargo nextest run --workspace --all-features --no-fail-fast --no-tests=pass

# Run selected headless gates from the same list and with the same
# scheduling as CI. Example: just test-vm-only login-flash halmasuit-session-handover
[positional-arguments]
test-vm-only +names:
    @just test-vm '' "$@"

# Run the standalone and hosted workloads serially, outside the VM sweep.
[positional-arguments]
pacing out:
    #!/usr/bin/env bash
    set -euo pipefail
    driver=$(nix build --no-link --print-out-paths .#halmasuit-pacing.driver)
    mkdir -p "$1"
    out=$(realpath "$1")
    vm=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/pacing.XXXXXXXX")
    trap 'rm -r -- "$vm"' EXIT
    batch="$PWD/tests/lib/vm-batch"
    # Resolve the lock before entering the driver's disposable directory.
    bash "$batch" bash -c 'cd "$1" && exec "$2/bin/nixos-test-driver" -o "$3"' \
        _ "$vm" "$driver" "$out" 2>&1 | tee "$out/driver.log"
    cat "$out/pacing.json"

# Full headless sweep by default. login-flash checks PID continuity.
# halmasuit-session-handover checks nested niri, DMS and the frame stream.
#
# Each `nix build` exits before the next batch to release evaluator memory.
# A batch defaults to one guest per four cores, capped at two. Each guest
# takes 1–4 cores and up to 4 GiB. Set `jobs` to override. All batches
# and solo gates run even after a failure. See `nix log .#checks.x86_64-linux.<gate>`.
#
# Sample peak evaluator RSS with GNU time on a warm store. Compare each
# gate alone with the pair below. Dry runs skip VM builds.
# env time -f '%M KiB' nix build --offline --dry-run --no-link --option eval-cache false \
#     .#checks.x86_64-linux.{halmasuit-vm,login-flash}
#
# Run headless VM gates in batches (HALMASUIT_VM_BATCH_SIZE defaults to 8).
[positional-arguments]
test-vm jobs="" *only:
    #!/usr/bin/env bash
    set -euo pipefail
    jobs="$1"
    shift
    if [[ -z "$jobs" ]]; then
        jobs=$(( ($(nproc) + 3) / 4 ))
        if (( jobs > 2 )); then jobs=2; fi
    fi
    batch_size="${HALMASUIT_VM_BATCH_SIZE-8}"
    # Keep the stride positive and small enough for Bash integer arithmetic.
    if [[ ! $batch_size =~ ^[1-9][0-9]{0,8}$ ]]; then
        echo "HALMASUIT_VM_BATCH_SIZE must be a decimal integer from 1 to 999999999" >&2
        exit 2
    fi
    gates=(
        halmasuit-vm
        halmasuit-multi-drm-path
        halmasuit-multi-drm-pci
        halmasuit-multi-drm-auto
        halmasuit-multi-output
        initrd-survival
        halmasuit-initrd-input
        halmasuit-tty-graphics
        vt-cooperative-switch
        halmasuit-observability
        halmasuit-shutdown-probe-phase0
        halmasuit-shutdown-probe-phase1
        halmasuit-shutdown-probe-phase2
        full-boot-flash
        full-boot-flash-slow-broker
        luks-unlock
        visual-initrd-pixmap
        visual-phase-b-side-image
        visual-phase-b-luks-interactive
        visual-phase-b-side-shader
        visual-phase-b-side-video
        visual-phase-b-enc-image
        visual-phase-b-enc-shader
        visual-phase-b-enc-video
        run-pam-auth
        session-r5r6
        session-onehandle
        session-conv-shapes
        halmasuit-conv-e2e
        login-flash
        visual-wallpaper-event
        halmasuit-greeter-contracts
        halmasuit-greeter-popup
        halmasuit-session-handover
        halmasuit-fast-switch
        halmasuit-fast-switch-lock
        halmasuit-system-lock
        visual-halmasuit-clear
        visual-halmasuit-layer
        visual-halmasuit-splash
        visual-backdrop
        visual-halmasuit-toplevel
        visual-lifecycle
        # Real broker-launched niri, software-rendered headless (llvmpipe).
        visual-niri-session
        visual-logout-respawn
        visual-shutdown-tear-down
        visual-shutdown-pivot-survival
        # R12 (GTK4 half): minimal GTK4 wayland client end-to-end.
        visual-gtk4-smoke
        # R13(b): G3 keystroke auth arc end-to-end through real DMS
        # DankGreeter → broker → real pam_unix → session_opened.
        visual-dankgreeter-auth
        halmasuit-live-signin
        continuity
        # Convergence epic R2: wl_surface.frame callbacks (no Mesa-EGL wedge).
        visual-frame-callbacks
        # R3–R5 share one boot with fresh compositor and greeter invocations.
        visual-protocols
        # Epic #12: real halmasuit-decoder sandbox + crash-recovery +
        # budget-exhaustion + login-flash continuity under video wallpaper.
        visual-wallpaper-video
        # Lab vkms CRC sampler: stage 1 and after switch-root, no mocks.
        lab-vkms-crc
        # Lab probe keyboard: stage-1 holder types a requested password; no leak.
        lab-probe-kbd
        # Render-node split: GL on vgem render node, scan-out on vkms.
        halmasuit-render-node
        # Diagnostic frame recorder: recordFrames wiring for rootfs and initrd units.
        halmasuit-recorder
    )
    # Timing-bound gates run alone after the parallel batches: sharing the
    # host with other llvmpipe VMs slows the guest. Throughput gates
    # measure a render rate inside the VM (42 fps among 8 VMs vs 75 alone
    # for visual-wallpaper-render-rate, whose bar is 50).
    # visual-dankgreeter (R13 forcing function: real DMS DankGreeter as
    # halmasuit's greeter over the wallpaper) must capture the greeter
    # before its clock's first minute repaint, about 60 s after the
    # wall-clock pin; under parallel load halmasuit's llvmpipe setup alone
    # took 19 s and the capture missed that window.
    solo=(
        visual-wallpaper-render-rate
        visual-dankgreeter
    )
    if (( $# )); then
        declare -A batch=()
        # Each shared-boot case can still run in a fresh VM by name.
        # visual-protocols
        batch[visual-sync-subsurface]=parallel
        batch[visual-deferred-configure]=parallel
        batch[visual-popup]=parallel
        # visual-lifecycle
        batch[visual-foreground]=parallel
        batch[visual-revert]=parallel
        batch[visual-pidfd-revert]=parallel
        # halmasuit-observability
        batch[compositor1-dbus]=parallel
        batch[diagnostic-overlay]=parallel
        # halmasuit-greeter-contracts
        batch[halmasuit-input]=parallel
        batch[halmasuit-greeter-focus]=parallel
        # Explicit lab target only. It uses a separate broker build.
        batch[lab-seat-playback]=parallel
        batch[lab-seat-topology]=parallel
        for name in "${gates[@]}"; do batch[$name]=parallel; done
        for name in "${solo[@]}"; do batch[$name]=solo; done
        gates=()
        solo=()
        for name in "$@"; do
            case "${batch[$name]-}" in
                parallel) gates+=("$name") ;;
                solo) solo+=("$name") ;;
                seen) continue ;;
                *) echo "Unknown VM gate: $name" >&2; exit 2 ;;
            esac
            batch[$name]=seen
        done
    fi
    rc=0
    echo "VM gates: ${#gates[@]} batched + ${#solo[@]} standalone, $(( ${#gates[@]} + ${#solo[@]} )) total"
    for ((offset=0; offset<${#gates[@]}; offset+=batch_size)); do
        chunk=("${gates[@]:offset:batch_size}")
        end=$((offset + ${#chunk[@]}))
        echo "── test-vm: gates $((offset + 1))–$end of ${#gates[@]}, up to $jobs VMs at once ──"
        bash tests/lib/vm-batch nix build --keep-going --max-jobs "$jobs" --no-link -L \
            "${chunk[@]/#/.#checks.x86_64-linux.}" || rc=$?
    done
    for gate in "${solo[@]}"; do
        echo "── test-vm: $gate (alone) ──"
        bash tests/lib/vm-batch nix build --no-link -L ".#checks.x86_64-linux.$gate" || rc=$?
    done
    exit "$rc"

# Regenerate one or all visual-test goldens. Runs the named test
# interactively (driverInteractive), with HALMASUIT_GOLDEN_REGEN=1 and
# GOLDENS_DIR pointing at the source tree's tests/goldens so visual.py
# writes the captured PNGs in-place instead of comparing.
#
# IMPORTANT: After regeneration, manually inspect each updated golden
# before committing. A broken renderer that paints garbage will happily
# overwrite a previously-good golden with garbage; the human in the
# loop is the only check.
#
# Usage:
#   just update-goldens visual-halmasuit-clear   # one named test
#   just update-goldens visual-halmasuit-layer
update-goldens name="visual-halmasuit-clear":
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Regenerating goldens for: {{name}}"
    echo "Source-tree goldens dir:  $(pwd)/tests/goldens"
    echo
    echo "Press Ctrl-C now to cancel; otherwise the captured PNG will"
    echo "OVERWRITE the existing golden. Inspect the result before committing."
    echo
    read -p "Continue? [y/N] " -n 1 -r REPLY
    echo
    if [[ ! $REPLY =~ ^[Yy]$ ]]; then
        echo "Aborted."
        exit 1
    fi
    HALMASUIT_GOLDEN_REGEN=1 \
    GOLDENS_DIR="$(pwd)/tests/goldens" \
    nix run .#checks.x86_64-linux.{{name}}.driver
    echo
    echo "Done. New golden(s) in $(pwd)/tests/goldens — inspect, then commit."

# Phase 0 research probe: validate userspace DRM master persistence from
# rootfs boot through multi-user.target. Headless gate; for visual
# verification of the painted red frame, use `just test-vm-drive drm-master-probe`.
test-drm-probe:
    nix build .#checks.x86_64-linux.drm-master-probe -L --print-build-logs --no-link

# Phase 1 research probe: validate userspace DRM master persistence across
# the initramfs→rootfs switch_root boundary, with setresuid privilege drop.
# Probe is started in initramfs via boot.initrd.systemd.services, survives
# switch_root via systemd's @argv[0] convention, drops to UID 1000, asserts
# master still held.
test-drm-probe-phase1:
    nix build .#checks.x86_64-linux.drm-master-probe-phase1 -L --print-build-logs --no-link

# Phase 2 research probe: test whether systemd's SurviveFinalKillSignal=yes
# (v255+) is a viable replacement for the @argv[0] mechanism Phase 1 uses.
# Same probe binary, PROBE_SKIP_ARGV0_MARK=1 env, SurviveFinalKillSignal=yes
# on the unit. Phase 2 passing means we have a supported upgrade path off
# the storage-only @argv[0] convention; failing means @argv[0] remains the
# only mechanism and we accept its upstream-policy risk.
test-drm-probe-phase2:
    nix build .#checks.x86_64-linux.drm-master-probe-phase2 -L --print-build-logs --no-link

# Phase 3 research probe: test whether halmasuit-in-initramfs can execve
# into the rootfs-resident binary path across switch_root while preserving
# its DRM master fd. Composes with Phase 2 (SurviveFinalKillSignal=yes for
# survival). Phase 3 passing means exec is a viable mechanism for v2's
# clean sd_notify handoff to rootfs systemd; failing means we stay with
# the orphan-unit-with-SIGTERM-ignore-handler pattern.
test-drm-probe-phase3:
    nix build .#checks.x86_64-linux.drm-master-probe-phase3 -L --print-build-logs --no-link

# Phase 4 research probe: gate for epic layer E (#11). Validates that a
# libseat/seatd-brokered session (DRM master + libinput fds +
# session-active) survives setresuid to a non-root uid — the inversion
# of Phases 0-3 (seatd brokers the fd instead of self-SET_MASTER).
# Passing means halmasuit can adopt libseat without regressing the
# privilege model; the conclusion is recorded in RESEARCH.md Phase 4.
test-drm-probe-phase4:
    nix build .#checks.x86_64-linux.drm-master-probe-phase4 -L --print-build-logs --no-link

# Epic #47 R2 Phase 0 probe: empirical validation that
# SurviveFinalKillSignal=yes on a rootfs unit keeps the process alive
# through systemd-shutdown's "Sending SIGKILL to remaining processes"
# kill spree. Phase 2 of drm-master-probe proved the BOOT direction;
# this proves the SHUTDOWN direction. Probe writes heartbeats to
# /dev/kmsg, test inspects qemu's serial console capture post-halt
# for heartbeats appearing after the SIGKILL marker. Sub-phases 1
# and 2 (pivot survival + DRM master survival) land in follow-up
# tasks of Epic #47.
test-shutdown-probe-phase0:
    nix build .#checks.x86_64-linux.halmasuit-shutdown-probe-phase0 -L --print-build-logs --no-link

# Epic #47 R2 Phase 1 probe: same-PID survival across
# systemd-shutdown's pivot from rootfs to /run/initramfs. Adds
# `boot.initrd.systemd.shutdownRamfs.storePaths` to include the
# probe binary + closure so its executable + libs are backed by the
# shutdownRamfs tmpfs (not the about-to-unmount rootfs). Asserts
# heartbeats appear after the first `shutdown[1]:` log line (the
# post-pivot systemd-shutdown binary), proving the pivot didn't
# kill the probe.
test-shutdown-probe-phase1:
    nix build .#checks.x86_64-linux.halmasuit-shutdown-probe-phase1 -L --print-build-logs --no-link

# Epic #47 R2 Phase 2 probe (THE risky one): opens /dev/dri/card0,
# takes DRM master, paints magenta, then per-heartbeat re-issues
# set_crtc to assert both master + fd validity. Passing means the
# whole Epic #47 R2 ("wallpaper through shutdown to kernel halt")
# design is empirically grounded. Failing means we fall back to
# the partial-scope alternative (paint until SIGKILL).
test-shutdown-probe-phase2:
    nix build .#checks.x86_64-linux.halmasuit-shutdown-probe-phase2 -L --print-build-logs --no-link

# Phase B initrd-survival gate: the production halmasuit binary
# registered via `services.halmasuit.fromInitrd.enable`. Composes
# RESEARCH.md Phase 2 mechanism (`SurviveFinalKillSignal=yes` in
# unitConfig) with halmasuit's runtime initramfs detection. Asserts
# PID + DRM-master + Wayland-socket continuity across switch_root,
# and that the NDJSON event stream emits both `initramfs_init`
# (pre-pivot) and `rootfs_ready` (post-pivot) from the SAME pid.
test-vm-initrd-survival:
    nix build .#checks.x86_64-linux.initrd-survival -L --print-build-logs --no-link

# Boot-size regression gate. Builds a Phase B halmasuit initramfs
# and fails if it exceeds the threshold encoded in
# tests/initrd-size-gate.nix. Catches closure regressions before
# they hit deployment-time ESP overflow. Threshold bumps are
# deliberate — document the reason in the commit message.
check-initrd-size:
    nix build .#checks.x86_64-linux.initrd-size-gate -L --print-build-logs --no-link

# nspawn test tier (H4): drive a NixOS toplevel through
# systemd-nspawn for fast iteration on non-pivot-coupled tests.
# Requires sudo (systemd-nspawn needs CAP_SYS_ADMIN+CAP_NET_ADMIN).
# Not a CI gate — the corresponding VM test (run-pam-auth) remains
# the CI gate; nspawn is the dev-loop substrate.
check-nspawn-pam-auth:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "── building run-pam-auth-nspawn toplevel ──"
    toplevel=$(nix build --no-link --print-out-paths \
        .#packages.x86_64-linux.run-pam-auth-nspawn-toplevel)
    echo "── booting nspawn (requires sudo) ──"
    sudo ./tests/lib/nspawn-rig.sh run-pam-auth "$toplevel" \
        "$toplevel/etc/run-pam-auth-test.sh"

# Hardware-accelerated virtio-gpu-gl variant of the Phase B
# side-shader cell. Tier between "software" (default test matrix)
# and "real hardware" (deploy-time on gnomon). Requires the test
# runner to expose /dev/dri/renderD128 — NOT in the default
# `just test-vm` sweep because gnomon's render node is held by
# halmasuit (the host compositor) and other CI runners may not
# have one. Run explicitly when a free render node is available.
test-vm-virtio-gpu-gl:
    nix build .#checks.x86_64-linux.visual-phase-b-side-shader-gl -L --print-build-logs --no-link

# Phase B hard gate: full LUKS-backed boot + survival + chroot +
# greeter spawn + PAM auth → SessionOpened end-to-end.
test-vm-full-boot-flash:
    nix build .#checks.x86_64-linux.full-boot-flash -L --print-build-logs --no-link

# Phase B LUKS unlock gate: real cryptsetup + real
# systemd-cryptsetup ask-password producer + halmasuit-luks in
# non-interactive responder mode actually unlocks a real LUKS
# volume. Isolates the wire contract end-to-end without depending
# on a virtual-keyboard substrate for the Wayland UI path.
test-vm-luks-unlock:
    nix build .#checks.x86_64-linux.luks-unlock -L --print-build-logs --no-link

# Phase B kernel-handoff-to-session pixmap continuity gate. Extends
# the rootfs visual-* family's exact-stream no-flash mechanism
# (frame_audit + assert_no_flash_stream) to the boot-from-initrd
# timeline. The strongest empirical statement that halmasuit owns
# the pixel pipeline continuously — the Plymouth-removability proof.
test-vm-visual-initrd-pixmap:
    nix build .#checks.x86_64-linux.visual-initrd-pixmap -L --print-build-logs --no-link

# Phase B golden-boot, side-volume LUKS × image wallpaper (Epic #35,
# first cell of the matrix). Full composition: initramfs halmasuit +
# halmasuit-luks → LUKS side-volume unlocks via the production wire →
# switch_root → DankGreeter (real keyboard via machine.send_chars) →
# alice's real pam_unix auth → niri spawned by broker → goldens at
# greeter scene + session scene + no-flash invariant across the
# whole timeline.
test-vm-visual-phase-b-side-image:
    nix build .#checks.x86_64-linux.visual-phase-b-side-image -L --print-build-logs --no-link

# Phase B cell — LUKS side-volume × shader wallpaper. Same end-to-end
# arc; animated GLSL fragment shader (iTime-driven sine hue cycle, 60s
# period for SSIMULACRA2 golden stability) replaces the image plane.
test-vm-visual-phase-b-side-shader:
    nix build .#checks.x86_64-linux.visual-phase-b-side-shader -L --print-build-logs --no-link

# Phase B cell — LUKS side-volume × video wallpaper. Real h264 (built
# with ffmpeg's testsrc) looped through halmasuit-decoder's sandbox +
# DecoderRelay; PNG fallback armed (a fallback swap during the run is
# itself caught by assert_no_flash_stream).
test-vm-visual-phase-b-side-video:
    nix build .#checks.x86_64-linux.visual-phase-b-side-video -L --print-build-logs --no-link

# Phase B cell — LUKS-encrypted ROOT × image wallpaper. Same arc but
# the rootfs itself is on a LUKS volume; dual-boot specialisation
# pattern unlocks /dev/mapper/cryptroot in initramfs via the
# halmasuit-luks ask-password responder.
test-vm-visual-phase-b-enc-image:
    nix build .#checks.x86_64-linux.visual-phase-b-enc-image -L --print-build-logs --no-link

# Phase B cell — LUKS-encrypted ROOT × shader wallpaper.
test-vm-visual-phase-b-enc-shader:
    nix build .#checks.x86_64-linux.visual-phase-b-enc-shader -L --print-build-logs --no-link

# Phase B cell — LUKS-encrypted ROOT × video wallpaper (final cell
# of the 6-cell matrix).
test-vm-visual-phase-b-enc-video:
    nix build .#checks.x86_64-linux.visual-phase-b-enc-video -L --print-build-logs --no-link

# Same VM test, but interactive: opens a QEMU window so you can watch the
# guest boot, and drops you into a Python REPL inside the test driver.
# Useful for `machine.screenshot("name")`, `machine.send_chars(...)`, and
# poking at the VM state by hand.
#
# Usage: just test-vm-interactive halmasuit-vm
test-vm-interactive name:
    nix run .#checks.x86_64-linux.{{name}}.driverInteractive

# Drive a VM test interactively from elsewhere: the QEMU window opens (so a
# human can watch), and commands are sent by appending to a file. Useful for
# agent-driven debugging where the agent runs commands and the human observes.
#
# After running, two paths are printed:
#   /tmp/halmasuit-drive-cmds  — append Python commands here, one per line
#   /tmp/halmasuit-drive.log   — driver stdout/stderr accumulates here
#
# Send commands:  echo 'start_all()' >> /tmp/halmasuit-drive-cmds
#                 echo 'machine.screenshot("checkpoint")' >> /tmp/halmasuit-drive-cmds
# Watch output:   tail -f /tmp/halmasuit-drive.log
# Stop:           just test-vm-drive-stop
#
# Usage: just test-vm-drive halmasuit-vm
test-vm-drive name:
    #!/usr/bin/env bash
    set -euo pipefail
    CMDS=/tmp/halmasuit-drive-cmds
    LOG=/tmp/halmasuit-drive.log
    rm -f "$CMDS" "$LOG"
    touch "$CMDS"
    nohup setsid bash -c "exec tail -f $CMDS | nix run .#checks.x86_64-linux.{{name}}.driverInteractive > $LOG 2>&1" > /dev/null 2>&1 &
    disown
    echo "Driver spawned. QEMU window opens when start_all() runs."
    echo
    echo "  Send commands:  echo 'COMMAND' >> $CMDS"
    echo "  Watch output:   tail -f $LOG"
    echo "  Stop:           just test-vm-drive-stop"

# Stop a test-vm-drive session and reap the VM.
test-vm-drive-stop:
    @echo "machine.shutdown()" >> /tmp/halmasuit-drive-cmds 2>/dev/null || true
    @sleep 1
    @pkill -f "nixos-test-driver.*driverInteractive" 2>/dev/null || true
    @pkill -f "qemu-system-x86_64.*machine-test" 2>/dev/null || true
    @pkill -f "tail -f /tmp/halmasuit-drive-cmds" 2>/dev/null || true
    @echo "stopped"

# Run a VFIO-passthrough test on the stygianlibrary NVIDIA runner (Epic #45).
#
# These tests own the real RTX 5070 Ti via passthrough, so they CANNOT run
# in the `nix build` sandbox (no /dev/vfio). They run via the non-sandboxed
# `.driver` output ON stygian, which has the GPU bound to vfio-pci + the
# memlock / vfio-group perms (nix-config hosts/stygianlibrary).
#
# We BUILD the driver here (gnomon: warm caches, working flake-input fetch)
# and `nix copy` its closure to stygian, then run the pre-built driver there.
# Building on stygian is a non-starter: its headless git rewrites GitHub
# HTTPS→SSH with no key, so it can't fetch flake inputs (e.g. smithay). This
# split also keeps stygian from needing to compile anything.
#
# Usage: just test-vm-nvidia nvidia-passthrough-smoke
#        just test-vm-nvidia <name> joshsymonds@<other-host>
test-vm-nvidia name host="joshsymonds@172.31.0.99":
    #!/usr/bin/env bash
    set -euo pipefail
    HOST="{{host}}"
    echo "── build .#checks.x86_64-linux.{{name}}.driver locally ──"
    DRV=$(nix build --no-link --print-out-paths ".#checks.x86_64-linux.{{name}}.driver")
    echo "  driver: $DRV"
    echo "── copy closure to $HOST ──"
    nix copy --no-check-sigs --to "ssh://$HOST" "$DRV"
    echo "── run driver on $HOST (GPU on vfio-pci there) ──"
    # Run from a scratch cwd: the driver writes vm-state-* + logs there.
    ssh "$HOST" "rm -rf /tmp/htest-{{name}} && mkdir -p /tmp/htest-{{name}} && cd /tmp/htest-{{name}} && $DRV/bin/nixos-test-driver"

# RustSec advisory check only (subset of `cargo deny check`).
audit:
    cargo deny check advisories

# Regenerate crates/halmasuit-decoder/ffmpeg_binding.rs from the
# devShell-pinned ffmpeg-headless headers. Bindgen runs ONCE here;
# the resulting bindings.rs is checked in, and the production flake
# derivation reuses them via FFMPEG_BINDING_PATH (no libclang at
# production build time — Epic #12 task #28 / Epic #5 commitment).
#
# Run this when the ffmpeg-headless pin changes (rare). The git
# diff will be enormous (27K lines of generated bindings); inspect
# the commit message, not the diff.
regenerate-decoder-bindings:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Regenerating crates/halmasuit-decoder/ffmpeg_binding.rs"
    echo "This invokes rusty_ffmpeg's build.rs bindgen against the"
    echo "current devShell's ffmpeg-headless headers."
    echo
    # The build needs libclang + ffmpeg headers in scope; devShell
    # provides both. Force a rebuild by removing the rusty_ffmpeg
    # build artifact dir so bindgen reruns even if no source changed.
    rm -rf target/debug/build/rusty_ffmpeg-*
    cargo build -p halmasuit-decoder
    # Pick the most-recently-built binding.rs (there may be stale
    # ones from prior incremental builds with different feature
    # flag sets).
    src="$(ls -t target/debug/build/rusty_ffmpeg-*/out/binding.rs | head -1)"
    dst="crates/halmasuit-decoder/ffmpeg_binding.rs"
    cp "$src" "$dst"
    echo "Wrote $dst (size: $(wc -c < $dst) bytes)"
    echo "Inspect the commit diff and ship if it looks like a pure"
    echo "ffmpeg-version bump."

# ── Nightly / per-release gates ─────────────────────────────────────────────

# Mutation testing — slow; run nightly or on release PRs.
mutants:
    cargo mutants --workspace --in-place --no-shuffle

# UB / undefined-behavior detection via miri on unsafe-heavy crates.
miri:
    cargo +nightly miri nextest run --workspace --all-features

# API stability check against the last published version.
semver:
    cargo semver-checks check-release

