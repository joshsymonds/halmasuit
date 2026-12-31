# Exercise the pinned NixOS switcher's per-user pass with a live PAM login.
{
  system,
  nixpkgs,
  niri-hosted,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-vm-client,
}:
let
  pkgs = import nixpkgs { inherit system; };
  # Source the installed helper in Bash so only the selected absolute
  # command fails. Keep the live user bus and isolate the marker.
  failImport = pkgs.writeShellScript "fail-niri-import" ''
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
    runtime="''${RUNTIME_DIRECTORY:?}"
    # systemctl connects directly to the manager's private socket.
    ${pkgs.coreutils}/bin/ln -s "$XDG_RUNTIME_DIR/systemd" "$runtime/systemd" || exit 1
    export XDG_RUNTIME_DIR="$runtime"
    case "$1" in
      systemd) function ${pkgs.systemd}/bin/systemctl { return 42; } ;;
      dbus) function ${pkgs.dbus}/bin/dbus-update-activation-environment { return 42; } ;;
      *) exit 1 ;;
    esac
    ( source "$2" )
    result=$?
    test ! -e "$runtime/halmasuit-niri.ready" || exit 1
    test "$result" = 42
  '';
  # Model a previous generation with a different readiness helper.
  oldReady = pkgs.writeShellScript "halmasuit-niri-ready" ''
    set -eu
    vars="WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE NIRI_SOCKET"
    ${pkgs.systemd}/bin/systemctl --user import-environment $vars
    ${pkgs.dbus}/bin/dbus-update-activation-environment $vars
    ${pkgs.coreutils}/bin/touch "$XDG_RUNTIME_DIR/halmasuit-niri.ready"
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-upgrade";
  nodes.machine = { config, lib, ... }: {
    imports = [ ../nix/module.nix ./lib/test-user.nix ];
    users.users.test.group = "test";
    users.groups.test.gid = 1000;
    services.halmasuit = {
      enable = true;
      package = halmasuit;
      session.package = halmasuit-session;
      niriSession = { enable = true; package = niri-hosted; };
      greeterCommand = "${pkgs.writeShellScript "upgrade-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        export HALMASUIT_TESTCLIENT_LAYER=top
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };
    environment.systemPackages = [ halmasuit-vm-client niri-hosted pkgs.wev ];
    environment.etc."niri/config.kdl".text = ''
      animations {
          off
      }
    '';
    environment.sessionVariables = {
      LIBGL_ALWAYS_SOFTWARE = "1";
      GALLIUM_DRIVER = "llvmpipe";
      MESA_LOADER_DRIVER_OVERRIDE = "llvmpipe";
      LIBGL_DRI3_DISABLE = "1";
    };
    virtualisation = {
      cores = 2;
      memorySize = 3072;
      qemu.options = [ "-vga none" "-device virtio-gpu-pci" ];
    };

    system.switch.enable = true;
    # Like a desktop shell, this gets one chance to consume the imported
    # environment when the graphical target starts. Never retry it.
    systemd.user.services.check-desktop-ready = {
      wantedBy = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        test -e "$XDG_RUNTIME_DIR/halmasuit-niri.ready"
        test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
        test -S "$NIRI_SOCKET"
      '';
    };
    specialisation.updated.configuration = {};
    # Only the booted parent has specialisations. Leave the destination
    # completely under the production module's control.
    systemd.user.services.halmasuit-niri = lib.mkIf (config.specialisation != {}) {
      restartIfChanged = lib.mkForce true;
      serviceConfig.ExecStart = lib.mkForce "${niri-hosted}/bin/niri -- ${oldReady}";
    };
  };

  testScript = ''
    import json

    runtime = "/run/user/1000"
    user = (
        "${pkgs.util-linux}/bin/setpriv --reuid=test --regid=test --init-groups "
        "env HOME=/home/test USER=test LOGNAME=test "
        f"XDG_RUNTIME_DIR={runtime} DBUS_SESSION_BUS_ADDRESS=unix:path={runtime}/bus"
    )
    manager = user + " systemctl --user"
    unit = "halmasuit-niri.service"
    msg = user + " systemd-run --user --quiet --collect --pipe --wait niri msg"
    ready = runtime + "/halmasuit-niri.ready"

    def login() -> None:
        machine.wait_until_succeeds("test -S /run/halmasuit/greetd.sock", timeout=30)
        machine.succeed(
            "runuser -u halmasuit-greeter -- halmasuit-vm-client full-auth "
            "/run/halmasuit/greetd.sock test --password-file /tmp/test.pw "
            "--cmd halmasuit-niri-session --timeout 20"
        )
        machine.wait_until_succeeds(f"{manager} is-active check-desktop-ready.service", timeout=60)
        machine.succeed(f"{manager} is-active {unit}", f"test -e {ready}")
        machine.succeed(f"{manager} show-environment | grep '^WAYLAND_DISPLAY=wayland-'")
        machine.succeed(f"{msg} outputs")

    def identity() -> tuple[int, int, int]:
        leader = int(machine.succeed("pgrep -u test -f '/bin/halmasuit-niri-session -l'"))
        niri = int(machine.succeed(f"{manager} show -P MainPID {unit}"))
        renderer = int(machine.succeed("systemctl show -P MainPID halmasuit"))
        assert min(leader, niri, renderer) > 0
        machine.succeed(f"test $(cat /proc/{niri}/comm) = niri")
        print(f"leader={leader}, niri={niri}, renderer={renderer}")
        return leader, niri, renderer

    def helper() -> str:
        start = machine.succeed(f"grep '^ExecStart=' /etc/systemd/user/{unit}")
        return start.strip().split(" -- ")[1]

    def check_loaded(path: str) -> None:
        start = machine.succeed(f"{manager} show -P ExecStart {unit}")
        assert path in start.split(), start

    def check_running(pid: int, path: str) -> None:
        args = machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/cmdline").splitlines()
        assert args[args.index("--") + 1:] == [path], args

    machine.wait_for_unit("multi-user.target")
    machine.succeed("umask 077 && printf test > /tmp/test.pw && chown halmasuit-greeter /tmp/test.pw")
    assert helper() == "${oldReady}"
    login()
    before = identity()
    check_loaded("${oldReady}")
    check_running(before[1], "${oldReady}")
    marker = machine.succeed(f"stat -c %y {ready}")
    machine.succeed(f"{msg} action spawn -- wev")
    machine.wait_until_succeeds(f"{msg} -j windows | grep pid", timeout=30)
    window = json.loads(machine.succeed(f"{msg} -j windows"))[0]

    output = machine.succeed("/run/current-system/specialisation/updated/bin/switch-to-configuration test 2>&1")
    print(output)
    updated = helper()
    assert updated != "${oldReady}", updated
    # The manager must have reloaded the unit while the live Niri still
    # has the old command line. A successful system switch alone is insufficient.
    check_loaded(updated)
    check_running(before[1], "${oldReady}")
    assert identity() == before
    assert machine.succeed(f"stat -c %y {ready}") == marker
    focused = json.loads(machine.succeed(f"{msg} -j focused-window"))
    assert (focused["id"], focused["pid"]) == (window["id"], window["pid"])
    assert not focused["is_floating"]
    machine.succeed(f"{msg} action toggle-window-floating")
    machine.wait_until_succeeds(f"{msg} -j focused-window | ${pkgs.jq}/bin/jq -e .is_floating", timeout=10)

    machine.succeed(f"{manager} stop {unit}")
    machine.wait_until_succeeds("journalctl -b -u halmasuit -o cat | grep session_ended", timeout=30)
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat | grep greeter_spawned | sed -n 2p | grep .", timeout=30
    )
    login()
    assert machine.succeed(f"stat -c %y {ready}") != marker
    fresh = identity()
    assert fresh[0] != before[0] and fresh[1] != before[1] and fresh[2] == before[2]
    check_running(fresh[1], updated)
    for importer in ("systemd", "dbus"):
        machine.succeed(
            f"{user} systemd-run --user --quiet --collect --pipe --wait "
            f"--property=RuntimeDirectory=check-import-{importer} "
            f"${pkgs.coreutils}/bin/timeout 10 ${failImport} {importer} {updated}"
        )
  '';
}
