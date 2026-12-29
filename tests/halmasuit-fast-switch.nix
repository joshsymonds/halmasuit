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
  systemLock ? false,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };

  media = "${pkgs.python3}/bin/python3 -I -u ${./lib/fast_switch_media.py}";

  # wev maps an xdg_toplevel and binds wl_keyboard. Keep the broker's
  # leader distinct from the window PID. Append so a second launch for
  # the same user is observable even if the old window is still alive.
  desktop = pkgs.writeShellScript "fast-switch-desktop" ''
    set -eu
    umask 077
    WAYLAND_DEBUG=client ${pkgs.wev}/bin/wev > /dev/null 2> "$HOME/desktop.wire" &
    window=$!
    # Keep writing into this login's private graph across parking and
    # restore. Only the installed session launcher starts the adapter.
    (
      while ! test -S "$XDG_RUNTIME_DIR/pipewire-0"; do ${pkgs.coreutils}/bin/sleep 0.1; done
      exec ${pkgs.pipewire}/bin/pw-play --raw --format s16 --rate 48000 --channels 2 - < /dev/zero
    ) &
    player=$!
    ${media} client camera > "$HOME/camera.log" &
    camera=$!
    ${media} client microphone > "$HOME/microphone.log" &
    microphone=$!
    printf "%s" "$camera" > "$HOME/camera.pid"
    printf "%s" "$XDG_SESSION_ID" > "$HOME/session.id"
    printf '%s %s %s\n' "$$" "$window" "$WAYLAND_DISPLAY" >> "$HOME/desktop"
    # Closing this desktop's only window ends the login.
    wait "$window" || test "$?" -eq 143
    kill "$player" "$camera" "$microphone"
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-fast-switch" + pkgs.lib.optionalString systemLock "-lock";
  skipTypeCheck = true;

  nodes.machine = { config, ... }: {
    imports = [
      ../nix/module.nix
      ./lib/test-user.nix
    ];

    # The test harness forces acpi_pm. On Q35 that clock stopped
    # advancing during S3 resume. Override it only in the sleep guest.
    boot.kernelParams = pkgs.lib.mkAfter (pkgs.lib.optionals (!systemLock) [ "clocksource=kvm-clock" ]);

    # One duplex card exercises independent playback and capture owners.
    # Use loopback on kernels without VIVID. The installed module alone
    # supplies device rules, provider accounts and service confinement.
    boot.initrd.kernelModules = [ "snd-dummy" "v4l2loopback" ];
    boot.extraModprobeConfig = ''
      options snd-dummy index=0 pcm_devs=1 pcm_substreams=1
      options v4l2loopback devices=1 video_nr=0
    '';
    # Leave depmod indexes to NixOS when merging the external module.
    boot.extraModulePackages = [
      (pkgs.runCommand "fast-switch-camera-module" {} ''
        cd ${config.boot.kernelPackages.v4l2loopback}
        for driver in lib/modules/*/updates/v4l2loopback.ko*; do
          install -Dm644 "$driver" "$out/$driver"
        done
      '')
    ];

    # Allow the ordinary logind delay inhibitor through stock policy.
    # Inspect the descriptors before the kernel suspends as well as after.
    security.polkit.enable = !systemLock;
    systemd.services.observe-cutoff = pkgs.lib.mkIf (!systemLock) {
      wantedBy = [ "systemd-suspend.service" ];
      before = [ "systemd-suspend.service" ];
      serviceConfig.Type = "oneshot";
      path = [ pkgs.systemd pkgs.gnugrep pkgs.coreutils ];
      script = ''
        for stream in p c; do
          grep -x closed /proc/asound/card0/pcm0$stream/sub0/status
        done
        test ! -e /run/seat-camera/frames
        test ! -e /run/seat-mic/pcm
        test ! -e /run/seat-playback/pcm
        pid=$(systemctl show -P MainPID seat-camera.service)
        test "$pid" -gt 1
        targets=$(readlink /proc/"$pid"/fd/*)
        if grep -Fx /dev/video0 <<< "$targets"; then exit 1; fi
        touch /run/media-closed-before-suspend
      '';
    };

    # Snapshot the real nodes before switch-root, before providers exist.
    # Keep this observation separate from the rootfs owner checks.
    boot.initrd.systemd.storePaths = [ "${pkgs.coreutils}/bin/stat" ];
    boot.initrd.systemd.services.media-permissions = {
      wantedBy = [ "initrd.target" ];
      before = [ "initrd.target" ];
      after = [ "systemd-modules-load.service" "systemd-udev-trigger.service" ];
      unitConfig.DefaultDependencies = false;
      serviceConfig = {
        Type = "oneshot";
        ExecStartPre = "${config.boot.initrd.systemd.package}/bin/udevadm settle --timeout=20";
        ExecStart = "${pkgs.coreutils}/bin/stat -c %%u:%%g:%%a:%%n"
          + " /dev/snd/controlC0 /dev/snd/pcmC0D0p /dev/snd/pcmC0D0c /dev/video0";
        StandardOutput = "file:/run/media-permissions";
      };
    };

    services.halmasuit = {
      enable = true;
      fastUserSwitching = true;
      inherit systemLock;
      pamService = if systemLock then "halmasuit-switch-test" else "halmasuit";
      package = halmasuit;
      session.package = halmasuit-session;
      seatDevices = {
        audioPackage = halmasuit-audio;
        outputPackage = halmasuit-output;
        cameraDevice = "/dev/video0";
        microphoneDevice = "/dev/snd/pcmC0D0c";
      };
      wallpaper = { type = "image"; source = ./fixtures/wallpaper.png; };
      greeterCommand = "${pkgs.writeShellScript "fast-switch-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        export HALMASUIT_TESTCLIENT_LAYER=top
        export HALMASUIT_TESTCLIENT_TAG=$$
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };

    # Both primary groups must meet the broker's UID_MIN floor.
    users.users.test.group = "test";
    users.users.test.extraGroups = [ "audio" ]; # test-user.nix already includes video
    users.groups.test.gid = 1000;
    users.users.alice = {
      isNormalUser = true;
      uid = 1001;
      group = "alice";
      extraGroups = [ "audio" "video" ];
      password = "testpassword";
    };
    users.groups.alice.gid = 1001;
    environment.systemPackages = [ halmasuit-vm-client ];

    virtualisation = {
      # Suspend needs a suspendable store and a PCI PM capable GPU.
      # virtiofs rejects freeze, including when used for test shares.
      useNixStoreImage = !systemLock;
      sharedDirectories = pkgs.lib.mkIf (!systemLock) (pkgs.lib.mkForce { });
      memorySize = 2048;
      cores = 2;
      qemu.options = [
        "-vga none"
        (if systemLock then "-device virtio-gpu-pci" else
          "-device pcie-root-port,id=seatgpu,chassis=1 -device virtio-gpu-pci,bus=seatgpu,x-pcie-pm-no-soft-reset=on")
        "-device virtio-keyboard-pci"
      ];
    };
  };

  testScript = ''
    import json
    import re
    import sys
    from typing import NamedTuple

    sys.path.insert(0, "${driverInputs.visual}")
    import visual
    sys.path.insert(0, "${./seat}")
    from sleep import suspend_and_wake

    def check_devices(state="active"):
        # Probe the real account groups, including before PAM has created
        # either login. Don't create a third login to check access.
        for user in ("test", "alice", "seat-output", "seat-camera", "seat-mic"):
            machine.succeed(
                f"setpriv --reuid={user} --regid={user} --init-groups "
                f"${media} opens {user} {state}"
            )

    playback_status = "/proc/asound/card0/pcm0p/sub0/status"
    capture_pcm = "/proc/asound/card0/pcm0c/sub0"
    route = "/run/seat-playback/pcm"

    def provider(unit, user):
        pid = int(machine.succeed(f"systemctl show -P MainPID {unit}.service"))
        assert pid > 1, unit
        machine.succeed(f"test $(stat -c %U /proc/{pid}) = {user}")
        return pid

    def playback(user, desktop):
        # The installed login adapter must be the peer actually feeding
        # the process holding the hardware, even with both players alive.
        machine.wait_until_succeeds(f"grep -Eq '^state:[[:space:]]+RUNNING' {playback_status}", timeout=30)
        service = provider("seat-playback", "seat-output")
        adapter = int(machine.succeed(f"pgrep -P {desktop.leader} -u {user} -x halmasuit-audio"))
        machine.succeed(
            f"grep -Eq '^owner_pid[[:space:]]*:[[:space:]]*{service}$' {playback_status}",
            f"pgrep -P {desktop.leader} -u {user} -x pw-play",
        )
        # ss lists local address/inode followed by peer address/inode.
        sockets = machine.succeed("${pkgs.iproute2}/bin/ss -HOxnp | grep -F /run/seat-playback/pcm")
        peers = []
        for line in sockets.splitlines():
            fields = line.split()
            if route in fields and f"pid={service}," in line:
                peers.append(int(fields[fields.index(route) + 3]))
        assert len(peers) == 1, peers
        machine.succeed(f"readlink /proc/{adapter}/fd/* | grep -Fx 'socket:[{peers[0]}]'")
        return adapter, peers[0]

    def camera_fd(expected):
        pid = provider("seat-camera", "seat-camera")
        # The provider opens transient logind state files. Retry only
        # incomplete snapshots, then assert against the full result.
        targets = machine.wait_until_succeeds(f"readlink /proc/{pid}/fd/*", timeout=5).splitlines()
        assert ("/dev/video0" in targets) == expected, targets

    def microphone_running():
        pid = provider("seat-mic", "seat-mic")
        status = machine.succeed(f"cat {capture_pcm}/status")
        assert re.search(r"^state:\s+RUNNING$", status, re.M), status
        assert re.search(rf"^owner_pid\s*:\s*{pid}$", status, re.M), status

    def capture_event(user, device, event):
        line = machine.wait_until_succeeds(
            f"tail -1 /home/{user}/{device}.log | grep -w '^{event}'", timeout=15,
        )
        return line.split()

    def request(user, *devices):
        # An earlier prompt, even for this same login, cannot authorize a key.
        cursor = json.loads(machine.succeed("journalctl -b -u halmasuit -n1 -o json"))["__CURSOR"]
        machine.succeed("touch " + " ".join(f"/home/{user}/{d}.try" for d in devices))
        for device in devices:
            capture_event(user, device, "request")
            machine.wait_until_succeeds(
                f"journalctl -b -u halmasuit --after-cursor='{cursor}' -o cat "
                f"| grep -iF '{device} pending - Ctrl+Alt+Shift'", timeout=15,
            )
        camera_fd(False)

    def approve_camera(user, after):
        # A queued frame from before approval must never become frame one.
        before = int(machine.succeed("cat /run/camera-pattern/current"))
        machine.send_key("ctrl-alt-shift-c")
        _, first_frame = capture_event(user, "camera", "streaming")
        assert int(first_frame) > max(after, before), (user, first_frame, after, before)
        camera_fd(True)

    def capture(user, parked=None, after=0):
        machine.wait_until_succeeds(
            "test -S /run/seat-camera/frames && test -S /run/seat-mic/pcm", timeout=15,
        )
        camera_fd(False)
        machine.succeed(f"grep -x closed {capture_pcm}/status")
        if parked:
            # Attempt from the original, still-live PAM session while
            # the new listeners are unclaimed. A busy route proves nothing.
            machine.succeed(f"touch /home/{parked}/camera.try /home/{parked}/microphone.try")
            for device in ("camera", "microphone"):
                capture_event(parked, device, "denied")
        request(user, "camera", "microphone")
        machine.succeed(f"grep -x closed {capture_pcm}/status")
        approve_camera(user, after)
        # Camera approval must leave the other request pending.
        machine.succeed(
            f"grep -x closed {capture_pcm}/status",
            f"tail -1 /home/{user}/microphone.log | grep -x request",
        )
        machine.send_key("ctrl-alt-shift-m")
        check_devices()
        capture_event(user, "microphone", "streaming")
        microphone_running()
        # The provider can downmix stereo hardware to the mono wire format.
        params = machine.succeed(f"cat {capture_pcm}/hw_params")
        assert "format: S16_LE" in params.splitlines(), params
        assert re.search(r"^channels: [12]$", params, re.M), params
        assert re.search(r"^rate: 48000\b", params, re.M), params
        camera_fd(True)

    def withdrawn():
        machine.succeed(
            f"test ! -e {route}",
            "test ! -e /run/seat-camera/frames",
            "test ! -e /run/seat-mic/pcm",
            f"grep -x closed {playback_status}",
            f"grep -x closed {capture_pcm}/status",
        )
        check_devices("idle")

    class Desktop(NamedTuple):
        leader: int
        window: int
        display: str
        inode: int

    def identity(user):
        leader, window, display = machine.succeed(f"cat /home/{user}/desktop").split()
        leader, window = int(leader), int(window)
        sid = machine.succeed(f"cat /home/{user}/session.id")
        assert re.fullmatch(r"[a-zA-Z0-9]+", sid), sid
        info = machine.succeed(f"loginctl show-session {sid} -p Seat -p VTNr -p Type -p Name")
        assert set(info.splitlines()) == {"Seat=", "VTNr=0", "Type=wayland", f"Name={user}"}, info
        assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", display), display
        machine.succeed(
            f"test -S {display}",
            f"test $(stat -c %U /proc/{leader}) = {user}",
            f"test $(stat -c %U /proc/{window}) = {user}",
            f"test $(awk '/^PPid:/ {{print $2}}' /proc/{window}/status) = {leader}",
        )
        return Desktop(leader, window, display, int(machine.succeed(f"stat -c %i {display}")))

    def assert_window(desktop):
        # ListWindows gets the client's PID from SO_PEERCRED.
        reply = machine.succeed(
            "busctl --system --json=short call org.halmasuit.Compositor1 "
            "/org/halmasuit/Compositor1 org.halmasuit.Compositor1 ListWindows"
        )
        windows = json.loads(reply)["data"][0]
        assert desktop.window in [pid for pid, _, _ in windows], (desktop, windows)

    def wait_event(name, count):
        machine.wait_until_succeeds(
            f"test $(journalctl -b -u halmasuit -o cat | grep -cF {name}) -ge {count}",
            timeout=60,
        )

    foreground = []

    def check_history(opened, ended):
        events = visual.introspect_events(machine)
        names = [e["event"] for e in events]
        changes = [i for i, name in enumerate(names) if name == "foreground_changed"]
        actual = [events[i]["to"] for i in changes]
        assert actual == foreground, (actual, foreground)
        greeters = [e["pid"] for e in events if e["event"] == "greeter_spawned"]
        assert len(set(greeters)) == len(greeters) == foreground.count("greeter"), greeters
        assert names.count("session_ended") == ended, names.count("session_ended")
        # Each new session needs both signals before promotion, in either
        # order. Reauthentication must produce neither signal.
        for name in ("session_opened", "session_client_first_frame"):
            indices = [i for i, event in enumerate(names) if event == name]
            assert len(indices) == opened, (name, indices)
            for n, index in enumerate(indices):
                assert changes[2 * n] < index < changes[2 * n + 1], (name, index, changes)
        return greeters[-1]

    def greeter(opened, ended):
        foreground.append("greeter")
        wait_event("foreground_changed", len(foreground))
        wait_event("greeter_spawned", foreground.count("greeter"))
        if ended:
            wait_event("session_ended", ended)
        pid = check_history(opened, ended)
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: keyboard enter'",
            timeout=30,
        )
        return pid

    def authenticate(user, password, *, reject=False):
        # Keep the client's conversation transcript (including answers)
        # out of the driver log. Exit 2 specifically denotes auth_error.
        status, error = machine.execute(
            "runuser -u halmasuit-greeter -- halmasuit-vm-client full-auth "
            f"/run/halmasuit/greetd.sock {user} --password-file /run/{password}.pw "
            "--cmd ${desktop} --timeout 30 2>&1 >/dev/null"
        )
        if reject:
            assert status == 2 and "auth_failed:" in error, (status, error)
        else:
            assert status == 0, (status, error)

    # Only synthetic probes go through the keyboard. Inspect client-side
    # wl_keyboard deliveries, including any queued while parked.
    def wait_keyboard(user, pattern, count=1):
        machine.wait_until_succeeds(
            f"test $(grep -Ec 'wl_keyboard[@#][0-9]+[.]{pattern}' /home/{user}/desktop.wire) "
            f"-ge {count}", timeout=30,
        )

    def check_keys(user, expected):
        trace = machine.succeed(f"grep -E 'wl_keyboard.*[.](enter|leave|key)[(]' /home/{user}/desktop.wire")
        focused = False
        received = []
        for event, args in re.findall(r"wl_keyboard[@#]\d+\.(enter|leave|key)\((.*)\)", trace):
            if event != "key":
                focused = event == "enter"
                received.append(event)
                continue
            # Even a modifier or a release must never reach a parked client.
            assert focused, (user, trace)
            _, _, code, pressed = map(int, args.split(","))
            if pressed and code not in (29, 42, 56, 88):  # Ctrl, Shift, Alt, F12
                received.append(code)
        assert received == expected, (user, received, expected)

    def login(user, key, code, opened, ended=0, original=None):
        authenticate(user, user)
        foreground.append("session")
        wait_event("foreground_changed", len(foreground))
        check_history(opened, ended)
        wait_keyboard(user, "enter", 2 if original else 1)
        current = identity(user)
        if original:
            assert current == original, (original, current)
        assert_window(current)
        machine.send_key(key)
        wait_keyboard(user, f"key[(].*, {code}, 0[)]")  # release before the next chord
        check_devices()
        return current

    def park(user, desktop, opened, *, lose_camera=False, stalled=False):
        camera_fd(True)
        microphone_running()
        if lose_camera:
            owner = provider("seat-camera", "seat-camera")
            machine.succeed(f"kill -STOP {owner}")
            machine.wait_until_succeeds(f"grep -Eq '^State:[[:space:]]+T' /proc/{owner}/status")
        if stalled:
            reader = int(machine.succeed(f"cat /home/{user}/camera.pid"))
            machine.succeed(f"kill -STOP {reader}")
        if stalled and ${if systemLock then "True" else "False"}:
            # VT release must wait for all owners, even with clients
            # stopped. No sleep or voluntary application cleanup.
            machine.succeed(
                "timeout 20 ${pkgs.kbd}/bin/chvt 2",
                "grep -x tty2 /sys/class/tty/tty0/active",
                "journalctl -b -u halmasuit | grep -F VT_RELSIG_HANDLED",
            )
            camera_fd(False)
            withdrawn()
            machine.succeed("timeout 20 ${pkgs.kbd}/bin/chvt 1")
            machine.wait_until_succeeds(
                "journalctl -b -u halmasuit | grep -F VT_ACQSIG_HANDLED", timeout=20,
            )
        elif not stalled and not lose_camera and ${if systemLock then "False" else "True"}:
            machine.succeed("systemd-inhibit --list --no-pager | grep -E 'halmasuit.*sleep.*delay'")
            suspend_and_wake(machine)
            machine.succeed("test -f /run/media-closed-before-suspend")
        else:
            machine.send_key("ctrl-alt-f12")
        wait_keyboard(user, "leave")
        if lose_camera:
            # Closing input and playback alone must not clear the camera
            # barrier. Exit of this exact owner is the alternative to ACK.
            machine.wait_until_succeeds(f"grep -x closed {playback_status}", timeout=10)
            camera_fd(True)
            events = visual.introspect_events(machine)
            assert sum(e["event"] == "greeter_spawned" for e in events) == foreground.count("greeter")
            machine.succeed(f"kill -KILL {owner}")
            machine.wait_until_succeeds(f"test ! -d /proc/{owner}")
        pid = greeter(opened, 0)
        if ${if systemLock then "True" else "False"}:
            machine.succeed(
                f"grep -azx HALMASUIT_LOCK_USER={user} /proc/{pid}/environ >/dev/null",
                f"grep -azx HALMASUIT_FAST_USER_SWITCHING=1 /proc/{pid}/environ >/dev/null",
            )
        assert identity(user) == desktop
        if not lose_camera:
            camera_fd(False)
        withdrawn()
        capture_event(user, "microphone", "closed")
        if stalled:
            machine.succeed(f"grep -Eq '^State:[[:space:]]+T' /proc/{reader}/status")
            return pid, int(machine.succeed("cat /run/camera-pattern/current"))
        _, last_frame = capture_event(user, "camera", "closed")
        return pid, int(last_frame)

    def logout(desktop, ended):
        machine.succeed(f"kill -TERM {desktop.window}")
        greeter(2, ended)
        machine.wait_until_succeeds(
            f"test ! -e {desktop.display} && test ! -d /proc/{desktop.leader} "
            f"&& test ! -d /proc/{desktop.window}", timeout=30,
        )
        camera_fd(False)
        withdrawn()

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")
    with subtest("Coldplug denies raw media to both audio and video group members"):
        machine.succeed("udevadm settle")
        initrd = machine.succeed("cat /run/media-permissions").splitlines()
        for node, owner in (
            ("snd/controlC0", "seat-output"), ("snd/pcmC0D0p", "seat-output"),
            ("snd/pcmC0D0c", "seat-mic"), ("video0", "seat-camera"),
        ):
            assert f"0:0:600:/dev/{node}" in initrd, (node, initrd)
            machine.succeed(
                f"test -c /dev/{node}",
                f"test $(stat -c %U /dev/{node}) = {owner}",
            )
            info = machine.succeed(f"udevadm info -q property -n /dev/{node}")
            assert not re.search(r"TAGS=.*:(uaccess|xaccess-[^:]*):", info), info
        withdrawn()
        machine.succeed(
            "systemd-run --unit=camera-pattern --uid=seat-camera "
            "--property=RuntimeDirectory=camera-pattern ${media} source"
        )
        machine.wait_until_succeeds("test -e /run/camera-pattern/ready", timeout=15)
    greeter(0, 0)
    main_pid = "systemctl show -P MainPID halmasuit.service"
    compositor = int(machine.succeed(main_pid))
    assert compositor > 1
    for user, password in (("test", "test"), ("alice", "testpassword")):
        machine.succeed(
            f"printf %s {password} | install -m600 -o halmasuit-greeter /dev/stdin /run/{user}.pw"
        )

    with subtest("Park the first login and open a distinct desktop"):
        first = login("test", "a", 30, opened=1)
        check_keys("test", ["enter", 30])
        capture("test")
        # Stop just the camera. The same desktop must request and obtain
        # fresh consent while microphone capture continues uninterrupted.
        machine.send_key("ctrl-alt-shift-c")
        _, stopped = capture_event("test", "camera", "closed")
        camera_fd(False)
        microphone_running()
        request("test", "camera")
        approve_camera("test", int(stopped))
        microphone_running()
        # Freeze the accepted client with its socket still open. Withdrawal
        # has to work without any cooperation from the outgoing session.
        adapter, old_socket = playback("test", first)
        machine.succeed(f"kill -STOP {adapter}")
        try:
            machine.wait_until_succeeds(f"grep -Eq '^State:[[:space:]]+T' /proc/{adapter}/status")
            _, cutoff = park("test", first, opened=1, stalled=True)
            second = login("alice", "b", 48, opened=2)
            playback("alice", second)
            machine.succeed(f"readlink /proc/{adapter}/fd/* | grep -Fx 'socket:[{old_socket}]'")
        finally:
            machine.succeed(f"kill -CONT {adapter}")
        machine.wait_until_succeeds(
            f"! readlink /proc/{adapter}/fd/* | grep -Fx 'socket:[{old_socket}]'", timeout=10,
        )
        machine.succeed(f"kill -0 {adapter}", f"pgrep -P {first.leader} -u test -x pw-play")
        playback("alice", second)
        # Drain the old socket only after Alice has a desktop and live
        # playback. No frame written after the handoff may be in it.
        machine.succeed("kill -CONT $(cat /home/test/camera.pid)")
        _, last_test = capture_event("test", "camera", "closed")
        assert int(last_test) <= cutoff, (last_test, cutoff)
        capture("alice", parked="test", after=cutoff)
        assert second.display != first.display
        assert identity("test") == first
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48])

    if ${if systemLock then "True" else "False"}:
        with subtest("Locking a parked login leaves the other user in control"):
            machine.succeed(
                f"runuser -u test -- env HALMASUIT_DISPLAY={first.display} halmasuitctl lock | grep -x locked",
                f"runuser -u alice -- env HALMASUIT_DISPLAY={second.display} halmasuitctl status | grep -x unlocked",
            )
            machine.fail(f"runuser -u test -- env HALMASUIT_DISPLAY={second.display} halmasuitctl lock")
            assert_window(second)

    with subtest("A wrong password leaves both desktops parked"):
        pid, last_alice = park("alice", second, opened=2, lose_camera=${if systemLock then "True" else "False"})
        authenticate("test", "alice", reject=True)
        withdrawn()
        machine.send_key("g")
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: key press keysym=0x67'",
            timeout=30,
        )
        assert check_history(2, 0) == pid
        assert identity("test") == first and identity("alice") == second
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("PAM restores the original desktop and only it receives input"):
        login("test", "c", 46, opened=2, original=first)
        resumed, new_socket = playback("test", first)
        assert resumed == adapter and new_socket != old_socket
        capture("test", parked="alice", after=last_alice)
        check_keys("test", ["enter", 30, "leave", "enter", 46])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("First logout preserves Alice through restore and final logout"):
        logout(first, ended=1)
        assert identity("alice") == second
        login("alice", "d", 32, opened=2, ended=1, original=second)
        playback("alice", second)
        capture("alice")
        check_keys("alice", ["enter", 48, "leave", "enter", 32])
        logout(second, ended=2)

    check_history(2, 2)
    assert int(machine.succeed(main_pid)) == compositor
    visual.assert_no_flash_stream(machine)
  '';
}
