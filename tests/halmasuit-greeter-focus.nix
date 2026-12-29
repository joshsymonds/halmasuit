# tests/halmasuit-greeter-focus.nix — keyboard focus stays on one
# greeter layer surface while several of them repaint.
#
# DMS's Quickshell greeter maps one keyboard-interactive Overlay layer
# surface per output, and each one commits a new buffer whenever it
# repaints. Keyboard focus must not follow those commits: if it did,
# typed keys would split between the surfaces' text fields. Headless
# QEMU exposes one connected output, so the greeter here maps two
# such surfaces on that output: two layer-shell test clients that
# repaint on every frame callback. The test types twenty letters and
# asserts that every one reaches the same client and that the other
# client never receives keyboard focus.
#
# Which surface wins between outputs (the primary output's) is covered
# by the layer_focus unit tests.
args:
import ./halmasuit-greeter-contracts.nix (args // { only = "halmasuit-greeter-focus"; })
