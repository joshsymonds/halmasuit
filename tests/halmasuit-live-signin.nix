# tests/halmasuit-live-signin.nix — Epic #35 R2 gold-standard regression
# gate for gen-400's three observed live-deploy failures.
#
# Builds on the visual-dankgreeter-auth pattern (real DMS Quickshell as
# halmasuit's greeter, real PAM through the broker, end-to-end keystroke
# arc), and adds the parts that would have CAUGHT the gen-400 deploy
# failures the headless VM tests missed:
#
#   1. PAM stack composed of `pam_u2f sufficient cue interactive=false`
#      + `pam_unix try_first_pass` — the user's gnomon stack. The e2e
#      test (Pass A/B / Epic #28) used `pam_echo + pam_unix` which is
#      the WRONG conv shape; this test uses the actual production
#      modules.
#
#   2. Wallpaper→greeter flash-free window check — asserts that NO
#      FrameRendered with `degenerate=true` lands between
#      `ClientFirstFrame{wallpaper}` and `ClientFirstFrame{overlay}`.
#      This is the assertion that would have failed on gen-400 if the
#      observed flash translated to a degenerate frame audit.
#
#   3. libEGL warning absent — Quickshell's stderr is captured into the
#      journal under the halmasuit-session unit; the gen-400 boot
#      logged three `libEGL warning: failed to get driver name for
#      fd -1` lines. This gate fails if ANY libEGL warning is present.
#
#   4. DMS starts PAM before password input. The same greeter accepts
#      another attempt after rejection and hosted niri reaches the foreground.
#
# No key is enrolled here. This exercises pam_u2f fallback to pam_unix.
# Testing an actual touch still requires a registered key.

