# visual-wallpaper-event: reactive-wallpaper bus gate.
#
# Proves the lifecycle bus drives the wallpaper shader's uniforms end to
# end, headless. A shader wallpaper declares an `event_time` uniform
# (uLoginTime) bound to `halmasuit.session.opened`. We drive a real
# greeter→session login (same auth driver as login-flash); when the
# session opens, halmasuit's wallpaper-event consumer writes the login
# timestamp into uLoginTime and emits a `wallpaper_uniform_applied`
# marker. Also check the gradient and animation in the inner Sway
# renderer with grim. No QEMU screenshots enter either assertion.
#
# This complements the drm::centered_origin / shader::apply_event unit
# tests with a real-boot, real-ShaderBackend, real-emit() assertion.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };

  swayConfig = pkgs.writeText "wallpaper-sway.conf" ''
    xwayland disable
    exec ${halmasuit}/bin/halmasuit-wallpaper
    exec echo "$WAYLAND_DISPLAY" > "$XDG_RUNTIME_DIR/inner-display"
  '';
  # Keep the original idle session leader. Start a real nested desktop
  # on the same broker-provided endpoint before handing off to sleep.
  desktop = pkgs.writeShellScript "wallpaper-desktop" ''
    export HALMASUIT_DISPLAY="$WAYLAND_DISPLAY"
    export WLR_BACKENDS=wayland WLR_RENDERER=pixman
    ${pkgs.sway}/bin/sway --config ${swayConfig} &
    exec ${pkgs.coreutils}/bin/sleep infinity
  '';

  # Auth driver: drives halmasuit's greetd wire to a session for user
  # `test`, then idles (identical contract to login-flash).
  testGreetdAuth = pkgs.writeScript "wallpaper-event-greetd-auth.py" ''
    #!${pkgs.python3}/bin/python3
    import json, os, socket, struct, sys, time

    sock_path = os.environ.get("GREETD_SOCK")
    if not sock_path:
        print("GREETD_SOCK not set in greeter env", file=sys.stderr)
        sys.exit(1)

    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(sock_path)

    def send(msg):
        body = json.dumps(msg).encode()
        sock.sendall(struct.pack("=I", len(body)) + body)

    def recv():
        hdr = b""
        while len(hdr) < 4:
            chunk = sock.recv(4 - len(hdr))
            if not chunk:
                raise RuntimeError("greetd socket closed")
            hdr += chunk
        n = struct.unpack("=I", hdr)[0]
        body = b""
        while len(body) < n:
            chunk = sock.recv(n - len(body))
            if not chunk:
                raise RuntimeError("greetd socket closed mid-body")
            body += chunk
        return json.loads(body.decode())

    send({"type": "create_session", "username": "test"})
    while True:
        r = recv()
        kind = r.get("type")
        if kind == "auth_message":
            send({"type": "post_auth_message_response", "response": "test"})
        elif kind == "success":
            break
        elif kind == "error":
            print(f"auth error: {r}", file=sys.stderr)
            sys.exit(1)
        else:
            print(f"unexpected {r}", file=sys.stderr)
            sys.exit(1)

    send({
        "type": "start_session",
        "cmd": ["${desktop}"],
        "env": [],
    })
    r = recv()
    if r.get("type") != "success":
        print("start_session failed", file=sys.stderr)
        sys.exit(1)

    while True:
        time.sleep(60)
  '';

  testGreeter = pkgs.writeShellScript "wallpaper-event-greeter" ''
    exec ${pkgs.python3}/bin/python3 ${testGreetdAuth}
  '';
