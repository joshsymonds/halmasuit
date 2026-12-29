# tests/halmasuit-input.nix — epic layer E2 gate.
#
# Proves a REAL emulated keystroke travels: QEMU evdev → libinput
# (device fd brokered by the same seatd/libseat session E1
# established) → halmasuit's wl_seat keyboard → the keyboard-focused
# wl_client. No mock. The test client requests exclusive keyboard
# interactivity (HALMASUIT_TESTCLIENT_KEYBOARD=1); halmasuit's
# focus policy routes keys to it; it logs every keysym it receives.
#
# Production `halmasuit` (input/seat is core, NOT frame_audit-gated).
args:
import ./halmasuit-greeter-contracts.nix (args // { only = "halmasuit-input"; })