{
  system,
  nixpkgs,
  niri-flake,
  niri-hosted,
  dms,
  dmsShell,
  dank-greeter,
  halmasuit,
  halmasuit-session,
  halmasuit-audio,
  halmasuit-output,
  halmasuit-layer-shell-test-client,
  halmasuit-toplevel-test-client,
  ssimulacra2-cli,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  niri = niri-flake.packages.${system}.niri-unstable;
  dmsQuickshell = dms.packages.${system}.quickshell;
  testInputs = { inherit niri-flake dms; };

  # Same DMS Quickshell launch wrapper as visual-dankgreeter-auth.
  greeterCmd = sessions: pkgs.writeShellScript "halmasuit-live-signin-greeter" ''
    export XDG_RUNTIME_DIR=/run/halmasuit-greeter
    export WAYLAND_DISPLAY=/run/halmasuit/wayland-0
    export GREETD_SOCK=/run/halmasuit/greetd.sock
    # Expose only the nested session. Standalone Niri tries to take the seat.
    export XDG_DATA_DIRS=${sessions}/share:/run/current-system/sw/share:/usr/share
    export LIBGL_ALWAYS_SOFTWARE=1
    export GALLIUM_DRIVER=llvmpipe
    export MESA_LOADER_DRIVER_OVERRIDE=llvmpipe
    export LIBGL_DRI3_DISABLE=1
    export QT_QPA_PLATFORM=wayland
    export QT_QUICK_BACKEND=software
    export QT_WAYLAND_DISABLE_WINDOWDECORATION=1
    export HOME=/run/halmasuit-greeter
    export XDG_CACHE_HOME=$HOME/.cache
    export DMS_RUN_GREETER=1
    export DMS_GREET_REMEMBER_LAST_USER=0
    export DMS_GREET_CFG_DIR=$HOME
    echo '{"greeterEnableU2f": true}' > "$DMS_GREET_CFG_DIR/settings.json"
    mkdir -p "$XDG_CACHE_HOME/dms-greeter"
    exec ${dmsQuickshell}/bin/quickshell \
      -p ${dmsShell}/share/quickshell/dms
  '';

  pamModule = m: "${pkgs.pam}/lib/security/${m}.so";

  emptyU2fAuthfile = pkgs.writeText "halmasuit-live-signin-u2f-empty" "";
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-live-signin";
  extraPythonPackages = ps: [ ps.pillow ];

  skipTypeCheck = true;

  node.specialArgs = { inputs = testInputs; };

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine =
    { config, lib, pkgs, ... }:
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
        niri-flake.nixosModules.niri
        dank-greeter.nixosModules.default
      ];

      programs.niri.enable = true;
      programs.niri.package = niri;
      environment.etc."niri/config.kdl".text = ''
        hotkey-overlay { skip-at-startup; }
        animations { off; }
        window-rule {
            match app-id=r#"^halmasuit[.]test[.]toplevel$"#
            open-floating true
            draw-border-with-background false
            default-column-width { fixed 640; }
            default-window-height { fixed 480; }
            opacity 0.25
            background-effect {
                blur true
                xray false
                saturation 0.0
                noise 0.0
            }
        }
      '';

      programs.dms-greeter = {
        enable = true;
        compositor.name = "niri";
      };

      services.greetd.enable = lib.mkForce false;
      services.greetd.settings.default_session.user = "halmasuit-greeter";

      services.halmasuit = {
        enable           = true;
        systemLock       = true;
        fastUserSwitching = true;
        seatDevices.audioPackage = halmasuit-audio;
        seatDevices.outputPackage = halmasuit-output;
        package          = halmasuit;
        session.package  = halmasuit-session;
        greeterUid       = 999;
        greeterGroup     = "halmasuit-greeter";
        compositorUid    = 998;
        wallpaper        = { type = "image"; source = ./fixtures/wallpaper.png; };
        niriSession      = { enable = true; package = niri-hosted; };
        greeterCommand   = "${greeterCmd config.services.halmasuit.niriSession.sessionPackage}";
        # We declare a custom PAM service; suppress the module's
        # default install.
        installPamConfig = false;
        diagnostic.brokerTraceFrames = true;
      };

      # Mirror Gnomon's U2F-first authentication and logind session.
      security.pam.services.halmasuit.text = ''
        auth     sufficient ${pkgs.pam_u2f}/lib/security/pam_u2f.so cue interactive=false authfile=${emptyU2fAuthfile}
        auth     required   ${pamModule "pam_unix"} try_first_pass
        account  required   ${pamModule "pam_unix"}
        session  required   ${pamModule "pam_env"} conffile=/etc/pam/environment readenv=0
        session  required   ${pamModule "pam_unix"}
        session  required   ${config.systemd.package}/lib/security/pam_systemd.so
      '';

      environment.sessionVariables.LIBGL_ALWAYS_SOFTWARE = "1";

      users.users.alice = {
        isNormalUser = true;
        uid          = 1001;
        group        = "alice";
        password     = "testpassword";
        packages     = [ pkgs.quickshell dmsShell ];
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

      systemd.tmpfiles.rules = [
        "d /run/hsnap 0777 root root -"
        "d /run/halmasuit-greeter 0700 halmasuit-greeter halmasuit-greeter -"
      ];
      systemd.services.halmasuit.serviceConfig.ReadWritePaths = [ "/run/hsnap" ];

      virtualisation = {
        memorySize = 4096;
        cores      = 4;
        diskSize   = 8192;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ];
      };
    };

  testScript = ''
    import base64
    import io
    import os
    import sys
    import time
    from PIL import Image

    sys.path.insert(0, "${driverInputs.visual}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")

    import visual

    def fg_events():
        return [
            e["to"] for e in visual.introspect_events(machine)
            if e["event"] == "foreground_changed"
        ]

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")

    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF scanout_active", timeout=30
    )

    # DMS Quickshell running directly as halmasuit's greeter.
    machine.wait_until_succeeds("pgrep -f quickshell", timeout=60)

    # Wait for the greeter's layer surface to appear so keystrokes land
    # on a focused surface.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -qF 'new layer surface'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF foreground_changed",
        timeout=30,
    )
    assert "greeter" in fg_events(), (
        f"expected greeter foreground; got {fg_events()}"
    )
    # The greeter's first painted frame. Quickshell under llvmpipe can
    # take seconds past its layer surface's first (bufferless) commit
    # when the host is loaded; the R1 window check below reads the
    # event stream up to this event.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -F client_first_frame | grep -q overlay",
        timeout=60,
    )

    # ── Epic #35 R3: libEGL warnings absent ───────────────────────────
    # gen-400 logged three `libEGL warning: failed to get driver name
    # for fd -1` lines from Quickshell. Whatever the root cause, the
    # absence of these warnings is part of the regression gate.
    egl_warnings = machine.execute(
        "journalctl -u halmasuit-session.service -o cat --no-pager | "
        "grep -F 'libEGL warning' | wc -l"
    )[1].strip()
    assert egl_warnings == "0", (
        f"Epic #35 R3 violated: libEGL warnings present in greeter "
        f"Quickshell stderr (count={egl_warnings}). gen-400 saw three "
        f"`libEGL warning: failed to get driver name for fd -1` lines; "
        f"the fix removes the cause, not the visibility.\n"
        f"Sample lines:\n"
        + machine.execute(
            "journalctl -u halmasuit-session.service -o cat --no-pager | "
            "grep -F 'libEGL warning' | head -5"
        )[1]
    )
    print("PASS Epic #35 R3: libEGL warnings absent from Quickshell stderr")

    # ── Epic #35 R1: wallpaper→greeter flash-free window ──────────────
    # Assert that no FrameRendered with degenerate=true lands between
    # wallpaper CFF and overlay CFF (the greeter's first paint). This
    # is the new class of flash the gen-400 deploy surfaced.
    events = visual.introspect_events(machine)
    wallpaper_cff_idx = None
    overlay_cff_idx = None
    for i, e in enumerate(events):
        if e.get("event") == "client_first_frame":
            role = e.get("role", "")
            if role == "wallpaper" and wallpaper_cff_idx is None:
                wallpaper_cff_idx = i
            elif role == "overlay" and overlay_cff_idx is None:
                overlay_cff_idx = i
    assert wallpaper_cff_idx is not None, "no client_first_frame{wallpaper} in journal"
    assert overlay_cff_idx is not None, (
        f"no client_first_frame{{overlay}} in journal — greeter never painted? "
        f"wallpaper CFF at idx {wallpaper_cff_idx}"
    )
    degenerate_in_window = [
        e for e in events[wallpaper_cff_idx:overlay_cff_idx]
        if e.get("event") == "frame_rendered" and e.get("degenerate") is True
    ]
    assert not degenerate_in_window, (
        f"Epic #35 R1 violated: degenerate frame(s) rendered between "
        f"wallpaper CFF and overlay CFF (the greeter-spawn window). "
        f"This is the gen-400 first-greeter flash class.\n"
        f"Count: {len(degenerate_in_window)}\n"
        f"Examples: {degenerate_in_window[:3]}"
    )
    print(
        f"PASS Epic #35 R1: wallpaper→greeter window "
        f"(idx {wallpaper_cff_idx}..{overlay_cff_idx}) has no degenerate frames"
    )

    # ── Epic #35 R5: Retry via real pam_u2f + pam_unix ────────────
    halmasuit_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()

    # One hosted DMS process must survive a rejected attempt and accept
    # Enter again, with a new broker episode on the same greeter stream.
    find_greeter = "pgrep -u halmasuit-greeter --oldest --full '[q]uickshell'"
    greeter_pid = machine.succeed(find_greeter).strip()
    visual.wait_greeter_settled(machine)
    machine.send_chars("alice")
    machine.send_key("ret")
    # The hosted greeter should start PAM immediately after the username,
    # giving the key a chance before any password input. The VM has no key.
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit-session.service -o cat | grep -F 'wire_trace dir=recv frame=BeginAuth'",
        timeout=15,
    )
    machine.send_chars("rejected")
    machine.send_key("ret")
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit-session.service -o cat | grep -F 'wire_trace dir=send frame=Failure'",
        timeout=30,
    )
    machine.fail("journalctl -b -u halmasuit | grep -F session_opened")
    assert machine.succeed(find_greeter).strip() == greeter_pid
    machine.send_chars("testpassword")
    machine.send_key("ret")

    # Real pam_u2f with no enrolled key falls through to pam_unix.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF session_opened",
        timeout=120,
    )

    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat | grep -F session_client_first_frame",
        timeout=60,
    )
    assert fg_events()[-1] == "session", fg_events()

    # Keystrokes reach the foreground VT's tty too; no console getty
    # may have taken them as a login.
    machine.fail("journalctl -b -o cat --no-pager | grep -F 'pam_unix(login:session)'")

    pid_now = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()
    assert pid_now == halmasuit_pid, (
        f"R13(b) violated: halmasuit restarted during auth: "
        f"{halmasuit_pid} -> {pid_now}"
    )

    # The broker logs this through journald, which can trail the
    # compositor's session_opened event under host load.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit-session.service | "
        "grep -qF 'pam_unix(halmasuit:session): session opened for user alice'",
        timeout=30,
    )

    print(
        f"PASS Epic #35 R2/R5: halmasuit pid {halmasuit_pid} continuous; "
        f"DMS keystrokes → broker → real pam_u2f (fall-through) → "
        f"pam_unix (session_opened)"
    )

    with subtest("Hosted DMS requests a system lock and fresh PAM resumes niri"):
        alice = (
            "${pkgs.util-linux}/bin/setpriv --reuid=alice --regid=alice --init-groups "
            "env HOME=/home/alice USER=alice LOGNAME=alice XDG_RUNTIME_DIR=/run/user/1001 "
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1001/bus"
        )
        manager = f"{alice} systemctl --user"
        machine.wait_until_succeeds(manager + " is-active halmasuit-niri.service")
        niri_pid = manager + " show -P MainPID halmasuit-niri.service"
        original = machine.succeed(niri_pid)
        run = f"{alice} systemd-run --user --quiet --collect"
        # Hosted Niri must keep the live host visible through its output
        # while still drawing the system copy into its own screenshots.
        msg = f"{run} --pipe --wait ${niri-hosted}/bin/niri msg"
        mirror = msg + " layers | grep -F halmasuit-wallpaper-mirror"
        machine.wait_until_succeeds(mirror, timeout=30)
        def edges(path):
            with Image.open(path) as frame:
                sample = frame.convert("RGB").resize((64, 48), Image.Resampling.NEAREST)
                return [sample.getpixel((x, y)) for x in (3, 5, 58, 60) for y in range(8, 44)]

        def desktop_capture(name):
            shot = f"/run/user/1001/{name}.png"
            machine.succeed(f"{msg} action screenshot-screen --path {shot}")
            machine.wait_until_succeeds(f"tail -c8 {shot} | head -c4 | grep -q IEND")
            machine.copy_from_vm(shot)
            return machine.out_dir / f"{name}.png"

        def desktop_edges(name):
            return edges(desktop_capture(name))

        # Run the probe before DMS. Its welcome window covers the
        # wallpaper on a new login and would give a false positive.
        # Compare the live host with Niri's capture, which already includes
        # the mirror. Desaturation makes a missing blur source measurable
        # even over a smooth wallpaper. Avoid pointer and window edges.
        machine.succeed(
            f"{run} --unit=frost-probe ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client"
        )
        machine.wait_until_succeeds(f"{msg} windows | grep -F halmasuit.test.toplevel", timeout=20)
        visual.wait_scene_settled(machine)

        def interior(path):
            with Image.open(path) as frame:
                grid = frame.convert("RGB").resize((64, 48), Image.Resampling.NEAREST)
                return [grid.getpixel((x, y)) for x in range(21, 43) for y in range(16, 32)]

        def check_frost(label):
            expected = interior(desktop_capture(label))
            actual = interior(visual.capture(machine, "host-" + label))
            # Pink foreground (255, 34, 170) at 25% over grayscale.
            tinted = sum(abs(r - g - 55) <= 3 and abs(b - g - 34) <= 3 for r, g, b in expected)
            assert tinted >= 300, (label, tinted, expected[:5], actual[:5])
            matched = sum(max(abs(a - b) for a, b in zip(x, y)) <= 3 for x, y in zip(expected, actual))
            assert matched >= 300, ("hosted blur missing", label, matched, expected[:5], actual[:5])
            return actual

        plain = check_frost("frosted")
        # A bottom layer sits above the wallpaper and below the window.
        # A wallpaper-only blur would ignore its edge completely.
        machine.succeed(
            f"{run} --unit=frost-underlay --setenv=HALMASUIT_TESTCLIENT_LAYER=bottom "
            "--setenv=HALMASUIT_TESTCLIENT_SIZE=240x200 --setenv=HALMASUIT_TESTCLIENT_COLOR=ffffff "
            "${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client"
        )
        machine.wait_until_succeeds(f"{msg} layers | grep -F halmasuit-layer-shell-test-client", timeout=20)
        visual.wait_scene_settled(machine)
        stacked = check_frost("frosted-stacked")
        changed = sum(y[1] - x[1] > 24 for x, y in zip(plain, stacked))
        assert changed >= 40, ("blur lost the intervening layer", changed)
        machine.succeed(f"{manager} stop frost-underlay.service frost-probe.service")
        machine.wait_until_fails(f"{msg} windows | grep -F halmasuit.test.toplevel", timeout=20)

        machine.succeed(
            f"{run} --setenv=QT_QUICK_BACKEND=software --setenv=QS_DISABLE_CRASH_HANDLER=1 "
            "${dmsShell}/bin/dms run --session"
        )
        lock = f"{run} --pipe --wait ${dmsShell}/bin/dms ipc call lock "
        machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=60)
        inside = desktop_edges("mirror")
        system = edges(visual.capture(machine, "host-mirror", "wallpaper-only"))
        matches = sum(max(abs(a - b) for a, b in zip(x, y)) <= 2 for x, y in zip(inside, system))
        assert matches >= 110, f"host wallpaper missing from Niri screenshot ({matches}/144)"

        # Force the copy to disagree with the host, just as a stale
        # pre-lock frame would. The marker must be visible only in capture.
        machine.succeed(
            f"{run} --unit=stale-mirror --setenv=HALMASUIT_TESTCLIENT_NAMESPACE=halmasuit-wallpaper-mirror "
            "${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client"
        )
        machine.wait_until_succeeds(
            f"test $({msg} layers | grep -c halmasuit-wallpaper-mirror) -eq 2", timeout=30
        )
        green = (22, 196, 78)
        stale = desktop_edges("stale")
        assert stale.count(green) >= 110, "test mirror missing from Niri capture"
        shown = edges(visual.capture(machine, "host-with-stale-copy"))
        assert green not in shown, "stale mirror leaked to hosted output"
        machine.succeed(f"{manager} stop stale-mirror.service")

        # Leave the provider alive. Locking must retire its pixels on the
        # actual output, and resuming the same login must bring them back.
        marker = (91, 239, 172)
        png = io.BytesIO()
        Image.new("RGB", (16, 16), marker).save(png, format="PNG")
        payload = base64.b64encode(png.getvalue()).decode()
        machine.succeed(f"echo {payload} | base64 -d >/tmp/login.png")
        machine.succeed(f"{run} --unit=login-wallpaper /run/current-system/sw/bin/halmasuit-wallpaper --provide /tmp/login.png")

        def login_pixels(label):
            with Image.open(visual.capture(machine, label)) as frame:
                sample = frame.convert("RGB").resize((64, 48), Image.Resampling.NEAREST)
                return sum(max(abs(a-b) for a, b in zip(rgb, marker)) <= 2 for rgb in sample.getdata())

        def wait_login_pixels(label):
            for attempt in range(12):
                if login_pixels(f"{label}-{attempt}") > 768:
                    return
                time.sleep(0.5)
            raise AssertionError(f"login wallpaper missing at {label}")

        wait_login_pixels("before-lock")
        machine.succeed(lock + "lock")
        machine.wait_until_succeeds(lock + "isLocked | grep -x true", timeout=30)
        machine.wait_until_succeeds(
            "test $(journalctl -b -u halmasuit-session.service -o cat | "
            "grep -cF 'wire_trace dir=recv frame=BeginAuth') -ge 3", timeout=60
        )
        assert fg_events() == ["greeter", "session", "greeter"], fg_events()
        visual.wait_greeter_settled(machine)
        assert login_pixels("protected") == 0, "login wallpaper still visible after lock"
        machine.send_chars("testpassword")
        machine.send_key("ret")
        machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=30)
        assert fg_events() == ["greeter", "session"] * 2, fg_events()
        wait_login_pixels("resumed")
        machine.succeed(f"{manager} stop login-wallpaper.service")
        machine.wait_until_succeeds(mirror, timeout=30)
        assert login_pixels("provider-retired") == 0, "custom wallpaper survived provider exit"
        assert machine.succeed(niri_pid) == original
        assert machine.succeed("systemctl show -P MainPID halmasuit").strip() == halmasuit_pid
        assert sum(e["event"] == "session_opened" for e in visual.introspect_events(machine)) == 1

    # No-flash invariant over the entire arc (existing assertion).
    visual.assert_no_flash_stream(machine)

    print(
        "halmasuit-live-signin: ALL ASSERTIONS PASSED — gen-400 "
        "regressions (libEGL warnings, wallpaper→greeter flash window, "
        "signin retry through hosted niri) are gated end-to-end."
    )
  '';
}
