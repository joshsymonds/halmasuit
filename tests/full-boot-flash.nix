# Both boot variants exercise the initrd renderer, the rootfs greeter
# service and real pam_unix through the socket-activated session broker.
# The greeter and greetd listener can start independently of the broker.
# The slow variant delays the auth socket and still requires SessionOpened.
# The visual Phase B matrix covers LUKS, frame continuity and shutdown.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-luks,
  halmasuit-session,
  halmasuit-vm-client,
  # Seconds the rootfs's halmasuit-session.socket waits before binding.
  brokerSocketDelay ? 0,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };
in
pkgs.testers.runNixOSTest {
  name = if brokerSocketDelay == 0 then "full-boot-flash" else "full-boot-flash-slow-broker";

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
        # Not importing test-user.nix because we declare alice
        # explicitly below at uid 1000 (test-user.nix would collide).
      ];

      virtualisation = {
        memorySize = 1024;
        cores      = 1;
        diskSize   = 1024;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ];
      };

      # Phase B boot-from-initrd deployment.
      services.halmasuit = {
        fromInitrd.enable = true;
        package           = halmasuit;
        luks.package      = halmasuit-luks;
        session.package   = halmasuit-session;
        greeterCommand    = "${testGreeter}";
      };

      # The rootfs greeter service runs this script.
      system.extraDependencies = [ testGreeter ];

      # Tools the testScript needs:
      # - halmasuit-vm-client: drives the /run/halmasuit/greetd.sock
      #   socket for the full-auth arc post-pivot.
      environment.systemPackages = [ halmasuit-vm-client ];

      # The user halmasuit-vm-client will authenticate. uid + gid ≥
      # UID_MIN per the broker's load-bearing floor.
      users.users.alice = {
        isNormalUser = true;
        uid          = 1000;
        group        = "alice";
        password     = "testpassword";
      };
      users.groups.alice.gid = 1000;

      systemd.sockets."halmasuit-session".socketConfig.ExecStartPre =
        lib.mkIf (brokerSocketDelay > 0)
          "${pkgs.coreutils}/bin/sleep ${toString brokerSocketDelay}";
    };

  testScript = ''
    import importlib
    import sys

    sys.path.insert(0, "${driverInputs.boot}")
    boot = importlib.import_module("phase_b_testscript")

    machine.start()
    machine.wait_for_unit("multi-user.target")
    started_pid = boot.check_renderer_start(
        machine, from_initrd=True, frame_audit=False, timeout=30
    )
    greeter_pid = boot.wait_for_greeter(machine, timeout=30)

    # The greeter is already up without a running PAM broker. The
    # delayed socket must be listening before the first auth request.
    machine.wait_for_unit("halmasuit-session.socket")
    broker_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit-session.service"
    ).strip()
    assert broker_pid == "0", f"session broker running before auth: {broker_pid}"

    # Full auth via the greetd socket. halmasuit-vm-client
    # connects to /run/halmasuit/greetd.sock, drives a real-pam_unix
    # auth as alice, hits SessionOpened.
    # Mirror tests/halmasuit-vm.nix's auth setup precisely.
    machine.succeed("printf 'testpassword' > /tmp/alice.pw")
    machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
    machine.succeed("chmod 600 /tmp/alice.pw")
    # halmasuit's greetd listener authorizes only the configured
    # greeter uid via SO_PEERCRED — run vm-client AS that user.
    machine.succeed(
        "runuser -u halmasuit-greeter -- "
        "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
        "--password-file /tmp/alice.pw "
        "--cmd /run/current-system/sw/bin/true "
        "--timeout 30"
    )
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat --no-pager "
        "| grep -F '\\\"event\\\":\\\"session_opened\\\"'",
        timeout=30,
    )
    boot.assert_renderer_credentials(machine, started_pid, "after SessionOpened")
    print(
        f"full-boot-flash: renderer PID {started_pid} survived pivot, "
        f"greeter PID {greeter_pid}, full PAM auth arc → SessionOpened"
    )
  '';
}
