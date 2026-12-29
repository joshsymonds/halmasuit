# tests/visual-revert.nix — Amendment A5 two-key swap + revert gate.
#
# Proves the load-bearing flash-free property on the REAL mechanism
# (halmasuit's internal wallpaper plane + layer-shell greeter + real
# greetd full-auth → the compositor relays to the privileged
# halmasuit-session broker →
# the broker forks-then-drops the session as an xdg_toplevel client):
#
#  1. TWO-KEY: the VISIBLE greeter→session swap
#     (`foreground_changed {to: session}`) fires ONLY after BOTH
#     `session_opened` (key 1, the broker frame) AND
#     `session_client_first_frame` (key 2, the session wl_client's
#     first non-empty buffer) — never on `session_opened` alone
#     (that is the exact flash this project deletes). Asserted by
#     event ORDERING in halmasuit's introspect stream.
#  2. REVERT: when the session ends (the leader is killed → the broker,
#     sole reaper, sends `SessionEnded`), the compositor reverts the
#     foreground to the greeter (`foreground_changed
#     {to: greeter}`) — A5.5.
#  3. PID continuity across BOTH transitions (login-flash invariant on
#     the real path): halmasuit never restarts.
#

args: import ./visual-lifecycle.nix (args // { name = "visual-revert"; })
