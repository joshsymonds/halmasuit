# Two real PAM logins share one display. A parked login keeps its
# session leader, Wayland endpoint and window until its own logout.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-audio,
  halmasuit-output,
  halmasuit-layer-shell-test-client,
  halmasuit-vm-client,
  systemLock,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };
in
pkgs.testers.runNixOSTest (
  { config, lib, ... }:
  let
    inherit (config.playback)
      bridgeCommand
      outputCommand
      scenario
      seatless
      ;

    # The guest, virtual USB controller and audio engine are unchanged.
    # Flush the test recorder on each write so its clock can stop cleanly.
    recorder = pkgs.runCommandCC "seat-wav" { } ''
      mkdir -p $out
      $CC -Wall -Wextra -Werror -fPIC -shared ${./seat/wav.c} -ldl -o $out/seat-wav.so
    '';

    tone = pkgs.writeShellScript "tone" ''
          ${pkgs.python3}/bin/python3 -c '
      import math, struct, sys
      hz, polarity = map(int, sys.argv[1:])
      samples = (int(12000*math.sin(2*math.pi*hz*i/48000)) for i in range(4800))
      signal = b"".join(struct.pack("<hh", n, polarity*n) for n in samples)
      while True:
          sys.stdout.buffer.write(signal)
      ' "$1" "$2" | ${pkgs.pipewire}/bin/pw-play --raw --format s16 --rate 48000 --channels 2 -
    '';

    # Hold a real PAM success before StartSession, or cancel that success.
    returnClient = pkgs.writeText "return-client.py" ''
      import json
      import socket
      import struct
      import sys
      import time
      from pathlib import Path

      sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
      sock.settimeout(15)
      sock.connect("/run/halmasuit/greetd.sock")
      replies = sock.makefile("rb")

      def request(**message):
          data = json.dumps(message).encode()
          sock.sendall(struct.pack("<I", len(data)) + data)
          size, = struct.unpack("<I", replies.read(4))
          assert 0 < size < 65536
          return json.loads(replies.read(size))

      user = sys.argv[1]
      assert request(type="create_session", username=user)["auth_message_type"] == "secret"
      assert request(type="post_auth_message_response",
                     response=Path(f"/run/{user}.pw").read_text())["type"] == "success"
      if len(sys.argv) == 2:
          time.sleep(0.6)
          assert request(type="cancel_session")["type"] == "success"
      else:
          print("PAM complete", flush=True)
          deadline = time.monotonic() + 20
          while not Path(sys.argv[2]).exists():
              assert time.monotonic() < deadline
              time.sleep(0.05)
          assert request(type="start_session", cmd=[sys.argv[3]], env=[])["type"] == "success"
          print("Return complete", flush=True)
    '';

    # wev maps an xdg_toplevel and binds wl_keyboard. Keep the broker's
    # leader distinct from the window PID. Append so a second launch for
    # the same user is observable even if the old window is still alive.
    desktop = pkgs.writeShellScript "fast-switch-desktop" ''
      set -eu
      umask 077
      export PATH=${pkgs.systemd}/bin:${pkgs.pipewire}/bin:$PATH
      (
        while test -e /run/hold-bridge; do ${pkgs.coreutils}/bin/sleep 0.1; done
        ${lib.optionalString seatless ''
          # This arm deliberately kills the live monitor once. Restart
          # inside the original PAM session, without creating a new login.
          if ${bridgeCommand}; then exit 0; else test "$?" = 137 || exit 1; fi
        ''}
        exec ${bridgeCommand}
      ) &
      ${lib.optionalString seatless ''
        ${pkgs.python3}/bin/python3 -I ${./seat/camera_client.py} &
      ''}
      printf "%s" "$XDG_SESSION_ID" > "$HOME/session.id"
      while test -e /run/delay-first-paint; do ${pkgs.coreutils}/bin/sleep 0.1; done
      WAYLAND_DEBUG=client ${pkgs.wev}/bin/wev > /dev/null 2> "$HOME/desktop.wire" &
      window=$!
      printf '%s %s %s\n' "$$" "$window" "$WAYLAND_DISPLAY" >> "$HOME/desktop"
      # Closing this desktop's only window ends the login.
      wait "$window" || test "$?" -eq 143
    '';
  in
  {
    # These are NixOS *test* options, available through lab.extend. They
    # never appear on the installed system's services.halmasuit surface.
    imports = [
      {
        options.playback = {
          scenario = lib.mkOption {
            type = lib.types.enum [
              "baseline"
              "renumber"
              "recovery"
              "combined"
            ];
            default = "combined";
          };
          bridgeCommand = lib.mkOption {
            type = lib.types.str;
            default = "${halmasuit-audio}/bin/halmasuit-audio";
          };
          outputCommand = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
          };
          seatless = lib.mkEnableOption "seatless nested logins with mediated sound";
        };
      }
    ];

    name = if seatless then "lab-seat-topology" else "lab-seat-playback";
    skipTypeCheck = true;

    qemu.package = pkgs.symlinkJoin {
      name = "qemu-seat-recorder";
      paths = [ pkgs.qemu_test ];
      nativeBuildInputs = [ pkgs.makeWrapper ];
      postBuild = ''
        wrapProgram $out/bin/qemu-system-x86_64 --set LD_PRELOAD ${recorder}/seat-wav.so
      '';
    };

    nodes.machine = { config, ... }: {
      # This comparison supplies its own emulated seat, consent fixture
      # and fault-injected adapters. The fast-switch VM uses the installed units.
      disabledModules = [
        ../nix/seat-devices.nix
        ../nix/seat-services.nix
        ../nix/seat-audio.nix
      ];
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
        (if seatless then { } else ./seat/peripheral.nix)
        (if seatless then ./seat/camera.nix else { })
      ];

      # Include a capture node even though the USB device only plays.
      boot.kernelModules = [ "snd-dummy" ];
      boot.extraModprobeConfig = "options snd-dummy index=1";

      # Same USB control and playback pair even when the card number changes.
      services.udev.packages = pkgs.lib.mkAfter [
        (pkgs.runCommand "lab-no-sound-acl" { } ''
          mkdir -p $out/lib/udev/rules.d
          substitute ${config.systemd.package}/lib/udev/rules.d/70-uaccess.rules \
            $out/lib/udev/rules.d/70-uaccess.rules \
            --replace-fail 'SUBSYSTEM=="sound", TAG+="uaccess",' 'SUBSYSTEM=="sound",'
        '')
        (pkgs.writeTextDir "lib/udev/rules.d/72-lab.rules" ''
          SUBSYSTEM=="sound", MODE:="0600", OWNER="root"
          SUBSYSTEM=="sound", ATTRS{idVendor}=="46f4", ATTRS{idProduct}=="0002", KERNEL=="pcmC[02]D0p|controlC[02]", OWNER:="seat-output"
        '')
      ];
      # No direct grants, including access from the usual VM test groups.
      users.users.test.extraGroups = pkgs.lib.mkForce [ ];
      users.groups.seat-output = { };
      users.users.seat-output = {
        isSystemUser = true;
        group = "seat-output";
      };
      security.polkit.enable = true;
      systemd.sockets.seat-playback = {
        wantedBy = [ "sockets.target" ];
        socketConfig = {
          ListenSequentialPacket = "/run/seat-playback.sock";
          SocketMode = "0600";
        };
      };
      systemd.services.seat-playback = {
        requires = [ "seat-playback.socket" ];
        bindsTo = [ "systemd-logind.service" ];
        after = [ "systemd-logind.service" ];
        serviceConfig = {
          User = "seat-output";
          ExecStart =
            if outputCommand != null then
              outputCommand
            else
              "${halmasuit-output}/bin/halmasuit-output ${if seatless then "seat0" else "seat-lab"}";
          RuntimeDirectory = "seat-playback";
          NoNewPrivileges = true;
          CapabilityBoundingSet = "";
          RestrictAddressFamilies = "AF_UNIX";
          ProtectSystem = "strict";
          ProtectHome = true;
          DevicePolicy = "closed";
          DeviceAllow = [ "char-alsa rw" ];
          PrivateTmp = true;
          ProtectKernelTunables = true;
          ProtectControlGroups = true;
          RestrictNamespaces = true;
          LockPersonality = true;
        };
      };
      # Both original players must survive final logout. Keep their
      # private graphs running independently of the PAM sessions so a
      # slow guest cannot pass a silence check by losing a writer.
      services.logind.settings.Login.UserStopDelaySec = "infinity";
      services.pipewire = {
        extraConfig.pipewire."91-lab-sink"."context.objects" = [
          {
            factory = "adapter";
            args = {
              "factory.name" = "support.null-audio-sink";
              "node.name" = "lab-sink";
              "media.class" = "Audio/Sink";
              "audio.position" = "FL,FR";
            };
          }
        ];
        enable = true;
        audio.enable = true;
        pulse.enable = true;
      };
      services.halmasuit = {
        enable = true;
        fastUserSwitching = true;
        inherit systemLock;
        package = halmasuit;
        session.package = halmasuit-session;
        wallpaper = {
          type = "image";
          source = ./fixtures/wallpaper.png;
        };
        greeterCommand = "${pkgs.writeShellScript "fast-switch-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          export HALMASUIT_TESTCLIENT_TAG=$$
          exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
        ''}";
      };

      # Both primary groups must meet the broker's UID_MIN floor.
      users.users.test.group = "test";
      users.groups.test.gid = 1000;
      users.users.alice = {
        isNormalUser = true;
        uid = 1001;
        group = "alice";
        password = "testpassword";
      };
      users.groups.alice.gid = 1001;
      environment.systemPackages = [
        halmasuit-vm-client
        pkgs.polkit
      ];

      virtualisation = {
        memorySize = 2048;
        cores = 2;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
          "-device virtio-keyboard-pci"
          "-audiodev wav,id=sound,path=/tmp/seat.wav,out.frequency=48000"
          "-device qemu-xhci,id=hotplug"
        ];
      };
    };

    testScript = ''
      import runpy
      import sys

      sys.path[:0] = ["${driverInputs.visual}", "${./seat}"]
      from scenarios import run
      from usb import Headset

      machine.start()
      machine.wait_for_unit("multi-user.target")
      machine.wait_for_unit("halmasuit.service")
      print(machine.succeed("loginctl list-seats; cat /etc/pam.d/halmasuit"))
      topology = runpy.run_path("${
        if seatless then ./seat/seatless.py else ./seat/peripheral.py
      }")["Topology"](machine)
      camera = None
      ${lib.optionalString seatless ''
      from camera_checks import Camera
      camera = Camera(machine, "${pkgs.python3}/bin/python3 -I ${./seat/camera_client.py}")
      ''}
      run(machine, subtest, Headset(machine), topology, camera=camera,
          desktop="${desktop}", return_client="${returnClient}",
          python="${pkgs.python3}/bin/python3", tone_command="${tone}",
          wpctl="${pkgs.wireplumber}/bin/wpctl",
          system_lock=${if systemLock then "True" else "False"}, scenario="${scenario}")
    '';
  }
)
