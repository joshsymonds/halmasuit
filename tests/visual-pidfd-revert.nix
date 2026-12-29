# tests/visual-pidfd-revert.nix — Amendment A5.6 poll-only leader
# pidfd backstop gate.
#
# Proves the privilege-crossing fd path end to end on the REAL
# mechanism (halmasuit's internal wallpaper plane + layer-shell greeter
# + real greetd full-auth → compositor relays to the privileged
# halmasuit-session broker → the
# broker forks-then-drops the session as an xdg_toplevel client):
#
#  1. ARMED: the broker `pidfd_open`s the session leader, SCM_RIGHTS-
#     sends a DUP to the compositor ON `SessionOpened` (worker→broker→
#     compositor, two hops, no raw pid on any frame), and the
#     compositor registers it as a POLL-ONLY calloop source —
#     observable as `session_leader_pidfd_armed`, emitted only on
#     successful end-to-end transfer + registration.
#  2. FIRED: when the session leader EXITS, the compositor's
#     independent pidfd dup becomes readable and drives the revert
#     (`session_leader_exited_via_pidfd`) WITHOUT the compositor ever
#     reaping/signalling it (the broker is the sole reaper — R9/A5).
#  3. REVERT: exactly one `foreground_changed {to: greeter}` after the
#     swap (the SwapGate makes whichever of {pidfd, SessionEnded,
#     client-disconnect} arrives later inert).
#  4. PID continuity (login-flash invariant) across the whole episode.
#
# The pidfd backstop is an ACCELERATOR, not the authoritative signal
# (that is `SessionEnded`, A5.6/HANDOFF §0.9.6); this gate proves it is
# wired and fires, not an ordering vs SessionEnded (the gate makes the
# later trigger inert — a legitimate race). Headless: PID/event stream
# + the session client's buffer attach work (the documented rendering
# gotcha only blanks scanned-out pixels). State-based throughout.

args: import ./visual-lifecycle.nix (args // { name = "visual-pidfd-revert"; })
