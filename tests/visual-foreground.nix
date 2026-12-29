# tests/visual-foreground.nix — epic layer F2 gate.
#
# Proves the greetd-lifecycle-driven foreground swap on the REAL
# mechanism: halmasuit's internal wallpaper plane (composited from
# frame 0, persistent) + a socket-activated layer-shell greeter.
# halmasuit-vm-client drives real PAM authentication. The broker
# launches an xdg_toplevel client on the login's own Wayland socket.
# Once both swap conditions hold, the renderer closes the greeter
# lease and promotes the session.
#
# Asserts: ForegroundChanged ordering (greeter→session), halmasuit
# PID continuous across the swap (login-flash invariant on the real
# path), and — the point — no-flash continuity across the WHOLE
# transition, via TWO orthogonal live gates:
#
#   * Per-scene sampled exact-IMAGE goldens (ssimulacra2) — the
#     greeter scene and the post-swap session scene each compared
#     pixel-for-pixel against their checked-in goldens (content
#     correctness at the settled phases).
#
#   * The 100%-of-`frame_rendered`-stream no-flash gate
#     (`visual.assert_no_flash_stream`) — EVERY composited frame
#     across the real greeter→session swap checked as EXACT facts,
#     zero tolerance. A sampled settled-scene golden cannot see a
#     transient one-frame flash at the swap instant; the stream gate
#     can. Both are live; neither replaces the other.
#

args: import ./visual-lifecycle.nix (args // { name = "visual-foreground"; })