in
pkgs.testers.runNixOSTest {
  name = "visual-wallpaper-event";

  # The testScript imports tests/lib/visual.py via a runtime
  # sys.path.insert; the driver's static type checker can't resolve that
  # (same as visual-foreground / the phase-b cells).
  skipTypeCheck = true;
  extraPythonPackages = ps: [ ps.pillow ];

  nodes.machine =
    { config, lib, pkgs, ... }:
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
      ];

      services.halmasuit = {
        enable          = true;
        package         = halmasuit;
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        greeterCommand  = "${testGreeter}";
        # No firmware bitmap in this direct-kernel VM. Opting in must
        # still allow the active display and reactive shader to work.
        rendering.firmwareDissolve = "fit";
        # A shader wallpaper with a bus-driven EventTime uniform. The
        # consumer writes uLoginTime when halmasuit.session.opened fires.
        wallpaper = {
          type   = "shader";
          source = ./fixtures/wallpaper-event-shader.glsl;
          uniforms = {
            uStage = {
              kind = "event_track";
              targets = {
                "halmasuit.visual.boot" = { value = 0.1; duration_ms = 300; };
                "halmasuit.visual.desktop" = { value = 1.0; delay_ms = 40; duration_ms = 250; };
              };
            };
            uLoginTime = {
              kind  = "event_time";
              event = "halmasuit.session.opened";
            };
          };
        };
      };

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

      # Broker UID_MIN floor refuses gid < 1000 (Epic R8/R11).
      users.users.test.group = "test";
      users.groups.test.gid  = 1000;

      virtualisation = {
        vlans = [ ];
        memorySize = 2048;
        cores      = 2;
        diskSize   = 4096;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ];
      };
    };

  testScript = ''
    import sys
    import time
    from PIL import Image

    sys.path.insert(0, "${driverInputs.visual}")
    import visual

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")

    # Drive to a session (the auth driver runs as halmasuit's greeter).
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF 'greeter_spawned'",
        timeout=30,
    )
    machine.wait_until_succeeds("pgrep -u test -f /bin/sleep", timeout=60)

    # virtio's fbcon already drives the preferred mode. The first shader
    # frame should replace its primary plane without a display reset.
    startup = machine.succeed("journalctl -b -u halmasuit -o cat --no-pager")
    assert "firmware dissolve unavailable" in startup, "expected the no-BGRT fallback"
    assert "Setting new mode:" not in startup, "shader startup reprogrammed the live display"
    assert "DRM takeover: inherited page flip completed" in startup, (
        "no completed first flip on the inherited display"
    )
    print("PASS: first shader frame completed on the inherited display")

    # session_opened fires SessionOpened → the wallpaper-event consumer
    # resolves it to halmasuit.session.opened, writes uLoginTime, and
    # emits wallpaper_uniform_applied. Wait for that marker.
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit --output=cat --no-pager "
        "| grep -F uLoginTime | grep -qF '\\\"event\\\":\\\"wallpaper_uniform_applied\\\"'",
        timeout=60,
    )

    # Assert the marker carries the expected event_name + uniform.
    applied = [
        e for e in visual.introspect_events(machine)
        if e["event"] == "wallpaper_uniform_applied"
        and e.get("event_name") == "halmasuit.session.opened"
        and e.get("uniform") == "uLoginTime"
    ]
    assert applied, (
        "no wallpaper_uniform_applied{event_name=halmasuit.session.opened, "
        "uniform=uLoginTime}; uniform-applied events seen: "
        + repr([
            (e.get("event_name"), e.get("uniform"))
            for e in visual.introspect_events(machine)
            if e["event"] == "wallpaper_uniform_applied"
        ])
    )
    print(
        "PASS: reactive wallpaper wrote uLoginTime on halmasuit.session.opened "
        f"({len(applied)} marker(s))"
    )

    transitions = [e["event_name"] for e in visual.introspect_events(machine)
                   if e["event"] == "wallpaper_uniform_applied" and e["uniform"] == "uStage"]
    assert transitions == ["halmasuit.visual.boot", "halmasuit.visual.desktop"], transitions
    runtime = "/run/user/1000"
    machine.wait_until_succeeds(f"test -s {runtime}/inner-display", timeout=60)
    samples = set()
    for attempt in range(12):
        name = f"inner-{attempt}.png"
        machine.succeed(
            "${pkgs.util-linux}/bin/setpriv --reuid=test --regid=test --init-groups "
            f"env XDG_RUNTIME_DIR={runtime} WAYLAND_DISPLAY=$(cat {runtime}/inner-display) "
            f"${pkgs.grim}/bin/grim {runtime}/{name}"
        )
        machine.copy_from_vm(f"{runtime}/{name}")
        with Image.open(machine.out_dir / name) as image:
            image = image.convert("RGB")
            left, right = [image.getpixel((image.width*i//4, image.height//2)) for i in (1, 3)]
            print("Inner wallpaper", left, right)
            if abs(left[0]-64) < 4 and abs(right[0]-191) < 4 and left[1] == right[1] == 255:
                samples.add(left[2])
        if len(samples) >= 3:
            break
        time.sleep(0.5)
    assert len(samples) >= 3, f"no animated, post-login wallpaper inside Sway: {samples}"

  '';
}
