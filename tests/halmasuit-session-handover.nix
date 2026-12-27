# tests/halmasuit-session-handover.nix — the production session path:
# a session launched the way a real greeter launches it reaches
# halmasuit and becomes a logind session.
#
# DMS's greeter starts the command from the session's .desktop entry
# with nothing but `XDG_SESSION_TYPE` in its env. Under halmasuit that
# entry is the module's `halmasuit-niri` session (`niriSession`), which
# starts niri as a systemd user service, nested in halmasuit. The
# session only works when the broker's PAM session registers with
# logind (pam_systemd: XDG_RUNTIME_DIR, the user manager), the session
# leader's env carries halmasuit's WAYLAND_DISPLAY into that manager,
# and niri's own display then replaces it there for the services that
# graphical-session.target starts. This test drives a real greetd
# full-auth whose start_session command is `halmasuit-niri-session`,
# with no env of its own, and asserts:
#   - niri runs as the authenticated user and halmasuit swaps the
#     foreground to it (greeter → session), PID continuous;
#   - the user unit receives a fresh halmasuit socket per login,
#     and each socket disappears on logout;
#   - the user has a logind session of type wayland on seat0 that is
#     active;
#   - the user manager's WAYLAND_DISPLAY is niri's socket and
#     graphical-session.target is active;
#   - hosted niri exposes both DRM heads with independent workspaces
#     and can move a window and fullscreen it on just the second head;
#   - a paced client inside niri gets presentation feedback with the
#     right connector, refresh period and monotonic times on each head;
#   - the user's shell (DMS, a user unit wanted by
#     graphical-session.target, as home-manager installs it) starts
#     and maps its layer surfaces in the nested niri;
#   - keyboard input reaches niri and its child can write to the
#     mounted home as alice;
#   - DMS locks niri through ext-session-lock, consumes the keyboard
#     during authentication, then returns it to the same desktop;
#   - a clean logout returns to the greeter and a second login passes
#     the same checks without a restart or flash.
#
# Alice has no greeter group membership. The renderer authorizes her
# session connection by peer UID and login.

{
  system,
  nixpkgs,
  niri-flake,
  niri-hosted,
  dms-hosted,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-toplevel-test-client,
  halmasuit-vm-client,
}:

