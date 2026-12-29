# Initrd survival gate for the production renderer. Bootstrap execs it
# unprivileged in the same PID. The renderer starts scanout before
# switch-root and keeps DRM master and its Wayland listener across it.
# Rootfs provides the seat readiness marker, bus and greeter service.
# The real PAM exchange is covered by both full-boot-flash variants.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-luks,
  halmasuit-session,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };
in
pkgs.testers.runNixOSTest {
  name = "initrd-survival";

  nodes.machine =
    { config, lib, pkgs, ... }:
    let
      testGreeter = pkgs.writeShellScript "halmasuit-test-greeter" ''
        exec ${pkgs.coreutils}/bin/sleep infinity
      '';
    in
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
      ];

      services.halmasuit = {
        fromInitrd.enable = true;
        package           = halmasuit;
        luks.package      = halmasuit-luks;
        # Broker shipped alongside the compositor; the
        # `fromInitrd.enable` deployment auto-provisions the broker
        # unit via the same module block the rootfs `enable` path uses.
        session.package   = halmasuit-session;
        # No greeterUid / compositorUid / greeterGroup overrides:
        # the module's defaults (999/998/"halmasuit-greeter") and the
        # auto-created system users are what production deployments
        # get out-of-the-box, so the test exercises that surface too.
        # The rootfs greeter service should keep this process alive.
        greeterCommand = "${testGreeter}";
      };

      system.extraDependencies = [ testGreeter ];

      virtualisation = {
        memorySize = 1024;
        cores      = 1;
        diskSize   = 1024;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ];
      };
    };

  testScript = ''
    import importlib
    import sys

    sys.path.insert(0, "${driverInputs.bootShutdown}")
    boot = importlib.import_module("phase_b_testscript")

    machine.start()
    machine.wait_for_unit("multi-user.target")

    started_pid = boot.check_renderer_start(
        machine, from_initrd=True, frame_audit=False, timeout=15
    )
    importlib.import_module("shutdown_testscript").assert_no_kernel_log(machine, started_pid)

    # SurviveFinalKillSignal=yes was parsed by systemd, not
    # silently dropped as an "Unknown key". A misplaced directive
    # (serviceConfig instead of unitConfig) would produce this warning;
    # any apparent survival under that condition is via OTHER mechanisms
    # and not evidence for the hypothesis under test.
    parse_warn = machine.execute(
        "journalctl -b | grep -i 'Unknown key.*SurviveFinalKillSignal' || true"
    )[1].strip()
    if parse_warn:
        raise AssertionError(
            "systemd rejected SurviveFinalKillSignal as 'Unknown key' — "
            "directive lives in [Unit] (unitConfig), not [Service] "
            "(serviceConfig). nix/module.nix needs to place it correctly.\n"
            f"journal: {parse_warn}"
        )
    print("PASS: systemd parsed SurviveFinalKillSignal=yes")

    # The initramfs PID must still own the display in the rootfs.
    alive = machine.execute(f"kill -0 {started_pid}")[0]
    if alive != 0:
        raise AssertionError(
            f"halmasuit PID {started_pid} is no longer alive in rootfs — "
            "SurviveFinalKillSignal=yes did NOT survive switch_root.\n"
            "Journal tail:\n"
            + machine.succeed("journalctl -b --output=cat --no-pager | tail -30")
        )
    print(f"PASS: PID {started_pid} survived switch_root")

    # DRM master is still held by halmasuit. drm-master-
    # probe-phase2 uses the same /sys/kernel/debug/dri/0/clients
    # introspection (fourth field is master flag).
    drm_clients = machine.succeed("cat /sys/kernel/debug/dri/0/clients")
    found_master = False
    for line in drm_clients.splitlines():
        fields = line.split()
        if len(fields) >= 4 and fields[1] == str(started_pid) and fields[3] == "y":
            found_master = True
            break
    if not found_master:
        raise AssertionError(
            f"halmasuit PID {started_pid} is not DRM master post-pivot.\n"
            f"debugfs clients:\n{drm_clients}"
        )
    print(f"PASS: PID {started_pid} holds DRM master post-pivot")

    # Check the renderer's own view of the surviving mounts, including
    # the exact marker and listeners seen from the rootfs.
    root = f"/proc/{started_pid}/root"
    machine.succeed(
        f"test -c {root}/dev/dri/card0 && test -d {root}/sys/class/drm/card0 "
        f"&& test -r {root}/proc/{started_pid}/status "
        f"&& test {root}/run/halmasuit-seat-ready -ef /run/halmasuit-seat-ready"
    )
    for endpoint in ("wayland-0", "greetd.sock"):
        path = f"/run/halmasuit/{endpoint}"
        machine.succeed(f"test -S {path} && test {root}{path} -ef {path}")
        print(f"PASS: renderer and rootfs see the same socket at {path}")

    greeter_pid = boot.wait_for_greeter(machine, timeout=15)
    print(
        f"initrd-survival: unprivileged renderer PID {started_pid} survived "
        f"switch_root with DRM master and both listeners, greeter PID {greeter_pid}"
    )
  '';
}
