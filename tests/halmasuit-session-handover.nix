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
#   - a nested client receives each mouse button code once per press
#     and release, including both pairs of navigation buttons;
#   - DMS locks niri through ext-session-lock, consumes the keyboard
#     during authentication, then returns it to the same desktop.
#     The wallpaper cue stays locked until the successful unlock.
#   - additional niri and Sway desktops open in the background, take
#     input in launch order and exit when the primary logs out;
#   - a clean logout returns to the greeter and a second login passes
#     the same checks without a restart or flash;
#   - losing the unit's MainPID during start-post after the greeter
#     exits restores a focused greeter and allows a fresh login.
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
  driverInputs = import ./driver-inputs.nix pkgs.lib;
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
    # Hold the real unit in ExecStartPost without ever painting.
    if [ -e /run/hold-niri-start ]; then
      exec ${pkgs.coreutils}/bin/sleep infinity
    fi
    exec ${niri-hosted}/bin/niri "$@"
  '';

  # Resolve this by name, just like a user's terminal or launcher binding.
  recordInput = pkgs.writeShellScriptBin "record-input" ''
    echo "$NIRI_SOCKET" >> "$HOME/handover"
  '';

  # Read each additional desktop's own IPC socket from a child. The
  # transient unit may be running a launcher, so get the compositor
  # PID from the socket itself for the logout check.
  desktopProbe = pkgs.writeScript "desktop-probe" ''
    #!${pkgs.python3}/bin/python3
    import os
    import socket
    import struct
    import sys
    from pathlib import Path

    name, variable, color = sys.argv[1:]
    ipc = os.environ[variable]
    with socket.socket(socket.AF_UNIX) as client:
        client.connect(ipc)
        creds = client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("iII"))
        pid, uid, _ = struct.unpack("iII", creds)
        assert pid > 0 and uid == os.getuid(), (pid, uid)
    path = Path(os.environ["XDG_RUNTIME_DIR"]) / name
    path.with_suffix(".ipc").write_text(f"{pid} {ipc}")
    os.environ["HALMASUIT_TESTCLIENT_COLOR"] = color
    with path.with_suffix(".paint").open("w") as log:
        os.dup2(log.fileno(), 2)
    os.execl("${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client", "probe")
  '';

  rejectGreeter = pkgs.writeScript "wallpaper-peer-check" ''
    #!${pkgs.python3}/bin/python3
    import socket
    import sys
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(5)
        peer.connect(sys.argv[1] + ".wallpaper")
        assert peer.recv(1) == b"", "greeter admitted to a login's feed"
  '';

  swayConfig = pkgs.writeText "handover-sway.conf" ''
    xwayland disable
    default_border none
    exec halmasuit-wallpaper
    exec ${desktopProbe} sway SWAYSOCK 22aaff
    bindsym --no-repeat F8 exec ${pkgs.writeShellScript "record-sway-input" ''
      echo "$SWAYSOCK" >> "$HOME/handover"
    ''}
  '';

  # Minimal system niri config: no autostart, no animations.
  niriConfig = ''
    input {
        focus-follows-mouse
        warp-mouse-to-focus
        keyboard {
            xkb {
            }
        }
    }

    output "Virtual-2" {
        variable-refresh-rate on-demand=true
    }

    window-rule {
        variable-refresh-rate "fullscreen-only"
    }

    layout {
    }

    animations {
        off
    }

    binds {
        F8 repeat=false { spawn "record-input"; }
        q { quit skip-confirmation=true; }
    }
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-session-handover";

  skipTypeCheck = true;
  extraPythonPackages = ps: [ ps.pillow ];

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
      environment.etc."niri/fixed.kdl".text = niriConfig + ''
        window-rule {
            match app-id="^halmasuit[.]test[.]toplevel$"
            variable-refresh-rate false
        }
      '';

      services.halmasuit = {
        enable           = true;
        multipleDesktops = true;
        rendering.fullscreenVrr = true;
        package          = halmasuit;
        session.package  = halmasuit-session;
        greeterUid       = 999;
        greeterGroup     = "halmasuit-greeter";
        compositorUid    = 998;
        wallpaper        = { type = "image"; source = ./fixtures/wallpaper.png; };
        greeterCommand = "${pkgs.writeShellScript "halmasuit-handover-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          export HALMASUIT_TESTCLIENT_TAG=$$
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
        packages     = [ pkgs.quickshell dms-hosted recordInput ];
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
        # This guest uses only local sockets. Avoid the VDE transport.
        vlans = [ ];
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
    import base64
    import io
    import json
    import re
    import shlex
    import sys
    import time
    from PIL import Image

    sys.path.insert(0, "${driverInputs.handover}")
    import pacing
    import visual
    import wayland_handover

    runtime = "/run/user/1001"
    # Contact the logged-in user's manager directly. Each -M alice@
    # transport would start another PAM login for systemd-stdio-bridge,
    # competing with the real login for the lastlog database.
    alice = (
        "${pkgs.util-linux}/bin/setpriv --reuid=alice --regid=alice --init-groups "
        "env HOME=/home/alice USER=alice LOGNAME=alice "
        f"XDG_RUNTIME_DIR={runtime} DBUS_SESSION_BUS_ADDRESS=unix:path={runtime}/bus"
    )
    manager = f"{alice} systemctl --user"
    run = f"{alice} systemd-run --user --quiet --collect"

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

    def check_wallpaper_hints(expected):
        # The image fixture has no shader. Check what reached the host
        # backend alongside DMS's independent ext-session-lock trace.
        marker = shlex.quote("hosted wallpaper hint")
        wait_for_event(marker, len(expected))
        lines = machine.succeed(f"journalctl -b -u halmasuit -o cat | grep -F {marker}")
        actual = [json.loads(line)["fields"]["locked"] for line in lines.splitlines()]
        assert actual == expected, f"unexpected hosted wallpaper hints: {actual}"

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
        return f"{alice} NIRI_SOCKET={shlex.quote(socket)} ${niri-hosted}/bin/niri msg"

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

    # Wait for the actual client commits, not just action acknowledgements.
    def wait_window(msg, workspace, size=None):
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

    def spawn_window(msg):
        machine.succeed(
            f"{msg} action focus-monitor Virtual-1",
            f"{msg} action spawn -- ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client",
        )
        active = active_workspaces(msg)
        return wait_window(msg, active["Virtual-1"]["id"])

    def check_window_move(msg):
        window_id = spawn_window(msg)["id"]
        active = active_workspaces(msg)
        target = active["Virtual-2"]["id"]
        machine.succeed(f"{msg} action move-window-to-monitor --id {window_id} Virtual-2")
        moved = wait_window(msg, target)
        assert moved["id"] == window_id, moved
        size = [right["mode_w"], right["mode_h"]]
        assert moved["layout"]["window_size"] != size, moved
        # Keep the ARGB client. Niri's opaque fullscreen backdrop must
        # extend through the DMS bar's exclusive zone on this output.
        # The other head must keep receiving wallpaper callbacks.
        marker = "hosted wallpaper hidden="
        previous = wire("niri").count(marker)
        machine.succeed(f"{msg} action fullscreen-window --id {window_id}")
        full = wait_window(msg, target, size)
        assert full["id"] == window_id and full["layout"]["tile_size"] == size, full
        assert full["layout"]["window_offset_in_tile"] == [0, 0], full
        active = active_workspaces(msg)
        assert active["Virtual-2"]["id"] == target, active
        assert active["Virtual-2"]["active_window_id"] == window_id, active
        assert active["Virtual-1"]["active_window_id"] != window_id, active
        wait_for_event("halmasuit.fullscreen.entered", 1, timeout=10)
        # Virtio has no adaptive sync. Prove that the host answered both
        # heads and that a visible fullscreen hint cannot invent support.
        machine.wait_until_succeeds(
            f"test $(grep -cF '{marker}' {runtime}/niri.wire) -gt {previous}", timeout=30
        )
        trace = wire("niri")
        assert trace.split(marker)[-1].splitlines()[0] == "true output=Virtual-2"
        for name, output in json.loads(machine.succeed(f"{msg} -j outputs")).items():
            assert re.search(rf'halmasuit_refresh_v1[@#]\d+\.status\("{name}", 0, 0\)', trace), name
            assert not output["vrr_supported"] and not output["vrr_enabled"], output
        machine.succeed("journalctl -b -u halmasuit -o cat | grep 'fullscreen VRR request' | grep Virtual-2")
        # Change only the window's refresh preference. Fullscreen and
        # wallpaper coverage must survive both reloads without extra edges.
        for config, expected in [("fixed", False), ("config", True)]:
            machine.succeed(f"{msg} action load-config-file --path /etc/niri/{config}.kdl")
            machine.wait_until_succeeds(
                "journalctl -b -u halmasuit -o cat | grep 'fullscreen VRR request' "
                f"| grep Virtual-2 | tail -1 | grep -F '\"requested\":{str(expected).lower()}'",
                timeout=10,
            )
            assert wait_window(msg, target, size)["id"] == window_id
        trace = wire("niri")
        assert re.search(r'halmasuit_refresh_v1[@#]\d+\.scanout_card\(\d+\)', trace)
        preferences = re.findall(
            r'halmasuit_refresh_v1[@#]\d+\.prefer_vrr\(wl_surface[@#]\d+, "([^"]+)", ([01])\)',
            trace,
        )
        assert preferences == [("Virtual-2", "1"), ("Virtual-2", "0"), ("Virtual-2", "1")], preferences
        machine.succeed(f"{msg} action close-window --id {window_id}")
        wait_for_event("halmasuit.fullscreen.left", 1, timeout=10)
        machine.wait_until_succeeds(
            f"test $(grep -cF '{marker}' {runtime}/niri.wire) -ge {previous + 2}", timeout=30
        )
        changes = [line.splitlines()[0] for line in wire("niri").split(marker)[previous + 1:]]
        assert changes == ["true output=Virtual-2", "false output=Virtual-2"], changes
        records = machine.succeed("journalctl -b -u halmasuit -o cat | grep -F 'wallpaper cue'")
        events = [json.loads(line)["fields"] for line in records.splitlines()]
        edges = [(e["cue"], e["output"]) for e in events if ".fullscreen." in e["cue"]]
        expected = [(f"halmasuit.{scope}fullscreen.{edge}", "Virtual-2")
                    for edge in ("requested", "entered", "released", "left")
                    for scope in ("output.Virtual-2.", "")]
        assert edges == expected, edges

    def start_login(attempt):
        events = visual.introspect_events(machine)
        greeters = [e["pid"] for e in events if e["event"] == "greeter_spawned"]
        assert len(greeters) == attempt and len(set(greeters)) == attempt, greeters
        pid = greeters[-1]
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: keyboard enter'",
            timeout=30,
        )
        machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
            "--password-file /tmp/alice.pw "
            "--cmd halmasuit-niri-session "
            "--timeout 20"
        )

        wait_for_event("session_opened", attempt)
        return pid

    def logind_session():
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

        return session

    def login(attempt):
        start_login(attempt)
        machine.wait_until_succeeds("pgrep -u alice -x niri", timeout=90)
        session = logind_session()

        # niri imports its display before the graphical target starts.
        machine.wait_until_succeeds(
            f"{manager} is-active graphical-session.target", timeout=60
        )
        upstream = machine.succeed(f"cat {runtime}/niri.upstream")
        assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", upstream), (
            f"niri received an invalid upstream display on login {attempt}: {upstream!r}"
        )
        machine.succeed(f"test -S {upstream}")
        user_env = machine.succeed(f"{manager} show-environment")
        assert f"HALMASUIT_DISPLAY={upstream}" in user_env.splitlines(), upstream
        displays = [l for l in user_env.splitlines() if l.startswith("WAYLAND_DISPLAY=")]
        assert len(displays) == 1 and displays[0].startswith("WAYLAND_DISPLAY=wayland-"), (
            f"alice's user manager should hold niri's display: {displays}"
        )
        machine.wait_until_succeeds(
            f"{manager} is-active dms.service", timeout=60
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
        machine.succeed(f"test ! -e {upstream}", f"test ! -e {upstream}.wallpaper", "test -S /run/halmasuit/wayland-0")
        machine.wait_until_fails(f"loginctl show-session {session}", timeout=30)

    def check_desktops(primary, writes):
        main_pid = f"{manager} show -p MainPID --value halmasuit-niri.service"
        primary_pid = int(machine.succeed(main_pid))
        msg = niri_msg(primary)
        original = spawn_window(msg)
        assert primary_pid > 0 and original["pid"] > 0, original

        def launch(name, command):
            machine.succeed(f"{run} --pipe --wait {command}")
            machine.wait_until_succeeds(
                f"grep -q 'toplevel-test-client: painted' {runtime}/{name}.paint", timeout=60
            )
            pid, ipc = machine.succeed(f"cat {runtime}/{name}.ipc").split()
            return int(pid), ipc

        def check_input(expected):
            machine.send_key("f8")
            writes.append(expected)
            machine.wait_until_succeeds(
                f"test $(wc -l < /home/alice/handover) -ge {len(writes)}", timeout=30
            )
            actual = machine.succeed("cat /home/alice/handover").splitlines()
            assert actual == writes, (actual, writes)

        pink, green, blue = (255, 34, 170), (34, 204, 85), (34, 170, 255)

        def check_scene(name, color):
            # Snapshot reads the host's composited Virtual-1. Sample across
            # the window so a cursor or a focus border cannot hide it.
            visual.wait_scene_settled(machine)
            with Image.open(visual.capture(machine, name)) as frame:
                grid = frame.convert("RGB").resize((16, 16), Image.Resampling.NEAREST)
                counts = {rgb: count for count, rgb in grid.getcolors()}
                visible = {rgb for rgb in (pink, green, blue) if counts.get(rgb, 0) >= 16}
                assert visible == {color}, (name, color, counts)

        # Use the hosted binary directly. Only the primary service writes
        # niri.upstream and niri.wire or imports its display into systemd.
        check_scene("primary", pink)
        niri_pid, other = launch(
            "other",
            "--setenv=HALMASUIT_HOSTED=1 /run/current-system/sw/bin/env halmasuit-desktop run ${niri-hosted}/bin/niri "
            "-- ${desktopProbe} other NIRI_SOCKET 22cc55",
        )
        assert other != primary and niri_pid != primary_pid, (other, niri_pid)
        check_scene("niri-background", pink)
        check_input(primary)
        sway_pid, sway = launch(
            "sway",
            "--setenv=WLR_BACKENDS=wayland --setenv=WLR_RENDERER=pixman "
            "/run/current-system/sw/bin/env halmasuit-desktop run ${pkgs.sway}/bin/sway --config ${swayConfig}",
        )
        assert sway not in (primary, other) and sway_pid not in (primary_pid, niri_pid)
        check_scene("sway-background", pink)
        check_input(primary)

        for name, socket, color in (
            ("other-niri", other, green),
            ("sway", sway, blue),
            ("returned", primary, pink),
        ):
            machine.succeed(f"{run} --pipe --wait /run/current-system/sw/bin/env halmasuit-desktop next")
            check_scene(name, color)
            check_input(socket)

        assert int(machine.succeed(main_pid)) == primary_pid
        restored = wait_window(msg, original["workspace_id"])
        assert (restored["id"], restored["pid"]) == (original["id"], original["pid"]), restored
        machine.succeed(f"test -d /proc/{niri_pid}", f"test -d /proc/{sway_pid}")

        # Quitting the selected second Niri should restore the primary
        # without ending either the login or the remaining Sway desktop.
        machine.succeed(f"{run} --pipe --wait /run/current-system/sw/bin/env halmasuit-desktop next")
        check_input(other)
        machine.send_key("q")
        machine.wait_until_fails(f"test -d /proc/{niri_pid}", timeout=30)
        check_scene("secondary-exited", pink)
        check_input(primary)
        machine.succeed(f"test -d /proc/{sway_pid}")
        return sway_pid

    first_session, first_socket, first_display = login(1)
    check_foreground(["greeter", "session"])

    def check_pointer_warp(msg):
        pointer = "${pkgs.python3}/bin/python3 -I ${./lib/uinput_pointer.py}"
        width = left["mode_w"] + right["mode_w"]
        height = max(left["mode_h"], right["mode_h"])
        seam = right["x"]
        machine.succeed(f"{pointer} {width} {height} {seam // 2} {left['mode_h'] // 2} move")

        def focused():
            return json.loads(machine.succeed(f"{msg} -j focused-output"))["name"]

        def motions():
            return re.findall(r"wl_pointer[@#]\d+\.motion\(\d+, ([\d.]+),", wire("niri"))

        assert focused() == left["connector"] and float(motions()[-1]) < seam
        for head in (right, left):
            name = head["connector"]
            machine.succeed(f"{msg} action focus-monitor {name}")
            assert focused() == name
            before = len(motions())
            machine.succeed(f"{pointer} relative 5 0")
            xs = motions()
            assert len(xs) > before, "relative movement did not reach Niri"
            after = focused()
            print(f"Mouse nudge after focus {name}: parent x={xs[-1]}, seam={seam}, focus={after}")
            assert after == name and head["x"] <= float(xs[-1]) < head["x"] + head["mode_w"]

    def check_pointer_buttons():
        # The user manager has Niri's inner display. Cover its active
        # output and wait for focus before clicking in place.
        log = f"{runtime}/pointer-buttons"
        machine.succeed(
            f"{run} --unit=pointer-buttons --property=StandardError=truncate:{log} "
            "--setenv=HALMASUIT_TESTCLIENT_LAYER=overlay "
            "${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client"
        )
        machine.wait_until_succeeds(f"grep -qF 'pointer enter layer' {log}", timeout=30)
        machine.succeed("${pkgs.python3}/bin/python3 -I ${./lib/uinput_pointer.py} buttons")
        machine.wait_until_succeeds(f"grep -qF 'pointer release layer button=279 ' {log}", timeout=30)
        machine.succeed(f"{manager} stop pointer-buttons.service")
        events = re.findall(r"pointer (press|release) layer button=(\d+)", machine.succeed(f"cat {log}"))
        expected = [(state, str(code)) for code in range(0x110, 0x118) for state in ("press", "release")]
        assert events == expected, (events, expected)

    check_pointer_warp(niri_msg(first_socket))
    check_pointer_buttons()

    visual.wait_scene_settled(machine)
    visual.capture(machine, "desktop")
    # An outer screenshot would also pass with a transparent desktop.
    # Compare the same points through Niri's own renderer.
    msg = niri_msg(first_socket)
    machine.succeed(f"runuser -u halmasuit-greeter -- ${rejectGreeter} {first_display}")
    machine.wait_until_succeeds(f"test $({msg} layers | grep -c halmasuit-wallpaper) -eq 2")
    machine.succeed(f"{msg} action focus-monitor Virtual-1")


    def edge_pixels(frame):
        # DMS may open its release notes in the middle of either screen.
        # Compare both outer strips including the asymmetric lower artwork.
        w, h = frame.size
        strips = Image.new("RGB", (16, 16))
        for i, x in enumerate((0, w - w//6)):
            region = frame.crop((x, 0, x + w//6, h)).convert("RGB")
            strips.paste(region.resize((8, 16), Image.Resampling.NEAREST), (8*i, 0))
        return strips

    def inner(name):
        path = f"{runtime}/{name}.png"
        machine.succeed(f"{msg} action screenshot-screen --path {path}")
        machine.wait_until_succeeds(f"tail -c8 {path} | head -c4 | grep -q IEND")
        machine.copy_from_vm(path)
        with Image.open(machine.out_dir / f"{name}.png") as frame:
            return edge_pixels(frame)

    def matches(first, second):
        return sum(max(abs(a-b) for a, b in zip(x, y)) <= 2
                   for x, y in zip(first.getdata(), second.getdata()))

    with Image.open(visual.capture(machine, "system", "wallpaper-only")) as frame:
        system = edge_pixels(frame)
    count = matches(inner("inner"), system)
    assert count >= 200, f"Niri's own scene lacks system wallpaper ({count}/256)"

    # The host audit only exposes Virtual-1. Compute the second crop
    # independently from the single source spanning both physical modes.
    machine.succeed(f"{msg} action focus-monitor Virtual-2")
    with Image.open("${./fixtures/wallpaper.png}") as fixture:
        width = left["mode_w"] + right["mode_w"]
        size = (width, max(left["mode_h"], right["mode_h"]))
        desktop = fixture.resize(size, Image.Resampling.BILINEAR)
        crop = desktop.crop((right["x"], 0, width, right["mode_h"]))
        count = matches(inner("inner-right"), edge_pixels(crop))
        assert count >= 200, f"incorrect second wallpaper viewport ({count}/256)"
    machine.succeed(f"{msg} action focus-monitor Virtual-1")

    # A user source can replace the layer without replacing the host.
    # SIGKILL exercises loss without a cleanup request from the provider.
    stamp = Image.new("RGB", (16, 16), (91, 239, 172))
    png = io.BytesIO()
    stamp.save(png, format="PNG")
    payload = base64.b64encode(png.getvalue()).decode()
    machine.succeed(f"echo {payload} | base64 -d >/tmp/user.png")
    machine.succeed(f"{run} --unit=wallpaper-source /run/current-system/sw/bin/halmasuit-wallpaper --provide /tmp/user.png")

    def await_pixels(label, expected):
        for attempt in range(12):
            if matches(inner(f"{label}-{attempt}"), expected) >= 200:
                return
            time.sleep(0.5)
        raise AssertionError(f"no {label} pixels in the inner scene")

    await_pixels("delegated", stamp)
    with Image.open(visual.capture(machine, "still-system", "wallpaper-only")) as frame:
        assert matches(edge_pixels(frame), system) == 256
    machine.succeed(f"{manager} kill -s KILL wallpaper-source.service")
    await_pixels("restored", system)

    lock = (
        f"{run} --pipe --wait "
        "${dms-hosted}/bin/dms ipc call lock "
    )
    machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=30)
    machine.succeed(lock + "lock")
    machine.wait_until_succeeds(f"grep -qF '.locked()' {runtime}/dms.wire", timeout=30)
    machine.succeed(lock + "isLocked | grep -x true")
    check_wallpaper_hints([True])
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
    check_wallpaper_hints([True])
    visual.wait_scene_settled(machine)
    machine.send_chars("testpassword")
    machine.send_key("ret")
    machine.wait_until_succeeds(f"grep -qF '.unlock_and_destroy()' {runtime}/dms.wire", timeout=30)
    machine.succeed(lock + "isLocked | grep -x false")
    wayland_handover.assert_lock_cycle(wire("dms"))
    check_wallpaper_hints([True, False])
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
            f"{run} --pipe --wait /run/current-system/sw/bin/env",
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

    sway_pid = check_desktops(second_socket, writes)
    # A second Niri setting its initial title in the background must
    # not produce another foreground title change.
    check_wallpaper_hints([True, False])
    logout(2, second_session, second_display)
    machine.wait_until_fails(f"test -d /proc/{sway_pid}", timeout=30)
    assert machine.succeed("cat /home/alice/handover").splitlines() == writes
    check_foreground(["greeter", "session", "greeter", "session", "greeter"])
    visual.assert_no_flash_stream(machine)

    # Model a greeter that exits on greetd success, then an EGL startup
    # failure before Niri invokes its ready command. Keep PAM, the unit,
    # its ExecStartPost and the broker-launched session leader real.
    machine.succeed("touch /run/hold-niri-start")
    exiting_greeter = start_login(3)
    unit = "halmasuit-niri.service"
    machine.wait_until_succeeds(
        f"{manager} show -P SubState {unit} | grep -x start-post", timeout=30
    )
    failed_session = logind_session()
    waiter = int(machine.succeed(f"{manager} show -P ControlPID {unit}"))
    assert waiter > 1, waiter
    failed_display = machine.succeed(f"cat {runtime}/niri.upstream")
    machine.succeed(f"test -S {failed_display}", f"test ! -e {runtime}/halmasuit-niri.ready")
    machine.succeed(f"kill -TERM {exiting_greeter}")
    machine.wait_until_succeeds(
        "test $(systemctl show -P NConnections halmasuit-greeter.socket) = 0", timeout=10
    )
    machine.succeed("rm /run/hold-niri-start", f"{manager} kill --kill-whom=main -s KILL {unit}")
    machine.wait_until_fails(f"test -d /proc/{waiter}", timeout=5)
    machine.wait_until_succeeds(
        "journalctl -b -o cat | grep -F 'halmasuit-niri lost its main process before readiness'",
        timeout=5,
    )
    wait_for_event("session_ended", 3, timeout=15)
    wait_for_event("greeter_spawned", 4, timeout=15)
    events = visual.introspect_events(machine)
    assert sum(e["event"] == "session_client_first_frame" for e in events) == 2
    check_foreground(["greeter", "session", "greeter", "session", "greeter"])
    machine.succeed(f"test ! -e {failed_display}")
    machine.wait_until_fails(f"loginctl show-session {failed_session}", timeout=30)

    # The replacement must take keyboard focus and support a full retry.
    retry_session, _, retry_display = login(4)
    assert retry_display != failed_display
    check_foreground(["greeter", "session", "greeter", "session", "greeter", "session"])
    logout(4, retry_session, retry_display)
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {halmasuit_pid}")
    visual.assert_no_flash_stream(machine)
    print("halmasuit-session-handover: ALL ASSERTIONS PASSED")
  '';
}