let
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  traceClient = import ./lib/trace-client.nix pkgs;

  # Capture only the display inherited by the systemd user service,
  # before niri imports its own socket into the user manager.
  recordDisplay = pkgs.writeShellScript "record-niri-display" ''
    set -eu
    printf '%s' "$WAYLAND_DISPLAY" > "$XDG_RUNTIME_DIR/niri.upstream"
    exec ${niri-hosted}/bin/niri "$@"
  '';

  # The niri unit's PATH has no sh for spawn-sh. Use an absolute
  # executable so the session itself writes the marker with its own HOME.
  recordInput = pkgs.writeShellScript "record-input" ''
    echo "$NIRI_SOCKET" >> "$HOME/handover"
  '';

  # Minimal system niri config: no autostart, no animations.
  niriConfig = ''
    input {
        keyboard {
            xkb {
            }
        }
    }

    layout {
    }

    animations {
        off
    }

    binds {
        F8 repeat=false { spawn "${recordInput}"; }
        q { quit skip-confirmation=true; }
    }
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-session-handover";

  skipTypeCheck = true;

  nodes.machine =
    { pkgs, ... }:
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
        niri-flake.nixosModules.niri
      ];

      programs.niri.enable  = true;
      programs.niri.package = niri-hosted;
      services.halmasuit.niriSession = {
        enable  = true;
        package = traceClient "niri" recordDisplay;
      };
      environment.etc."niri/config.kdl".text = niriConfig;

      services.halmasuit = {
        enable          = true;
        package         = halmasuit;
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        wallpaper       = { type = "image"; source = ./fixtures/wallpaper.png; };
        greeterCommand = "${pkgs.writeShellScript "halmasuit-handover-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
        ''}";
      };

      users.users.alice = {
        isNormalUser = true;
        uid          = 1001;
        group        = "alice";
        password     = "testpassword";
        # DMS execs `qs` from PATH. On gnomon it is in the per-user
        # profile, reached through the login PATH the session imports
        # into the user manager; the same here.
        packages     = [ pkgs.quickshell dms-hosted ];
      };
      users.groups.alice.gid = 1001;

      users.users.halmasuit-greeter = {
        isSystemUser = true;
        uid          = 999;
        group        = "halmasuit-greeter";
      };
      users.groups.halmasuit-greeter.gid = 999;
      users.users.halmasuit-compositor = {
        isSystemUser = true;
        uid          = 998;
        group        = "halmasuit-greeter";
      };

      environment.systemPackages = [ halmasuit-vm-client ];
      security.pam.services.dankshell = {};
      systemd.tmpfiles.rules = [ "d /run/hsnap 0700 halmasuit-compositor halmasuit-greeter -" ];
      systemd.services.halmasuit.serviceConfig.ReadWritePaths = [ "/run/hsnap" ];

      # The user's shell, as home-manager's DMS module installs it on
      # gnomon: started by graphical-session.target, so it starts only
      # once niri's display is in the user manager. Raw unit text, as
      # home-manager writes it: a NixOS-declared service would carry a
      # fixed Environment=PATH, while this one inherits the user
      # manager's PATH, which the session imports from the login shell.
      systemd.user.units."dms.service" = {
        wantedBy = [ "graphical-session.target" ];
        text = ''
          [Unit]
          PartOf=graphical-session.target
          After=graphical-session.target

          [Service]
          Environment=QS_DISABLE_CRASH_HANDLER=1
          Environment=QT_QUICK_BACKEND=software
          ExecStart=${traceClient "dms" "${dms-hosted}/bin/dms"}/bin/dms run --session
        '';
      };

      # VM substrate only: the headless virtio-gpu has no usable
      # EGL device, so niri renders through llvmpipe. The user manager
      # reads these through pam_env, the way any session variable
      # reaches a systemd user service.
      environment.sessionVariables = {
        LIBGL_ALWAYS_SOFTWARE       = "1";
        GALLIUM_DRIVER              = "llvmpipe";
        MESA_LOADER_DRIVER_OVERRIDE = "llvmpipe";
        LIBGL_DRI3_DISABLE          = "1";
      };

      # Headless QEMU leaves the second connector disconnected by default.
      boot.kernelParams = [ "video=Virtual-2:1024x768@60e" ];
      boot.kernelModules = [ "uinput" ];
      virtualisation = {
        # Model a fresh @home. A late mount hides the directory that
        # NixOS creates for alice during user activation.
        fileSystems."/home" = {
          neededForBoot = true;
          device = "tmpfs";
          fsType = "tmpfs";
          options = [ "mode=0755" ];
        };
        memorySize = 4096;
        cores      = 4;
        diskSize   = 4096;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci,max_outputs=2"
        ];
      };
    };

  testScript = ''
    import json
    import re
    import shlex
    import sys
    import time

    sys.path.insert(0, "${./lib}")
    import pacing
    import visual
    import wayland_handover

    runtime = "/run/user/1001"

    def wire(name):
        return machine.succeed(f"cat {runtime}/{name}.wire")

    def wait_for_event(name, count, timeout=60):
        machine.wait_until_succeeds(
            f"test $(journalctl -b -u halmasuit -o cat | grep -cF {name}) -ge {count}",
            timeout=timeout,
        )

    def check_foreground(expected):
        actual = [
            e["to"] for e in visual.introspect_events(machine)
            if e["event"] == "foreground_changed"
        ]
        assert actual == expected, f"foreground ordering wrong: {actual}"

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.succeed("findmnt -M /home -t tmpfs", "test -d /home/alice")
    machine.wait_for_unit("halmasuit.service")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF scanout_active", timeout=30
    )
    wait_for_event("foreground_changed", 1)
    check_foreground(["greeter"])
    bindings = machine.succeed(
        "journalctl -b -u halmasuit -o cat | grep -F 'connector bound to dedicated CRTC'"
    )
    heads = [json.loads(line)["fields"] for line in bindings.splitlines()]
    assert [h["connector"] for h in heads] == ["Virtual-1", "Virtual-2"], heads
    left, right = heads
    assert left["crtc"] != right["crtc"] and (left["x"], right["x"]) == (0, left["mode_w"]), heads
    machine.succeed(
        'test "$(stat -c %u:%g:%a /run/halmasuit)" = 998:999:2755',
        'test "$(stat -c %u:%g:%a /run/halmasuit/wayland-0)" = 998:999:660',
    )
    halmasuit_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()

    machine.succeed("printf 'testpassword' > /tmp/alice.pw")
    machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
    machine.succeed("chmod 600 /tmp/alice.pw")

    def niri_msg(socket):
        return f"runuser -u alice -- env NIRI_SOCKET={shlex.quote(socket)} ${niri-hosted}/bin/niri msg"

    def active_workspaces(msg):
        workspaces = json.loads(machine.succeed(f"{msg} -j workspaces"))
        active = [w for w in workspaces if w["is_active"]]
        assert len(active) == 2 and len({w["id"] for w in active}) == 2, workspaces
        by_output = {w["output"]: w for w in active}
        assert by_output.keys() == {"Virtual-1", "Virtual-2"}, workspaces
        return by_output

    def check_heads(msg):
        outputs = json.loads(machine.succeed(f"{msg} -j outputs"))
        assert outputs.keys() == {"Virtual-1", "Virtual-2"}, outputs
        for head in heads:
            name = head["connector"]
            output = outputs[name]
            assert output["name"] == name and output["current_mode"] is not None, output
            mode = output["modes"][output["current_mode"]]
            size = (head["mode_w"], head["mode_h"])
            assert (mode["width"], mode["height"]) == size, (head, output)
            assert mode["refresh_rate"] == head["mode_millihz"] > 0, (head, output)
            logical = output["logical"]
            assert (logical["x"], logical["y"], logical["scale"]) == (head["x"], 0, 1), output
            assert (logical["width"], logical["height"]) == size, (head, output)
        active_workspaces(msg)
        print("Hosted outputs", outputs)

    def check_window_move(msg):
        # Wait for the actual client commits, not just action acknowledgements.
        def wait_window(workspace, size=None):
            deadline = time.monotonic() + 30
            while True:
                windows = json.loads(machine.succeed(f"{msg} -j windows"))
                for window in windows:
                    if (window["app_id"] == "halmasuit.test.toplevel"
                            and window["workspace_id"] == workspace
                            and (size is None or window["layout"]["window_size"] == size)):
                        return window
                assert time.monotonic() < deadline, (workspace, size, windows)
                time.sleep(0.2)

        machine.succeed(
            f"{msg} action focus-monitor Virtual-1",
            f"{msg} action spawn -- ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client",
        )
        active = active_workspaces(msg)
        window_id = wait_window(active["Virtual-1"]["id"])["id"]
        target = active["Virtual-2"]["id"]
        machine.succeed(f"{msg} action move-window-to-monitor --id {window_id} Virtual-2")
        moved = wait_window(target)
        assert moved["id"] == window_id, moved
        size = [right["mode_w"], right["mode_h"]]
        assert moved["layout"]["window_size"] != size, moved
        machine.succeed(f"{msg} action fullscreen-window --id {window_id}")
        full = wait_window(target, size)
        assert full["id"] == window_id and full["layout"]["tile_size"] == size, full
        assert full["layout"]["window_offset_in_tile"] == [0, 0], full
        active = active_workspaces(msg)
        assert active["Virtual-2"]["id"] == target, active
        assert active["Virtual-2"]["active_window_id"] == window_id, active
        assert active["Virtual-1"]["active_window_id"] != window_id, active
        machine.succeed(f"{msg} action close-window --id {window_id}")

    def login(attempt):
        machine.wait_until_succeeds(
            "test $(journalctl -b -o cat | grep -cF 'layer-shell-test-client: keyboard enter')"
            f" -ge {attempt}", timeout=30,
        )
        machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
            "--password-file /tmp/alice.pw "
            "--cmd halmasuit-niri-session "
            "--timeout 20"
        )

        wait_for_event("session_opened", attempt)
        machine.wait_until_succeeds("pgrep -u alice -x niri", timeout=90)

        # The user manager holds a `manager`-class session of its own; the
        # login is the `user`-class one.
        sessions = {
            sid: machine.succeed(
                f"loginctl show-session {sid} -p Type -p Class -p Seat -p Active -p State"
            )
            for sid in machine.succeed(
                "loginctl show-user alice -p Sessions --value"
            ).split()
        }
        logins = [sid for sid, p in sessions.items() if "Class=user" in p.splitlines()]
        assert len(logins) == 1, f"expected one user-class logind session for alice: {sessions}"
        session = logins[0]
        props = sessions[session]
        print(props)
        for want in ("Type=wayland", "Class=user", "Seat=seat0", "Active=yes"):
            assert want in props.splitlines(), f"alice's session lacks {want}: {props}"

        # niri imports its display before the graphical target starts.
        machine.wait_until_succeeds(
            "systemctl --user -M alice@ is-active graphical-session.target", timeout=60
        )
        upstream = machine.succeed(f"cat {runtime}/niri.upstream")
        assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", upstream), (
            f"niri received an invalid upstream display on login {attempt}: {upstream!r}"
        )
        machine.succeed(f"test -S {upstream}")
        user_env = machine.succeed("systemctl --user -M alice@ show-environment")
        displays = [l for l in user_env.splitlines() if l.startswith("WAYLAND_DISPLAY=")]
        assert len(displays) == 1 and displays[0].startswith("WAYLAND_DISPLAY=wayland-"), (
            f"alice's user manager should hold niri's display: {displays}"
        )
        machine.wait_until_succeeds(
            "systemctl --user -M alice@ is-active dms.service", timeout=60
        )
        niri_socket = next(
            l.split("=", 1)[1] for l in user_env.splitlines() if l.startswith("NIRI_SOCKET=")
        )
        # DMS draws its bar and widgets as layer surfaces of the nested niri.
        msg = niri_msg(niri_socket)
        layers = f"{msg} layers"
        # The hosted shell gives its bar a DMS namespace. Its desktop
        # wallpaper (the generic Quickshell layer) is intentionally absent.
        machine.succeed(layers)
        machine.wait_until_succeeds(f"{layers} | grep -E 'dms:(bar|dankisland)'", timeout=120)
        print(machine.succeed(layers))
        check_heads(msg)

        wayland_handover.assert_session_map(wire("niri"), heads)
        # A stale file from the previous login cannot satisfy this keypress.
        machine.send_key("f8")
        machine.wait_until_succeeds(
            f"grep -Fxq {shlex.quote(niri_socket)} /home/alice/handover", timeout=30
        )
        machine.succeed(
            "test $(stat -c %U /home/alice/handover) = alice",
            "test $(findmnt -n -o TARGET -T /home/alice/handover) = /home",
        )
        print(f"Session {session} wrote {niri_socket} to alice's mounted home")
        return session, niri_socket, upstream

    def logout(attempt, session, upstream):
        machine.send_key("q")
        wait_for_event("session_ended", attempt)
        wait_for_event("greeter_spawned", attempt + 1)
        machine.succeed(f"test ! -e {upstream}", "test -S /run/halmasuit/wayland-0")
        machine.wait_until_fails(f"loginctl show-session {session}", timeout=30)

    first_session, first_socket, first_display = login(1)
    check_foreground(["greeter", "session"])

    visual.wait_scene_settled(machine)
    visual.capture(machine, "desktop")
    lock = (
        "systemd-run --user -M alice@ --quiet --pipe --wait --collect "
        "${dms-hosted}/bin/dms ipc call lock "
    )
    machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=30)
    machine.succeed(lock + "lock")
    machine.wait_until_succeeds(f"grep -qF '.locked()' {runtime}/dms.wire", timeout=30)
    machine.succeed(lock + "isLocked | grep -x true")
    machine.wait_until_succeeds(
        f"test $(grep -cF '.get_lock_surface(' {runtime}/dms.wire) -eq 2", timeout=30
    )
    visual.wait_scene_settled(machine)
    visual.capture(machine, "locked")
    # Niri gives keyboard focus to the lock surface under the pointer.
    # Cross the seam and return before typing, regardless of surface creation order.
    width = left["mode_w"] + right["mode_w"]
    height = max(left["mode_h"], right["mode_h"])
    for head in (right, left):
        x = head["x"] + head["mode_w"] // 2
        y = head["mode_h"] // 2
        machine.succeed(
            "${pkgs.python3}/bin/python3 -I ${./lib/uinput_pointer.py} "
            f"{width} {height} {x} {y} move"
        )
    # assert_lock_cycle checks mapping and keyboard focus for both heads.
    check_foreground(["greeter", "session"])
    # Use a non-text binding. Niri intercepts bound letters even when
    # the action itself is disabled during lock.
    machine.send_key("f8")
    machine.send_chars("badpassword")
    machine.send_key("ret")
    # Wait for the failed PAM conversation to finish (including its
    # failure delay) before typing into the next prompt.
    failure = (
        "journalctl -b -o json --output-fields=_PID "
        "--grep='pam_unix.dankshell:auth.*authentication failure' -n1"
    )
    machine.wait_until_succeeds(failure + " | grep -q _PID", timeout=20)
    failed_prompt = int(json.loads(machine.succeed(failure))["_PID"])
    machine.wait_until_fails(f"test -d /proc/{failed_prompt}", timeout=10)
    machine.succeed(lock + "isLocked | grep -x true")
    machine.fail(f"grep -qF '.unlock_and_destroy()' {runtime}/dms.wire")
    visual.wait_scene_settled(machine)
    machine.send_chars("testpassword")
    machine.send_key("ret")
    machine.wait_until_succeeds(f"grep -qF '.unlock_and_destroy()' {runtime}/dms.wire", timeout=30)
    machine.succeed(lock + "isLocked | grep -x false")
    wayland_handover.assert_lock_cycle(wire("dms"))
    machine.succeed(
        f"test -S {shlex.quote(first_socket)}",
        f"test $(loginctl show-session {first_session} -p Active --value) = yes",
        "test $(wc -l < /home/alice/handover) = 1",
    )
    machine.send_key("f8")
    machine.wait_until_succeeds("test $(wc -l < /home/alice/handover) -ge 2")
    check_foreground(["greeter", "session"])

    visual.wait_scene_settled(machine)
    visual.capture(machine, "unlocked")
    msg = niri_msg(first_socket)
    check_window_move(msg)
    # The user manager carries niri's inner WAYLAND_DISPLAY. Run to exit
    # on each focused head before changing focus or tearing down the session.
    for head in heads:
        name = head["connector"]
        machine.succeed(f"{msg} action focus-monitor {name}")
        pacing.measure(
            machine,
            "systemd-run --user -M alice@ --quiet --pipe --wait --collect /run/current-system/sw/bin/env",
            "${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client",
            f"{runtime}/{name}.jsonl", name, head["mode_millihz"], frames=16,
        )
        samples = (machine.out_dir / f"{name}.jsonl").read_text().splitlines()
        pacing.assert_relayed(samples, wire("niri"))
    logout(1, first_session, first_display)
    check_foreground(["greeter", "session", "greeter"])
    ended = [e for e in visual.introspect_events(machine) if e["event"] == "session_ended"]
    assert [e["outcome"] for e in ended] == [{"exited": {"code": 0}}], ended

    second_session, second_socket, second_display = login(2)
    assert second_session != first_session and second_socket != first_socket
    assert second_display != first_display, f"reused login display: {second_display}"
    machine.succeed(f"test ! -e {first_display}")
    writes = machine.succeed("cat /home/alice/handover").splitlines()
    assert writes == [first_socket, first_socket, second_socket], writes

    pid_now = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()
    assert pid_now == halmasuit_pid, (
        f"halmasuit restarted across the swap: {halmasuit_pid} -> {pid_now}"
    )

    events = visual.introspect_events(machine)
    visual.assert_no_flash_stream(machine, events=events)
    transitions = [event["to"] for event in events if event["event"] == "foreground_changed"]
    assert transitions == ["greeter", "session", "greeter", "session"], transitions
    keys = []
    for event in events:
        if event["event"] in ("session_opened", "session_client_first_frame"):
            keys.append(event["event"])
        elif event["event"] == "foreground_changed":
            if event["to"] == "session":
                assert sorted(keys) == ["session_client_first_frame", "session_opened"], keys
            keys.clear()

    logout(2, second_session, second_display)
    check_foreground(["greeter", "session", "greeter", "session", "greeter"])
    visual.assert_no_flash_stream(machine)
    print("halmasuit-session-handover: ALL ASSERTIONS PASSED")
  '';
}
