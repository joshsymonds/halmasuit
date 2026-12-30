# tests/visual-logout-respawn.nix — Epic #47 R1 hard gate.
#
# Proves the full logout→greeter-respawn arc:
#   1. Boot halmasuit; capture the first socket-activated greeter instance.
#   2. Real greetd full-auth via halmasuit-vm-client (protocol-driver,
#      not keystrokes — same shape visual-niri-session uses to drive
#      the broker without DMS).
#   3. session_opened + foreground_changed → Session (proves the
#      two-key swap_gate actually fired; niri directly painted a
#      buffer, satisfying the first-non-empty-frame key).
#   4. SIGKILL niri → broker emits SessionEnded (the sole reaper).
#   5. Compositor's Revert path runs: clears session_uid, resets
#      swap_gate and connects to a fresh greeter instance.
#   6. New greeter_spawned event with a DIFFERENT pid.
#   7. The broker idle-exits. A second login swaps and retires the new greeter.
#   8. Its primary desktop exits while the broker leader lives: the seat
#      stays closed across a recovery console round trip until the
#      broker confirms SessionEnded.
#   9. No-flash invariant holds across the entire arc.
# A separate process as Alice spans both logins. Its old Wayland
# connection must close at logout and a fresh one must work on return.

{
  system,
  nixpkgs,
  niri-flake,
  halmasuit,
  halmasuit-session,
  halmasuit-vm-client,
  halmasuit-layer-shell-test-client,
  ssimulacra2-cli,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  niri = niri-flake.packages.${system}.niri-unstable;

  # Same minimal niri config visual-niri-session uses — empty workspace,
  # no autostart, no keybinds. The gate proves the broker→niri handover,
  # not a niri configuration.
  niriConfig = pkgs.writeText "niri-logout-respawn-config.kdl" ''
    input {
        keyboard {
            xkb {
            }
        }
    }

    output "*" {
    }

    animations {
        off
    }
  '';

  # Same session-command pattern as visual-niri-session. niri runs
  # DIRECTLY (not via niri-session), so the dbus-update-activation-
  # environment failure that nukes niri-session in headless mode is
  # bypassed. niri's smithay GLES renderer runs on llvmpipe; it
  # paints a real Wayland buffer to halmasuit (even if visually
  # solid black via virtio-gpu-pci), which is non-empty and
  # satisfies swap_gate's first-non-empty-frame key.
  sessionCmd = pkgs.writeShellScript "halmasuit-logout-respawn-session" ''
    export XDG_RUNTIME_DIR=/run/halmasuit-niri
    # Keep the session endpoint supplied by the relay through the broker.
    if [[ -z "$WAYLAND_DISPLAY" || "$WAYLAND_DISPLAY" == /run/halmasuit/wayland-0 ]]; then
      echo "missing per-login WAYLAND_DISPLAY" >&2
      exit 1
    fi
    printf '%s' "$WAYLAND_DISPLAY" > "$XDG_RUNTIME_DIR/upstream"
    export LIBGL_ALWAYS_SOFTWARE=1
    export GALLIUM_DRIVER=llvmpipe
    export MESA_LOADER_DRIVER_OVERRIDE=llvmpipe
    export LIBGL_DRI3_DISABLE=1
    exec ${niri}/bin/niri --config ${niriConfig}
  '';

  # The broker leader outlives its only xdg toplevel. This reproduces
  # primary loss without relying on niri exiting when its socket closes.
  orphanCmd = pkgs.writeShellScript "halmasuit-orphan-session" ''
    export XDG_RUNTIME_DIR=/run/halmasuit-niri
    printf '%s' "$WAYLAND_DISPLAY" > "$XDG_RUNTIME_DIR/upstream"
    ${pkgs.wev}/bin/wev > "$XDG_RUNTIME_DIR/wev.log" 2>&1 &
    printf '%s' "$!" > "$XDG_RUNTIME_DIR/window-pid"
    printf '%s' "$$" > "$XDG_RUNTIME_DIR/leader-pid"
    exec ${pkgs.coreutils}/bin/sleep infinity
  '';

  # Run outside both PAM sessions. A successful connect alone only
  # proves we reached the public listen queue, before SO_PEERCRED.
  survivor = pkgs.writeScript "same-account-client" ''
    #!${pkgs.python3}/bin/python3
    import os
    import socket
    import struct
    import time
    from pathlib import Path

    def roundtrip(peer, path):
        peer.settimeout(10)
        peer.connect(path)
        # wl_display.sync(new_id=2). Drain both wl_callback.done and
        # wl_display.delete_id so the next read observes disconnection.
        peer.sendall(struct.pack("=III", 1, 12 << 16, 2))
        with peer.makefile("rb") as stream:
            events = [struct.unpack("=III", stream.read(12)) for _ in range(2)]
        assert (1, (12 << 16) | 1, 2) in events, events
        assert any(event[:2] == (2, 12 << 16) for event in events), events

    assert os.getuid() == 1001
    upstream = Path("/run/halmasuit-niri/upstream")
    first = upstream.read_text()
    with socket.socket(socket.AF_UNIX) as peer:
        roundtrip(peer, first)
        print("first sync complete", flush=True)
        peer.settimeout(60)
        assert peer.recv(1) == b"", "old connection still active"
    assert not Path(first).exists(), first
    print("old connection retired", flush=True)
    while not (second := upstream.read_text()) or second == first:
        time.sleep(0.1)
    with socket.socket(socket.AF_UNIX) as peer:
        roundtrip(peer, second)
    print("fresh sync complete", flush=True)
  '';
in
pkgs.testers.runNixOSTest {
  name = "visual-logout-respawn";

  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine =
    { pkgs, ... }:
    {
      imports = [
        (import ./lib/lifecycle-machine.nix {
          inherit halmasuit halmasuit-session halmasuit-vm-client;
          snapshots = true;
        })
      ];

      services.halmasuit = {
        wallpaper = { type = "image"; source = ./fixtures/wallpaper.png; };
        # Keep the configured greeter alive even if the Wayland client
        # disconnects on swap. Only lease teardown should retire the tree.
        greeterCommand = "${pkgs.writeShellScript "halmasuit-logout-respawn-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          export HALMASUIT_TESTCLIENT_COLOR=#22DD77
          ${pkgs.coreutils}/bin/sleep infinity &
          ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client &
          wait
        ''}";
      };

      systemd.tmpfiles.rules = [
        # niri's own XDG_RUNTIME_DIR — owned by alice for its listening
        # socket (matches visual-niri-session).
        "d /run/halmasuit-niri 0700 alice alice -"
      ];

      virtualisation = {
        qemu.options = [ "-device virtio-keyboard-pci" ];
        memorySize = 4096;
        cores      = 4;
        diskSize   = 4096;
      };
    };

  testScript = ''
    import os
    import shlex
    import sys

    sys.path.insert(0, "${driverInputs.visual}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")

    import visual

    def fg_events():
        return [
            e["to"] for e in visual.introspect_events(machine)
            if e["event"] == "foreground_changed"
        ]

    def greeter_pids():
        """All greeter_spawned events as a list of pids in emission order."""
        return [
            e["pid"] for e in visual.introspect_events(machine)
            if e["event"] == "greeter_spawned"
        ]

    def wait_for_survivor(marker):
        machine.wait_until_succeeds(
            f"journalctl -b -u same-account-client -o cat | grep -Fx {shlex.quote(marker)}",
            timeout=30,
        )

    def live_greeter(child):
        cgroup = machine.succeed(f"cut -d: -f3 /proc/{child}/cgroup").strip()
        unit = cgroup.rsplit("/", 1)[-1]
        assert unit.startswith("halmasuit-greeter@") and unit.endswith(".service"), unit
        supervisor = int(machine.succeed(f"systemctl show -P MainPID {shlex.quote(unit)}"))
        assert supervisor > 1
        machine.succeed(f"test $(awk '/^PPid:/ {{print $2}}' /proc/{child}/status) = {supervisor}")
        machine.wait_until_succeeds(
            f"journalctl -b -u {shlex.quote(unit)} -o cat | "
            "grep -qF 'layer-shell-test-client: keyboard enter'",
            timeout=30,
        )
        descendants = [int(p) for p in machine.succeed(f"pgrep -P {child}").split()]
        assert len(descendants) == 2, descendants
        machine.succeed("test $(systemctl show -P NConnections halmasuit-greeter.socket) = 1")
        return cgroup, supervisor, child, descendants

    def assert_retired(instance):
        cgroup, supervisor, child, descendants = instance
        # Both keys must precede the diagnostic event for this exact child.
        transitions = [
            e for e in visual.introspect_events(machine)
            if e["event"] in ("greeter_spawned", "session_opened",
                              "session_client_first_frame", "greeter_terminated")
            or (e["event"] == "foreground_changed" and e["to"] == "session")
        ]
        episode = transitions[-5:]
        names = [e["event"] for e in episode]
        assert names[:1] == ["greeter_spawned"], episode
        assert sorted(names[1:3]) == ["session_client_first_frame", "session_opened"], episode
        assert names[3:] == ["greeter_terminated", "foreground_changed"], episode
        assert episode[0]["pid"] == episode[3]["pid"] == child, episode
        pids = [supervisor, child, *descendants]
        machine.wait_until_succeeds(
            " && ".join(f"test ! -d /proc/{pid}" for pid in pids)
            + f" && test ! -d {shlex.quote('/sys/fs/cgroup' + cgroup)}"
            + " && test $(systemctl show -P NConnections halmasuit-greeter.socket) = 0",
            timeout=30,
        )

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")

    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF scanout_active", timeout=30
    )
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -qF client_first_frame", timeout=30
    )
    machine.wait_until_succeeds("busctl --system status org.halmasuit", timeout=30)

    # ── Initial greeter spawn ──────────────────────────────────────
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF foreground_changed", timeout=30
    )
    assert "greeter" in fg_events(), f"expected greeter foreground; got {fg_events()}"

    first_greeter_pids = greeter_pids()
    assert len(first_greeter_pids) == 1, (
        f"expected one initial greeter, got {first_greeter_pids}"
    )
    greeter_pid_1 = first_greeter_pids[-1]
    first_instance = live_greeter(greeter_pid_1)
    machine.succeed("test $(systemctl show -P ActiveState halmasuit-session.service) = inactive")
    print(f"PASS: initial greeter service, pid={greeter_pid_1}")

    halmasuit_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()

    # ── First login arc ────────────────────────────────────────────
    machine.succeed("printf 'testpassword' > /tmp/alice.pw")
    machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
    machine.succeed("chmod 600 /tmp/alice.pw")
    machine.succeed(
        "runuser -u halmasuit-greeter -- "
        "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
        "--password-file /tmp/alice.pw "
        "--cmd ${sessionCmd} "
        "--timeout 20"
    )

    # niri runs as the broker-launched session and paints a buffer →
    # swap_gate fires Swap → foreground_changed → Session.
    machine.wait_until_succeeds("pgrep -x niri", timeout=60)
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF "
        "'xdg_toplevel mapped as fullscreen foreground'",
        timeout=60,
    )
    # The map log fires in `new_toplevel` at role-creation, BEFORE the
    # session client commits its first buffer. The foreground swap is
    # gated on that first buffer (`session_first_frame`), so it lands a
    # beat later. Wait for the foreground_changed→session transition
    # itself (state-based polling, not a sleep) before asserting
    # ordering, so the assert never races the buffer commit.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | "
        "grep foreground_changed | grep -q session",
        timeout=60,
    )
    assert fg_events()[:2] == ["greeter", "session"], (
        f"foreground ordering wrong: {fg_events()}"
    )
    assert_retired(first_instance)
    machine.succeed("systemctl is-active halmasuit-session.service")
    print("PASS: first login arc swap fired (foreground=session)")
    machine.succeed("systemd-run --unit=same-account-client --uid=alice ${survivor}")
    wait_for_survivor("first sync complete")

    # ── Trigger logout: SIGKILL niri ───────────────────────────────
    # Broker is the sole reaper; niri's death → SessionEnded →
    # compositor Revert.
    machine.succeed("pkill -KILL -x niri")
    print("PASS: SIGKILL'd niri to trigger SessionEnded")

    # ── Respawn assertion ──────────────────────────────────────────
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -F session_ended && "
        "test $(journalctl -u halmasuit -o cat | grep -cF greeter_spawned) -ge 2",
        timeout=60,
    )
    assert fg_events() == ["greeter", "session", "greeter"], fg_events()
    wait_for_survivor("old connection retired")
    assert len(greeter_pids()) == 2, greeter_pids()
    greeter_pid_2 = greeter_pids()[-1]
    assert greeter_pid_2 != greeter_pid_1
    second_instance = live_greeter(greeter_pid_2)
    assert second_instance[0] != first_instance[0], (first_instance, second_instance)

    # The second lease must stay live across the PAM broker's idle exit.
    machine.wait_until_succeeds(
        "test $(systemctl show -P ActiveState halmasuit-session.service) = inactive",
        timeout=120,
    )
    machine.succeed("systemctl is-active halmasuit-session.socket")
    assert live_greeter(greeter_pid_2) == second_instance
    print(f"PASS: fresh greeter pid={greeter_pid_2} survived broker idle exit")

    # halmasuit's pid is unchanged.
    halmasuit_pid_after = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()
    assert halmasuit_pid == halmasuit_pid_after, (
        f"halmasuit restarted across logout/respawn: "
        f"{halmasuit_pid} -> {halmasuit_pid_after}"
    )
    print(f"PASS: halmasuit pid {halmasuit_pid} continuous across logout/respawn")

    # ── Second login arc (separate desktop and leader) ────────────
    initial_session_opened = int(machine.succeed(
        "journalctl -u halmasuit -o cat | grep -cF session_opened || true"
    ).strip() or "0")
    assert initial_session_opened >= 1, "lost track of session_opened count"

    machine.succeed(
        "runuser -u halmasuit-greeter -- "
        "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
        "--password-file /tmp/alice.pw "
        "--cmd ${orphanCmd} "
        "--timeout 20"
    )

    machine.wait_until_succeeds(
        f"test $(journalctl -u halmasuit -o cat | "
        f"grep -cF session_opened) -gt {initial_session_opened}",
        timeout=120,
    )
    machine.wait_until_succeeds(
        "test $(journalctl -u halmasuit -o cat | grep foreground_changed | grep -c session) -ge 2",
        timeout=60,
    )
    assert fg_events() == ["greeter", "session", "greeter", "session"], fg_events()
    assert greeter_pids() == [greeter_pid_1, greeter_pid_2], greeter_pids()
    assert_retired(second_instance)
    wait_for_survivor("fresh sync complete")
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {halmasuit_pid}")
    print("PASS: second login reached session_opened and retired its greeter on swap")

    # The only xdg toplevel disappears, but its broker leader is still
    # alive. No new greeter or authentication may start in this interval.
    machine.succeed("test -s /run/halmasuit-niri/window-pid")
    leader = int(machine.succeed("cat /run/halmasuit-niri/leader-pid"))
    machine.succeed("kill -TERM $(cat /run/halmasuit-niri/window-pid)")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | "
        "grep -qF 'primary desktop lost; awaiting broker session end'",
        timeout=30,
    )
    machine.succeed(f"test -d /proc/{leader}")
    machine.succeed("systemctl is-active halmasuit-session.service")
    assert greeter_pids() == [greeter_pid_1, greeter_pid_2], greeter_pids()
    probe = (
        "import socket; s=socket.socket(socket.AF_UNIX); s.settimeout(5); "
        "s.connect('/run/halmasuit/greetd.sock'); assert not s.recv(1)"
    )
    machine.succeed(
        "runuser -u halmasuit-greeter -- ${pkgs.python3}/bin/python3 -c "
        + shlex.quote(probe)
    )
    assert greeter_pids() == [greeter_pid_1, greeter_pid_2], greeter_pids()
    machine.succeed("test ! -e $(cat /run/halmasuit-niri/upstream)")
    print("PASS: orphaned leader holds seat closed after primary loss")

    # No Wayland client has focus. The system shortcut must still reach
    # a normal console login without ending the session or reopening auth.
    active_vt = "cat /sys/class/tty/tty0/active"
    assert machine.succeed(active_vt).strip() == "tty1"
    machine.send_key("ctrl-alt-f2")
    machine.wait_until_succeeds(f'test "$({active_vt})" = tty2', timeout=30)
    machine.wait_for_unit("getty@tty2.service", timeout=30)
    machine.succeed("journalctl -b -u halmasuit -o cat | grep -F VT_RELSIG_HANDLED")
    machine.succeed(f"test -d /proc/{leader}")
    machine.send_key("ctrl-alt-f1")
    machine.wait_until_succeeds(f'test "$({active_vt})" = tty1', timeout=30)
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat | grep -F VT_ACQSIG_HANDLED", timeout=30
    )
    machine.succeed(f"test -d /proc/{leader}", "systemctl is-active halmasuit-session.service")
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {halmasuit_pid}")
    assert greeter_pids() == [greeter_pid_1, greeter_pid_2], greeter_pids()
    machine.succeed(
        "runuser -u halmasuit-greeter -- ${pkgs.python3}/bin/python3 -c "
        + shlex.quote(probe)
    )
    print("PASS: console round trip preserved the orphaned session and seat reservation")

    machine.succeed(f"kill -TERM {leader}")
    machine.wait_until_succeeds(
        "test $(journalctl -u halmasuit -o cat | grep -cF greeter_spawned) -ge 3",
        timeout=60,
    )
    assert len(greeter_pids()) == 3, greeter_pids()
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {halmasuit_pid}")
    print("PASS: broker teardown released the seat and respawned greeter")

    # No-flash invariant over the entire arc.
    visual.assert_no_flash_stream(machine)

    print("visual-logout-respawn: ALL ASSERTIONS PASSED")
  '';
}
