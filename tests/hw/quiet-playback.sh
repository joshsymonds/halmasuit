#!/usr/bin/env bash
# A temporary graph with only the selected playback PCM and its control node.
set -euo pipefail
arm=${1:?direct or native}
card=${2:?ALSA card ID}
seconds=${3:-10}
[[ $arm == direct || $arm == native ]]
[[ $card =~ ^[[:alnum:]_-]+$ && $seconds =~ ^[1-9][0-9]?$ ]]
base=$(cd "$(dirname "$0")" && pwd -P)
[[ $base =~ ^/[A-Za-z0-9._/-]+$ ]]
id=$(readlink -e "/proc/asound/$card")
[[ $id =~ /card([0-9]+)$ ]]
index=${BASH_REMATCH[1]}
pcm="/dev/snd/pcmC${index}D0p"
ctl="/dev/snd/controlC$index"
status="$id/pcm0p/sub0/status"
[[ -c $pcm && -c $ctl && $(cat "$status") == closed ]]
[[ ! -S /run/seat-playback/pcm ]]
runtime="halmasuit-quiet-$$"
args=()
files=(quiet_playback.py playback_metrics.py)
if [[ $arm == native ]]; then files+=(halmasuit-audio quiet-output); fi
for file in "${files[@]}"; do
    test -f "$base/$file"
    args+=(-p "BindReadOnlyPaths=$base/$file:/run/lab-tools/$file")
done
sudo -n systemd-run --quiet --wait --collect --pipe \
    -p DynamicUser=yes -p SupplementaryGroups=audio -p DevicePolicy=closed \
    -p "DeviceAllow=$pcm rw" -p "DeviceAllow=$ctl rw" \
    -p TemporaryFileSystem=/run -p 'BindReadOnlyPaths=/run/udev -/run/systemd/userdb -/run/systemd/dynamic-uid -/run/nscd' -p TemporaryFileSystem=/dev/snd -p "BindPaths=$pcm $ctl" \
    -p "RuntimeDirectory=$runtime" -p RuntimeDirectoryMode=0700 \
    -p "BindPaths=/run/$runtime /run/$runtime:/run/seat-playback" \
    -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p PrivateNetwork=yes \
    -p ProtectHome=yes -p ProtectSystem=strict -p "RuntimeMaxSec=$((seconds+40))" \
    "${args[@]}" --setenv="PATH=$(readlink -f "$(dirname "$(command -v pipewire)")"):$PATH" \
    "$(readlink -f "$(command -v dbus-run-session)")" -- "$(readlink -f "$(command -v python3)")" \
    -B /run/lab-tools/quiet_playback.py "$arm" "$card" "$seconds"
[[ $(cat "$status") == closed ]]
