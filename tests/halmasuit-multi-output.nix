# Keep the single-connector enumeration check. On a second VM, give one
# virtio GPU two CRTCs and check a single spanning Wayland surface against
# both recorded output scenes. Snapshot() only captures the primary.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-toplevel-test-client,
}:

let
  pkgs = import nixpkgs { inherit system; };
  python = pkgs.python3.withPackages (ps: [ ps.pillow ]);

  # The toplevel encodes global x in the low (red) and high (blue) bytes.
  # Check a whole row, including both pixels adjacent to the seam, before
  # moving the cursor. The recorder writes the index after closing the PNG.
  checkSlices = pkgs.writeScript "check-desktop-slices" ''
    #!${python}/bin/python3
    import json
    import sys
    from pathlib import Path
    from PIL import Image

    root = Path("/run/hsnap")
    latest = {}
    for line in (root / "index.jsonl").read_text().splitlines():
        frame = json.loads(line)
        latest[frame["output"]] = frame["seq"]

    origin = 0
    for i, mode in enumerate(sys.argv[1:], 1):
        output = f"Virtual-{i}"
        w, h = map(int, mode.split("x"))
        path = root / output / f"{latest[output]:08d}.png"
        with Image.open(path) as image:
            assert image.size == (w, h), (path, image.size, mode)
            for x in range(w):
                desktop_x = origin + x
                expected = (desktop_x & 255, 0xAB, desktop_x >> 8)
                actual = image.getpixel((x, h // 2))
                assert actual == expected, (path, x, actual, expected)
        origin += w
  '';

  node = extended: { pkgs, lib, ... }: {
    imports = [ ../nix/module.nix ];

    services.halmasuit = {
      enable          = true;
      package         = halmasuit;
      session.package = halmasuit-session;
      greeterUid      = 999;
      greeterGroup    = "halmasuit-greeter";
      compositorUid   = 998;
      diagnostic.recordFrames = lib.mkIf extended "/run/hsnap";
      greeterCommand = "${pkgs.writeShellScript "halmasuit-test-greeter" (
        if extended then ''
          export HALMASUIT_TESTCLIENT_DESKTOP=1
          exec ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client
        '' else ''
          exec ${pkgs.coreutils}/bin/sleep infinity
        ''
      )}";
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

    # Headless QEMU leaves the second connector disconnected by default.
    # Force it on in DRM before the compositor probes the card.
    boot.kernelParams = lib.optional extended "video=Virtual-2:1024x768@60e";
    boot.kernelModules = lib.optional extended "uinput";
    virtualisation = {
      memorySize = if extended then 2048 else 512;
      cores      = if extended then 2 else 1;
      diskSize   = 1024;
      qemu.options = [
        "-vga none"
        "-device virtio-gpu-pci,max_outputs=${if extended then "2" else "1"}"
      ];
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-multi-output";
  nodes.single = node false;
  nodes.machine = node true;

  testScript = ''
    import json

    def check_outputs(vm, count):
        vm.wait_for_unit("multi-user.target")
        vm.wait_for_unit("halmasuit.service")
        journal = "journalctl -b -u halmasuit -o cat | grep -F "
        summary = vm.wait_until_succeeds(
            journal + "'per-CRTC multi-output initialized'", timeout=30
        )
        assert json.loads(summary)["fields"]["outputs"] == count, summary
        lines = vm.succeed(journal + "'connector bound to dedicated CRTC'")
        heads = [json.loads(line)["fields"] for line in lines.splitlines()]
        assert len(heads) == len({head["crtc"] for head in heads}) == count, heads
        for head in heads:
            assert min(head["mode_w"], head["mode_h"], head["mode_hz"]) > 0, head
        return heads

    start_all()
    check_outputs(single, 1)
    left, right = check_outputs(machine, 2)
    assert (left["connector"], left["x"]) == ("Virtual-1", 0), left
    assert (right["connector"], right["x"]) == ("Virtual-2", left["mode_w"]), right

    width = left["mode_w"] + right["mode_w"]
    height = max(left["mode_h"], right["mode_h"])
    client = "journalctl -b -o cat | grep -F 'toplevel-test-client: "
    machine.wait_until_succeeds(client + f"fullscreen {width}x{height}'", timeout=30)
    modes = " ".join(f"{head['mode_w']}x{head['mode_h']}" for head in (left, right))
    machine.wait_until_succeeds(f"${checkSlices} {modes}", timeout=30)

    # The absolute pointer crosses the seam. The sole toplevel must see
    # the right output's centre in desktop coordinates.
    x = left["mode_w"] + right["mode_w"] // 2
    y = right["mode_h"] // 2
    machine.succeed(
        "${pkgs.python3}/bin/python3 -I ${./lib/uinput_pointer.py} "
        f"{width} {height} {x} {y} move"
    )
    machine.wait_until_succeeds(client + f"motion {x},{y}'", timeout=15)
    print(f"halmasuit-multi-output: PASS ({modes} spanning {width}x{height})")
  '';
}
