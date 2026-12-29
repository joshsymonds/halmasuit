# The shader alone must sustain the existing 50 fps gate. Then start a
# small, frame-paced client and compare actual render work with completed
# flips on that same head. The batch counter alone cannot detect waste.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
}:
let
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  # Damages every frame (red channel tracks iTime), so render == animation.
  animatedShader = pkgs.writeText "animated.frag" ''
    void mainImage(out vec4 fragColor, in vec2 fragCoord) {
        fragColor = vec4(fract(iTime), 0.25, 0.5, 1.0);
    }
  '';
in
pkgs.testers.runNixOSTest {
  name = "visual-wallpaper-render-rate";
  skipTypeCheck = true;

  nodes.machine =
    { pkgs, lib, ... }:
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
        wallpaper = { type = "shader"; source = animatedShader; };
        greeterCommand = "${pkgs.writeShellScript "rate-greeter" ''
          while ! test -e /run/start-rate-client; do
            ${pkgs.coreutils}/bin/sleep 0.1
          done
          export HALMASUIT_TESTCLIENT_CONTINUOUS=1 HALMASUIT_TESTCLIENT_SIZE=64x64
          exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
        ''}";
      };

      # This gate measures live rendering while journald is still running.
      systemd.services.halmasuit.serviceConfig.StandardOutput = lib.mkForce "journal";
      systemd.services.halmasuit.environment.HALMASUIT_LIVENESS_INTERVAL_MS = "100";
      systemd.services.halmasuit.environment.HALMASUIT_LAB_FLIP_TIMING = "1";

      virtualisation.qemu.options = [
        "-vga none"
        "-device virtio-gpu-pci"
      ];

      users.users.halmasuit-greeter = {
        isSystemUser = true; uid = 999; group = "halmasuit-greeter";
      };
      users.groups.halmasuit-greeter.gid = 999;
      users.users.halmasuit-compositor = {
        isSystemUser = true; uid = 998; group = "halmasuit-greeter";
      };
    };

  testScript = ''
    import json
    import re
    import time

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service", timeout=120)
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -qF scanout_active", timeout=120
    )

    samples = "journalctl -b -u halmasuit -o cat --no-pager -g halmasuit-shutdown-liveness"

    def latest_frames():
        out = machine.succeed(
            f"{samples} | grep -oE 'halmasuit-shutdown-liveness pid=[0-9]+ frames=[0-9]+' "
            "| tail -1 || true"
        )
        m = re.search(r"frames=(\d+)", out)
        return int(m.group(1)) if m else 0

    # Let the animated wallpaper render, then measure frame_counter
    # advancement over a 5s wall-clock window.
    machine.wait_until_succeeds(
        f"{samples} | grep -q halmasuit-shutdown-liveness", timeout=30
    )
    f0 = latest_frames()
    time.sleep(5)
    f1 = latest_frames()
    rate = (f1 - f0) / 5.0
    print(f"visual-wallpaper-render-rate: measured {rate:.1f} renders/sec "
          f"({f1 - f0} frames in 5s)")

    assert f1 > f0, (
        f"render counter did not advance ({f0}->{f1}) — the animated shader "
        f"is not rendering at all in this VM."
    )
    machine.succeed("touch /run/start-rate-client")
    # Require two busy windows so a wedged client cannot pass by idling.
    deadline = time.monotonic() + 20
    while True:
        log = machine.succeed(
            "journalctl -b -u halmasuit -o cat --grep='flip cadence' || true"
        )
        windows = [json.loads(line)["fields"] for line in log.splitlines()
                   if "flip cadence" in line]
        busy = [w for w in windows
                if w["commits"] >= 5 and 2 * w["commits"] >= w["intervals"]]
        if len(busy) >= 2:
            break
        assert time.monotonic() < deadline, windows
        time.sleep(0.5)
    for w in busy:
        print(f"continuous client {w}")
        assert w["replaced"] == 0, w
        assert w["renders"] == w["intervals"], w
    # Retain the original shader-only throughput check. Collect both
    # measurements first so host contention can be distinguished from
    # excess work between flips.
    assert rate >= 50.0, f"shader-only render rate {rate:.1f} fps is below 50 fps"
    print("visual-wallpaper-render-rate: PASS — animated wallpaper renders "
          "at ~display refresh")
  '';
}
