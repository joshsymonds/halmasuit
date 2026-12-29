# Input across switch-root. Record the renderer's threads and input
# descriptors at initial scanout, before the rootfs can provide devices.
# Check the same PID, descriptors and credentials after the pivot. Drive
# the greeter through the QEMU keyboard, a late uinput device and keyd,
# including a keyd restart. Keep libinput quirks available from startup.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-luks,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };

  pythonWithEvdev = pkgs.python3.withPackages (ps: [ ps.evdev ]);

  # The driver shell is only available after switch-root. Hold unit
  # startup until the renderer has queued its first frame and record
  # kernel state in /run while the initrd is still active. The renderer
  # itself keeps running throughout.
  firstScanout = pkgs.writeShellScript "halmasuit-first-scanout" ''
    set -eu
    read -r _ < <(exec ${pkgs.systemd}/bin/journalctl -b -u halmasuit.service \
      --quiet --follow --no-tail --output=cat --grep='phase_entered.*scanout_active')
    kill "$!"
    for f in /proc/"$MAINPID"/task/*/status; do
      ${pkgs.coreutils}/bin/cat "$f" || test ! -e "$f" || exit 1
    done > /run/halmasuit-scanout.status
    for f in /proc/"$MAINPID"/fd/*; do
      if test -c "$f"; then
        ${pkgs.coreutils}/bin/stat -Lc '%n %t %T' "$f"
      fi
    done > /run/halmasuit-scanout.fds
  '';

  # A uinput keyboard that lives as long as its process. It writes its
  # event node path to argv[1] once created; SIGUSR1 types "c"; SIGTERM
  # (the unit stop) exits and the kernel destroys the device.
  lateKeyboard = pkgs.writeScript "halmasuit-initrd-input-late-keyboard" ''
    #!${pythonWithEvdev}/bin/python3
    import signal
    import sys

    from evdev import UInput, ecodes

    ui = UInput({ecodes.EV_KEY: [ecodes.KEY_C]}, name="halmasuit late keyboard")


    def press_c(*_):
        ui.write(ecodes.EV_KEY, ecodes.KEY_C, 1)
        ui.write(ecodes.EV_KEY, ecodes.KEY_C, 0)
        ui.syn()


    signal.signal(signal.SIGUSR1, press_c)
    with open(sys.argv[1], "w") as f:
        f.write(ui.device.path)
    while True:
        signal.pause()
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-initrd-input";

  skipTypeCheck = true;

  nodes.machine =
    { lib, pkgs, ... }:
    let
      # Test client as the greeter, in keyboard mode (exclusive keyboard
      # interactivity → halmasuit focuses it). Pinned in the rootfs store
      # below for the greeter service.
      testGreeter = pkgs.writeShellScript "halmasuit-initrd-input-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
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
        session.package   = halmasuit-session;
        greeterCommand    = "${testGreeter}";
      };

      system.extraDependencies = [ testGreeter lateKeyboard ];
      boot.initrd.systemd.storePaths = [
        firstScanout
        "${pkgs.bash}/bin/bash"
        "${pkgs.systemd}/bin/journalctl"
        "${pkgs.coreutils}/bin/cat"
        "${pkgs.coreutils}/bin/stat"
      ];
      boot.initrd.systemd.services.halmasuit.serviceConfig.ExecStartPost = "${firstScanout}";

      # gnomon's keyd shape: every keyboard grabbed. Started by the test
      # script, after the pre-grab assertions.
      services.keyd = {
        enable = true;
        keyboards.default.ids = [ "*" ];
      };
      systemd.services.keyd.wantedBy = lib.mkForce [ ];

      # The late uinput keyboard is created through /dev/uinput.
      boot.kernelModules = [ "uinput" ];

      virtualisation = {
        memorySize = 1024;
        cores      = 1;
        diskSize   = 1024;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
          # Evdev keyboard + relative mouse present in stage 1 (the
          # module loads evdev + virtio_input in the initramfs);
          # machine.send_key drives the keyboard.
          "-device virtio-keyboard-pci"
          "-device virtio-mouse-pci"
        ];
      };
    };

  testScript = ''
    import datetime
    import json
    import sys

    sys.path.insert(0, "${driverInputs.boot}")
    import phase_b_testscript as boot

    def journal(unit_args=""):
        return machine.succeed(f"journalctl -b {unit_args} -o cat --no-pager")

    def greeter_got(keysym):
        return (
            machine.execute(
                "journalctl -b -o cat --no-pager | grep -qF "
                f"'layer-shell-test-client: key press keysym={keysym}'"
            )[0]
            == 0
        )

    def input_fds(pid):
        # One "<fd> <major-hex> <minor-hex> <link>" line per open fd whose
        # target is a character device. stat -L follows the /proc magic
        # link to the open file itself, independent of mount paths.
        out = machine.succeed(
            f"for f in /proc/{pid}/fd/*; do "
            '[ -c "$f" ] && printf "%s %s %s %s\\n" "''${f##*/}" '
            '"$(stat -L -c %t "$f")" "$(stat -L -c %T "$f")" "$(readlink "$f")"; '
            "done; true"
        )
        rows = [line.split(" ", 3) for line in out.splitlines() if line]
        return [r for r in rows if r[1] == "d"]

    def devnum(path):
        major, minor = machine.succeed(f"stat -L -c '%t %T' {path}").split()
        return (major, minor)

    def live_devnums():
        # A node may vanish between the glob and its stat; stat still
        # prints every node it could read.
        _, out = machine.execute("stat -L -c '%t %T' /dev/input/event* 2>/dev/null")
        return {tuple(line.split()) for line in out.splitlines() if line}

    machine.start()
    machine.wait_for_unit("multi-user.target")
    pid = boot.check_renderer_start(machine, from_initrd=True, frame_audit=False)
    machine.succeed(f"kill -0 {pid}")
    boot.assert_renderer_credentials(
        machine, pid, "initrd first scanout",
        snapshot=machine.succeed("cat /run/halmasuit-scanout.status"),
    )

    # The animation can lead the greeter, but cannot make the seat ready.
    boot_log = journal("-u halmasuit")
    assert boot_log.index("boot ending, targeting locked wallpaper") < boot_log.index("rootfs_ready")
    machine.succeed("test -f /run/halmasuit-boot-ending")

    # ── 1. stage-1 enumeration ──────────────────────────────────────
    enumerated = [
        json.loads(line)["fields"]["device_count"]
        for line in journal("-u halmasuit").splitlines()
        if "libinput direct: enumerated" in line
    ]
    assert len(enumerated) == 1 and enumerated[0] >= 1, (
        f"expected one stage-1 enumeration with devices, got {enumerated}"
    )
    device_count = enumerated[0]
    print(f"PASS: stage-1 libinput enumerated {device_count} devices")

    # ── 2. input fds still held after switch-root ──────────────────
    held = input_fds(pid)
    print(f"halmasuit input fds after switch-root: {held}")
    print(
        "/proc/bus/input/devices:\n"
        + machine.succeed("grep -E '^(N|H):' /proc/bus/input/devices")
    )
    # Both sets of descriptors can resolve under /dev after the pivot.
    # Compare the FD number and device number against the initrd snapshot.
    early_fds = machine.succeed("cat /run/halmasuit-scanout.fds")
    stage1 = {
        (path.rsplit("/", 1)[1], major, minor)
        for path, major, minor in (line.split() for line in early_fds.splitlines())
        if major == "d"
    }
    assert len(stage1) == device_count, (
        f"first scanout: {stage1}, stage 1 enumerated {device_count}"
    )
    missing = stage1 - {tuple(r[:3]) for r in held}
    assert not missing, f"PID {pid} lost stage-1 input fds {missing} across pivot: {held}"
    devs = [(r[1], r[2]) for r in held]
    assert len(devs) == len(set(devs)), (
        f"halmasuit PID {pid} holds an input device twice after the "
        f"post-pivot rescan: {held}"
    )
    print(
        f"PASS: PID {pid} still holds all {device_count} stage-1 input fds, "
        f"no device twice"
    )

    # ── 3. a keystroke reaches the greeter ──────────────────────────
    machine.wait_until_succeeds(
        "journalctl -b -o cat --no-pager | grep -qF "
        "'layer-shell-test-client: keyboard enter'",
        timeout=60,
    )

    def press_until_seen(key, keysym, context):
        def attempt(last_try):
            machine.send_key(key)
            if greeter_got(keysym):
                return True
            if last_try:
                raise AssertionError(
                    f"{context}: send_key({key!r}) never reached the "
                    f"greeter (no 'key press keysym={keysym}'); halmasuit "
                    f"input fds now {input_fds(pid)}"
                )
            return False

        retry(attempt, timeout=datetime.timedelta(seconds=30))

    press_until_seen("a", "0x61", "before keyd")
    print("PASS: post-pivot keystroke reached the greeter")

    # ── 3b. a late uinput keyboard, created after greeter focus ─────
    machine.succeed(
        "systemd-run --unit=halmasuit-late-kbd --collect "
        "${lateKeyboard} /run/halmasuit-late-kbd.node"
    )
    machine.wait_until_succeeds("test -s /run/halmasuit-late-kbd.node", timeout=30)
    late_node = machine.succeed("cat /run/halmasuit-late-kbd.node").strip()
    late_dev = devnum(late_node)

    def late_held():
        return any((r[1], r[2]) == late_dev for r in input_fds(pid))

    def await_late_open(last_try):
        if late_held():
            return True
        if last_try:
            raise AssertionError(
                f"halmasuit PID {pid} never opened the late uinput keyboard "
                f"{late_node} (device {late_dev}); input fds now {input_fds(pid)}"
            )
        return False

    retry(await_late_open, timeout=datetime.timedelta(seconds=30))
    boot.assert_renderer_credentials(machine, pid, "late keyboard attached")
    print(f"PASS: PID {pid} opened the late uinput keyboard {late_node} {late_dev}")

    def press_late_key(last_try):
        machine.succeed("systemctl kill -s SIGUSR1 halmasuit-late-kbd.service")
        if greeter_got("0x63"):
            return True
        if last_try:
            raise AssertionError(
                f"late uinput keyboard {late_node}: key 'c' never reached the "
                f"greeter (no 'key press keysym=0x63'); halmasuit input fds "
                f"now {input_fds(pid)}"
            )
        return False

    retry(press_late_key, timeout=datetime.timedelta(seconds=30))
    print("PASS: keystroke on the late uinput keyboard reached the greeter")

    machine.succeed("systemctl stop halmasuit-late-kbd.service")

    def await_late_released(last_try):
        if not late_held():
            return True
        if last_try:
            raise AssertionError(
                f"late uinput keyboard {late_node} was destroyed but halmasuit "
                f"PID {pid} still holds device {late_dev}; input fds now "
                f"{input_fds(pid)}"
            )
        return False

    retry(await_late_released, timeout=datetime.timedelta(seconds=30))
    print(f"PASS: PID {pid} released device {late_dev} after the late keyboard was destroyed")

    # ── 4. keyd grabs the keyboard ──────────────────────────────────
    machine.succeed("systemctl start keyd.service")
    machine.wait_until_succeeds(
        "journalctl -b -u keyd -o cat --no-pager | grep -F 'DEVICE: match'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        "grep -qF 'keyd virtual keyboard' /proc/bus/input/devices", timeout=30
    )
    print(
        "keyd started:\n"
        + journal("-u keyd")
        + f"halmasuit input fds after keyd: {input_fds(pid)}"
    )
    press_until_seen("b", "0x62", "after keyd grabbed the keyboard")
    print("PASS: keystroke reached the greeter through keyd")

    # ── 5. keyd restart: keystroke reaches the greeter, fds coherent ─
    machine.succeed("systemctl restart keyd.service")
    # Press only once the restarted keyd holds its grab: before it, a
    # keystroke would still arrive on halmasuit's stage-1 fd for the
    # physical keyboard. After it, only an fd on the new virtual
    # keyboard can deliver the key (the old one's device number may be
    # reused, so the held-fd wait is readiness, the press is the proof).
    machine.wait_until_succeeds(
        "journalctl -b -o cat --no-pager "
        "_SYSTEMD_INVOCATION_ID=$(systemctl show -p InvocationID --value keyd) "
        "| grep -F 'DEVICE: match'",
        timeout=30,
    )

    def keyd_virtual_devnum():
        rc, handlers = machine.execute(
            "grep -A4 -F 'N: Name=\"keyd virtual keyboard\"' "
            "/proc/bus/input/devices | grep '^H:'"
        )
        nodes = [h for h in handlers.split() if h.startswith("event")]
        if rc != 0 or len(nodes) != 1:
            return None
        return devnum(f"/dev/input/{nodes[0]}")

    def await_keyd_virtual_held(last_try):
        dev = keyd_virtual_devnum()
        if dev is not None and any((r[1], r[2]) == dev for r in input_fds(pid)):
            return True
        if last_try:
            raise AssertionError(
                f"halmasuit PID {pid} never opened the restarted keyd virtual "
                f"keyboard (device {dev}); input fds now {input_fds(pid)}"
            )
        return False

    retry(await_keyd_virtual_held, timeout=datetime.timedelta(seconds=30))
    press_until_seen("d", "0x64", "after keyd restart")
    print("PASS: keystroke reached the greeter after keyd restart")

    def fds_coherent(last_try):
        rows = input_fds(pid)
        devs = [(r[1], r[2]) for r in rows]
        live = live_devnums()
        duplicates = len(devs) != len(set(devs))
        stale = [d for d in devs if d not in live]
        if not duplicates and not stale:
            return True
        if last_try:
            raise AssertionError(
                f"halmasuit PID {pid} input fds after keyd restart: "
                f"duplicate device numbers: {duplicates}; device numbers with "
                f"no live /dev/input/event* node: {stale}; fds {rows}; live "
                f"{sorted(live)}"
            )
        return False

    retry(fds_coherent, timeout=datetime.timedelta(seconds=30))
    print(f"PASS: PID {pid} input fds are unique and all live after keyd restart")

    # ── 6. credentials unchanged across device replacement ──────────
    boot.assert_renderer_credentials(machine, pid, "after keyd restart")

    # ── 7. libinput loaded its device quirks ────────────────────────
    # halmasuit creates its libinput context in the initramfs; the
    # quirks data must be there, or every device runs without them
    # for the whole boot.
    quirks = machine.succeed(
        "journalctl -b -u halmasuit -o cat | "
        "grep -E 'failed to find data files|Failed to load the device quirks' || true"
    ).strip()
    assert not quirks, f"libinput could not load its quirks in the initramfs:\n{quirks}"
    print("PASS: libinput loaded its device quirks")
  '';
}
