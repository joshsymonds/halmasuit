# Boot the public desktop profile through real PAM, then log out. The
# renderer and the wallpaper must survive both foreground changes.
{ nixpkgs, module }:
let
  pkgs = nixpkgs.legacyPackages.x86_64-linux;
  scripts = import ./driver-inputs.nix pkgs.lib;
in
pkgs.testers.runNixOSTest {
  name = "continuity";
  extraPythonPackages = ps: [ ps.pillow ];
  nodes.machine = { ... }: {
    imports = [ module ./lib/test-user.nix ];
    # The session broker requires both IDs to be at least 1000.
    users.users.test.group = "test";
    users.groups.test.gid = 1000;
    services.halmasuit.rendering.backend = "software";
    virtualisation = {
      cores = 4;
      memorySize = 4096;
      diskSize = 8192;
      qemu.options = [ "-vga none" "-device virtio-gpu-pci" ];
    };
  };

  testScript = ''
    import importlib
    import sys
    import time
    sys.path.insert(0, "${scripts.boot}")
    boot = importlib.import_module("phase_b_testscript")
    visual = importlib.import_module("visual")

    machine.start()
    machine.wait_for_unit("multi-user.target")
    renderer = boot.check_renderer_start(machine, from_initrd=True, frame_audit=False)
    boot.wait_for_greeter(machine, 60)
    machine.fail("systemctl is-active greetd")
    for action in ("sleep", "shutdown"):
        machine.wait_until_succeeds(
            f"systemd-inhibit --list --no-pager | grep -E 'halmasuit.*{action}.*delay'", timeout=30
        )
    journal = "journalctl -b -u halmasuit -o cat --no-pager"
    machine.wait_until_succeeds(journal + " | grep client_first_frame | grep -F overlay", timeout=60)
    machine.succeed(journal + " | grep wallpaper_kind | grep -F hexrain")
    machine.succeed(journal + " | grep wallpaper_uniform_applied | grep -F halmasuit.visual.greeter")

    # Allow Quickshell to finish creating its controls after its first commit.
    time.sleep(3)
    machine.send_chars("test")
    machine.send_key("ret")
    time.sleep(1)
    machine.send_chars("test")
    machine.send_key("ret")
    machine.wait_until_succeeds(journal + " | grep -F session_client_first_frame", timeout=90)
    machine.succeed("journalctl -b -u halmasuit-session -o cat | grep -F 'session opened for user test'")
    user = "runuser -u test -- env XDG_RUNTIME_DIR=/run/user/1000 systemctl --user "
    for service in ("halmasuit-niri.service", "dms.service"):
        machine.wait_until_succeeds(user + "is-active " + service, timeout=60)
    dms = "runuser -u test -- env XDG_RUNTIME_DIR=/run/user/1000 systemd-run --user --quiet --collect --pipe --wait dms"
    machine.wait_until_succeeds(dms + " ipc call lock isLocked | grep -x false", timeout=60)
    machine.succeed(user + "stop halmasuit-niri.service")
    machine.wait_until_succeeds(journal + " | grep -F session_ended", timeout=30)
    machine.wait_until_succeeds(journal + " | grep -F greeter_spawned | sed -n 2p | grep .", timeout=60)
    boot.wait_for_greeter(machine, 60)
    # client_first_frame fires once per role in the renderer's lifetime.
    # Only a buffered overlay after the second spawn proves the panel returned.
    machine.wait_until_succeeds(
        journal + """ | awk '/greeter_spawned/ {n++} n==2 && /layer-shell commit/ && /"role":"overlay"/ && /"has_buffer":true/ && /"foreground":"Greeter"/ {print}' | grep .""",
        timeout=60,
    )
    events = visual.introspect_events(machine)
    foreground = [e["to"] for e in events if e["event"] == "foreground_changed"]
    assert foreground == ["greeter", "session", "greeter"], foreground
    stages = [e["event_name"] for e in events
              if e["event"] == "wallpaper_uniform_applied" and e["uniform"] == "stage"]
    assert stages == ["halmasuit.visual.greeter", "halmasuit.visual.desktop",
                      "halmasuit.visual.greeter"], stages
    assert boot.check_renderer_start(machine, from_initrd=True, frame_audit=False) == renderer
  '';
}
