# Consolidated NixOS VM test for halmasuit's Phase A deployment.
#
# Replaces the earlier halmasuit-introspect.nix one-shot. Boots a single
# NixOS machine with services.halmasuit.enable and exercises the full
# integration across sequential suites driven off the structured event
# bus:
#
#   1. Lifecycle events (Started → Init → WaylandReady → GreetdReady)
#   2. Wayland, greetd and greeter lease sockets bound on disk with correct permissions
#   3. Wayland globals advertised (wl_compositor + xdg_wm_base + wl_seat
#      + wl_output + wl_shm) — verified by a real wayland-info client
#   4. Full greetd auth round-trip via halmasuit-vm-client →
#      compositor relays to the halmasuit-session broker (real
#      pam_unix) → SessionRequested → broker forks the `true` session
#      leader → SessionOpened → SessionEnded{exited:0}. The session
#      never paints, so the Amendment-A5 two-key swap correctly does
#      NOT fire (no greeter_terminated, no ForegroundChanged{session},
#      greeter stays alive — a session that never shows must not blank
#      the greeter). The two-key swap+revert WITH a painting session
#      is proven by visual-revert.nix / visual-foreground.nix.
#   5. Clean shutdown via systemctl stop
#   6. Renderer failure, recovery and independent greeter exit
#
# The greeter peer in suite 4 runs as a real non-root system user
# (halmasuit-greeter, uid 999) so SO_PEERCRED authorization exercises
# the production shape. The wrong-UID-rejection path itself is covered
# by halmasuit-greetd unit tests:
#   - listener_accept_authorized_returns_when_uid_matches (positive)
#   - listener_accept_authorized_drops_when_uid_does_not_match (negative)
#   - listener_bind_rejects_world_accessible_mode (mode validation)
# in crates/halmasuit-greetd/src/server.rs.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-vm-client,
}:

let
  pkgs = import nixpkgs { inherit system; };

  # Leave a descendant for PID 1 to clean up, even when the greeter
  # exits successfully on its own. Suite 4 drives greetd independently.
  greeterCommand = pkgs.writeShellScript "halmasuit-test-greeter" ''
    set -eu
    test "$#" -eq 0
    test "$GREETD_SOCK" = /run/halmasuit/greetd.sock
    test "$WAYLAND_DISPLAY" = /run/halmasuit/wayland-0
    test "$XDG_RUNTIME_DIR" = /run/halmasuit
    trap 'exit 0' USR1
    ${pkgs.coreutils}/bin/sleep infinity &
    wait
  '';

  # Minimal raw Wayland client. Keep an initrd toplevel and layer role
  # connected across switch-root so pivot cleanup cannot pass vacuously.
  pivotClient = pkgs.writeText "halmasuit-pivot-client.py" ''
    import os
    import signal
    import socket
    import struct
    import time

    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(30)
    deadline = time.monotonic() + 30
    while True:
        try:
            sock.connect("/run/halmasuit/wayland-0")
            break
        except (FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.1)

    def wire_string(value):
        value = value.encode() + b"\0"
        return struct.pack("<I", len(value)) + value + b"\0" * (-len(value) % 4)

    def send(sender, opcode, payload=b""):
        sock.sendall(struct.pack("<II", sender, ((8 + len(payload)) << 16) | opcode) + payload)

    def receive():
        def exact(size):
            data = b""
            while len(data) < size:
                part = sock.recv(size - len(data))
                if not part:
                    raise RuntimeError("Wayland peer closed before pivot")
                data += part
            return data
        sender, header = struct.unpack("<II", exact(8))
        opcode, payload = header & 0xffff, exact((header >> 16) - 8)
        if sender == 1 and opcode == 0:
            raise RuntimeError(f"Wayland protocol error: {payload!r}")
        return sender, opcode, payload

    send(1, 1, struct.pack("<I", 2))  # wl_display.get_registry
    send(1, 0, struct.pack("<I", 3))  # wl_display.sync
    globals = {}
    while True:
        sender, opcode, payload = receive()
        if sender == 3 and opcode == 0:
            break
        if sender == 2 and opcode == 0:
            name, length = struct.unpack_from("<II", payload)
            interface = payload[8:8 + length - 1].decode()
            globals[interface] = name

    for interface, version, object_id in (
        ("wl_compositor", 1, 4),
        ("xdg_wm_base", 1, 5),
        ("zwlr_layer_shell_v1", 1, 6),
    ):
        send(2, 0, struct.pack("<I", globals[interface])
             + wire_string(interface) + struct.pack("<II", version, object_id))

    send(4, 0, struct.pack("<I", 7))  # compositor.create_surface
    send(5, 2, struct.pack("<II", 8, 7))  # xdg_wm_base.get_xdg_surface
    send(8, 1, struct.pack("<I", 9))  # xdg_surface.get_toplevel
    send(7, 6)  # initial surface commit
    send(4, 0, struct.pack("<I", 10))
    send(6, 0, struct.pack("<IIII", 11, 10, 0, 2)
         + wire_string("pivot-test"))  # layer_shell.get_layer_surface, TOP
    send(11, 0, struct.pack("<II", 100, 100))  # layer_surface.set_size
    send(10, 6)
    send(1, 0, struct.pack("<I", 12))
    while True:
        sender, opcode, _ = receive()
        if sender == 12 and opcode == 0:
            break

    with open("/run/halmasuit-pivot-scene-ready", "w"):
        pass
    notify = os.environ["NOTIFY_SOCKET"]
    if notify.startswith("@"):
        notify = "\0" + notify[1:]
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as status:
        status.connect(notify)
        status.sendall(b"READY=1")
    sock.settimeout(None)
    while True:
        receive()
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-vm";

  nodes.machine =
    { pkgs, ... }:
    {
      imports = [ ../nix/module.nix ];

      # Exercise the full module option surface — no inline systemd env
      # patches. If a production deployment differs from this, it's a
      # module-design issue we want to catch here.
      services.halmasuit = {
        enable        = true;
        package       = halmasuit;
        # The compositor relays auth to the privileged halmasuit-session
        # broker (Epic R3/A4); enabling the compositor auto-provisions
        # the broker unit. Pin its package to the flake build.
        session.package = halmasuit-session;
        greeterUid    = 999;
        greeterGroup  = "halmasuit-greeter";
        compositorUid = 998;
        greeterCommand = "${greeterCommand}";
        # pamService + installPamConfig left at defaults.
      };

      # Greeter system user. uid 999 matches services.halmasuit.greeterUid
      # above; SO_PEERCRED on the greetd socket will only accept this uid.
      # Below UID_MIN (1000) on purpose: this is a system account, not a
      # human login.
      users.users.halmasuit-greeter = {
        isSystemUser = true;
        uid          = 999;
        group        = "halmasuit-greeter";
        description  = "halmasuit greeter peer (test)";
      };
      users.groups.halmasuit-greeter.gid = 999;

      # The user halmasuit-greetd will authenticate. Both uid AND gid
      # must be ≥ UID_MIN (1000) — the broker session-leader's
      # load-bearing floor (Epic R8/R11) refuses anything below.
      # Default NixOS normal-users land in group `users` (gid 100),
      # which the floor rejects (correctly!). Give alice her own group
      # with gid 1000.
      users.users.alice = {
        isNormalUser = true;
        uid          = 1000;
        group        = "alice";
        password     = "testpassword";
      };
      users.groups.alice.gid = 1000;

      # Tools the testScript invokes:
      # - wayland-utils: the `wayland-info` global discovery client.
      # - halmasuit-vm-client: drives the greetd protocol from the
      #   testScript via a stable CLI (separate package; built from
      #   crates/halmasuit-vm-client).
      # The privileged session launch is the halmasuit-session broker
      # (auto-provisioned by the module, socket-activated) — no spawn
      # helper on the closure to add here.
      environment.systemPackages = [
        pkgs.wayland-utils
        halmasuit-vm-client
      ];

      virtualisation = {
        memorySize = 512;
        cores      = 1;
        diskSize   = 1024;
      };
    };

  nodes.pivot =
    { pkgs, ... }:
    {
      imports = [ ../nix/module.nix ];
      services.halmasuit = {
        fromInitrd.enable = true;
        package = halmasuit;
        session.package = halmasuit-session;
        luks.package = pkgs.writeShellScriptBin "halmasuit-luks" ''
          exec ${pkgs.coreutils}/bin/sleep infinity
        '';
        greeterCommand = "${greeterCommand}";
      };
      boot.initrd.systemd.storePaths = [ pkgs.python3 pivotClient ];
      boot.initrd.systemd.services.halmasuit-pivot-client = {
        wantedBy = [ "initrd.target" ];
        after = [ "halmasuit.service" ];
        before = [ "initrd-switch-root.service" ];
        unitConfig = {
          DefaultDependencies = false;
          IgnoreOnIsolate = true;
          SurviveFinalKillSignal = "yes";
        };
        serviceConfig = {
          Type = "notify";
          NotifyAccess = "main";
          ExecStart = "${pkgs.python3}/bin/python3 ${pivotClient}";
        };
      };
      virtualisation = {
        memorySize = 2048;
        cores = 1;
        diskSize = 1024;
        qemu.options = [ "-vga none" "-device virtio-gpu-pci" ];
      };
    };

  testScript = ''
    import json
    import shlex

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")

    # The PID arrives asynchronously from the socket-activated supervisor.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -F greeter_spawned",
        timeout=30,
    )

    def captured_events():
        """
        Read journald's `-o cat` view of halmasuit's MESSAGE field and
        decode the two-layer JSON: the tracing-subscriber envelope, then
        the halmasuit-introspect inner JSON inside fields.json.
        Returns a list of (envelope, inner) tuples.
        """
        raw = machine.succeed("journalctl -u halmasuit -o cat --no-pager")
        out = []
        for line in raw.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                outer = json.loads(line)
            except Exception:
                continue
            if outer.get("target") != "halmasuit::event":
                continue
            inner_str = outer.get("fields", {}).get("json")
            if not inner_str:
                continue
            try:
                inner = json.loads(inner_str)
            except Exception:
                continue
            out.append((outer, inner))
        return out

    def find(events, event_name):
        return next(
            (inner for (_, inner) in events if inner.get("event") == event_name),
            None,
        )

    def find_phase(events, phase):
        return next(
            (inner for (_, inner) in events
             if inner.get("event") == "phase_entered" and inner.get("phase") == phase),
            None,
        )

    # ──────────────────────────────────────────────────────────────────
    # Suite 1: Lifecycle events
    # ──────────────────────────────────────────────────────────────────
    with subtest("lifecycle events"):
        events = captured_events()
        assert events, (
            "no halmasuit::event records captured. Raw journal: "
            + machine.succeed("journalctl -u halmasuit -o cat --no-pager")
        )
        started = find(events, "started")
        assert started is not None, f"no started event: {events}"
        assert isinstance(started.get("pid"), int) and started["pid"] > 0, (
            f"started.pid must be positive int: {started}"
        )
        assert started.get("version") == "0.1.0", (
            f"started.version must match Cargo.toml: {started}"
        )
        for phase in (
            "init",
            "drm_master_acquired",
            "wayland_ready",
            "greetd_ready",
            "deprivileged",
        ):
            evt = find_phase(events, phase)
            assert evt is not None, (
                f"no phase_entered{{phase={phase}}} event captured. Events: {events}"
            )

        # Suite 2.7 verifies the reported PID belongs to the configured child.
        greeter = find(events, "greeter_spawned")
        assert greeter is not None, f"no greeter_spawned event: {events}"
        assert isinstance(greeter.get("pid"), int) and greeter["pid"] > 0, (
            f"greeter_spawned.pid must be positive int: {greeter}"
        )

        phase_order = [
            inner["phase"]
            for (_, inner) in events
            if inner.get("event") == "phase_entered"
        ]
        init_idx = phase_order.index("init")
        dm_idx   = phase_order.index("drm_master_acquired")
        wr_idx   = phase_order.index("wayland_ready")
        gd_idx   = phase_order.index("greetd_ready")
        dp_idx   = phase_order.index("deprivileged")
        # Preserve the DRM acquisition and renderer readiness order.
        assert dm_idx < init_idx, (
            f"drm_master_acquired must precede init, got: {phase_order}"
        )
        # Init marks "smithay state assembled" — must precede the
        # Wayland socket being announced as ready for clients.
        assert init_idx < wr_idx, (
            f"init must precede wayland_ready, got: {phase_order}"
        )
        # Wayland socket exists before greetd's auth socket — a
        # greeter needs both, and the order pins which one to wait
        # for first when integrating.
        assert wr_idx < gd_idx, (
            f"wayland_ready must precede greetd_ready, got: {phase_order}"
        )
        # The deprivileged readiness marker follows listener setup.
        # Check actual process credentials independently in suite 2.5.
        assert gd_idx < dp_idx, (
            f"deprivileged must follow greetd_ready, got: {phase_order}"
        )

    # ──────────────────────────────────────────────────────────────────
    # Suite 2: Sockets on disk with correct permissions
    # ──────────────────────────────────────────────────────────────────
    with subtest("sockets on disk"):
        machine.succeed("systemctl is-active halmasuit-greeter.socket")
        machine.succeed("test -S /run/halmasuit-greeter.sock")
        lease_socket = machine.succeed(
            "stat -c '%u %a' /run/halmasuit-greeter.sock"
        ).strip()
        assert lease_socket == "998 600", f"greeter socket uid/mode: {lease_socket}"
        assert machine.succeed(
            "systemctl show -P Accept halmasuit-greeter.socket"
        ).strip() == "yes"

        rc, out = machine.execute("test -S /run/halmasuit/wayland-0")
        if rc != 0:
            listing = machine.execute("ls -la /run/halmasuit/ 2>&1")[1]
            raise AssertionError(
                f"wayland-0 socket missing. /run/halmasuit:\n{listing}"
            )
        rc, out = machine.execute("test -S /run/halmasuit/greetd.sock")
        if rc != 0:
            listing = machine.execute("ls -la /run/halmasuit/ 2>&1")[1]
            raise AssertionError(
                f"greetd.sock missing. /run/halmasuit:\n{listing}"
            )
        mode = machine.succeed("stat -c '%a' /run/halmasuit/greetd.sock").strip()
        assert mode == "660", f"greetd.sock should be mode 0660, got {mode}"

        # With services.halmasuit.greeterGroup = "halmasuit-greeter",
        # systemd sets the unit's Group=, so files halmasuit binds
        # inherit that gid. Verify the socket actually landed in the
        # right group — otherwise SO_PEERCRED would still pass but the
        # 0660 mode would lock the greeter out at connect-time.
        sock_group = machine.succeed(
            "stat -c '%G' /run/halmasuit/greetd.sock"
        ).strip()
        assert sock_group == "halmasuit-greeter", (
            f"greetd.sock should be group halmasuit-greeter (from "
            f"services.halmasuit.greeterGroup), got {sock_group!r}"
        )

        # Direct reachability probe: from the greeter user's uid, can
        # we actually open the socket file with write permission?
        # `connect(AF_UNIX)` requires write on the socket inode, so
        # `test -w` is a faithful proxy for "the greeter can connect".
        # Isolates module-config correctness from suite 4's auth-flow:
        # if 0660 + group=halmasuit-greeter is wrong (wrong mode, wrong
        # group, dropped Group= directive), this fails focused right
        # here rather than as a confusing connect-time timeout in
        # suite 4.
        machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "test -w /run/halmasuit/greetd.sock"
        )

    # ──────────────────────────────────────────────────────────────────
    # Suite 2.5: Process identity after privilege drop
    # ──────────────────────────────────────────────────────────────────
    with subtest("process runs as compositor uid after deprivilege"):
        pid = machine.succeed("systemctl show -P MainPID halmasuit.service").strip()
        assert int(pid) == started["pid"], f"renderer PID changed: {started} -> {pid}"
        compositor_gid = machine.succeed("id -g halmasuit-compositor").strip()
        input_gid = machine.succeed("getent group input | cut -d: -f3").strip()
        assert input_gid.isdigit(), f"missing input group: {input_gid!r}"
        assert compositor_gid == "998" and compositor_gid != input_gid, (
            f"invalid compositor gid {compositor_gid!r}, input gid {input_gid!r}"
        )

        # Credentials are per thread. Include the leader and every worker
        # in the same check, including saved IDs and filesystem IDs.
        task_raw = machine.succeed(
            f"grep -H -E '^(Uid|Gid|Groups|Cap(Bnd|Eff|Inh|Prm|Amb)):' /proc/{pid}/task/*/status"
        )
        tasks = {}
        for line in task_raw.strip().splitlines():
            path, field, value = line.split(":", 2)
            tasks.setdefault(path, {})[field] = value.strip()
        # The parked D-Bus holder threads alone guarantee more than one
        # task; fewer means this check would be vacuous.
        assert len(tasks) >= 2, (
            f"expected halmasuit to have worker threads, got {sorted(tasks)}"
        )
        assert f"/proc/{pid}/task/{pid}/status" in tasks
        for path, t in tasks.items():
            assert t.get("Uid", "").split() == ["998"] * 4, (
                f"{path}: every uid component must be 998, got {t.get('Uid')!r}"
            )
            assert t.get("Gid", "").split() == [compositor_gid] * 4, (
                f"{path}: every gid must be {compositor_gid}, got {t.get('Gid')!r}"
            )
            assert t.get("Groups") == "", (
                f"{path}: expected no supplementary groups, got {t.get('Groups')!r}"
            )
            for field in ("CapBnd", "CapInh", "CapAmb", "CapPrm", "CapEff"):
                assert t.get(field) == "0000000000000000", (
                    f"{path}: {field} must be empty on every thread, got {t.get(field)!r}"
                )

    # ──────────────────────────────────────────────────────────────────
    # Suite 2.7: PID 1 owns the supervisor and the whole greeter tree.
    # ──────────────────────────────────────────────────────────────────
    def greeter_instance(child):
        # Wait for the script to validate its argv/env and start its helper.
        machine.wait_until_succeeds(f"pgrep -P {child}", timeout=10)
        helper = int(machine.succeed(f"pgrep -P {child}"))
        machine.succeed(f"grep -zFxq '${greeterCommand}' /proc/{child}/cmdline")
        supervisor = int(machine.succeed(f"awk '/^PPid:/ {{print $2}}' /proc/{child}/status"))
        assert supervisor > 1
        machine.succeed(f"test $(awk '/^PPid:/ {{print $2}}' /proc/{supervisor}/status) = 1")
        exe = machine.succeed(f"readlink /proc/{supervisor}/exe").strip()
        assert exe.endswith("/halmasuit-greeter-supervisor"), exe
        for member in (supervisor, child):
            uids = machine.succeed(f"grep '^Uid:' /proc/{member}/status").split()[1:]
            assert uids == ["999"] * 4, f"greeter process {member} uids: {uids}"
            machine.succeed(f"grep -Eq '^CapEff:[[:space:]]+0+$' /proc/{member}/status")

        cgroup = machine.succeed(f"cut -d: -f3 /proc/{child}/cgroup").strip()
        unit = cgroup.rsplit("/", 1)[-1]
        assert unit.startswith("halmasuit-greeter@") and unit.endswith(".service"), unit
        properties = machine.succeed(
            "systemctl show -p MainPID -p ControlGroup -p KillMode -p StandardInput -p Environment "
            + shlex.quote(unit)
        )
        service = dict(line.split("=", 1) for line in properties.splitlines())
        assert service["MainPID"] == str(supervisor), service
        assert service["ControlGroup"] == cgroup, service
        assert service["KillMode"] == "control-group", service
        assert service["StandardInput"] == "socket", service
        env = service["Environment"].split()
        assert "HALMASUIT_COMPOSITOR_UID=998" in env
        assert "HALMASUIT_GREETER_COMMAND=${greeterCommand}" in env
        assert machine.succeed(f"cut -d: -f3 /proc/{helper}/cgroup").strip() == cgroup
        machine.succeed("test $(systemctl show -P NConnections halmasuit-greeter.socket) = 1")

        # The greeter and its descendants must not inherit the lease.
        lease = machine.succeed(f"readlink /proc/{supervisor}/fd/0").strip()
        assert lease.startswith("socket:["), lease
        descriptors = machine.succeed(f"readlink /proc/{child}/fd/* /proc/{helper}/fd/*")
        assert lease not in descriptors.splitlines(), f"greeter inherited {lease}"
        return (cgroup, supervisor, child, helper)

    def next_instance(count):
        machine.wait_until_succeeds(
            f"test $(journalctl -u halmasuit -o cat | grep -cF greeter_spawned) -ge {count}",
            timeout=60,
        )
        spawns = [e["pid"] for _, e in captured_events() if e["event"] == "greeter_spawned"]
        assert len(spawns) == count, spawns
        return greeter_instance(spawns[-1])

    def wait_for_cleanup(instance):
        cgroup, supervisor, child, helper = instance
        machine.wait_until_succeeds(
            f"test ! -d /proc/{supervisor} && test ! -d /proc/{child} && "
            f"test ! -d /proc/{helper} && test ! -d {shlex.quote('/sys/fs/cgroup' + cgroup)}",
            timeout=30,
        )

    with subtest("unprivileged greeter service before any PAM activation"):
        greeter_pid = greeter["pid"]
        initial_instance = greeter_instance(greeter_pid)
        machine.succeed("systemctl is-active halmasuit-session.socket")
        machine.succeed("test $(systemctl show -P ActiveState halmasuit-session.service) = inactive")
        machine.succeed("test $(systemctl show -P MainPID halmasuit-session.service) = 0")

    # ──────────────────────────────────────────────────────────────────
    # Suite 3: Wayland globals reachable via a real Wayland client
    # ──────────────────────────────────────────────────────────────────
    with subtest("wayland globals"):
        # Connect as halmasuit-greeter (uid 999): the Wayland socket is
        # now SO_PEERCRED-gated to the greeter uid (R1), so a
        # root probe is correctly rejected (threat-model row 4). The
        # 0660 chmod admits the greeter group at the FS layer; R1 is
        # the identity layer on top. Absolute wayland-info path —
        # runuser does not inherit root's PATH.
        info = machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "env XDG_RUNTIME_DIR=/run/halmasuit WAYLAND_DISPLAY=wayland-0 "
            "timeout 5 ${pkgs.wayland-utils}/bin/wayland-info 2>&1"
        )
        for required in ("wl_compositor", "xdg_wm_base", "wl_seat",
                         "wl_output", "wl_shm"):
            if required not in info:
                raise AssertionError(
                    f"{required} global not advertised; wayland-info:\n{info}"
                )

    # ──────────────────────────────────────────────────────────────────
    # Suite 4: Full greetd auth round-trip + session spawn
    # ──────────────────────────────────────────────────────────────────
    with subtest("full auth and session spawn"):
        # Stage alice's password in a file readable by the greeter
        # user; halmasuit-vm-client reads it via --password-file. We
        # avoid putting the password on the argv (which would land in
        # /proc/<pid>/cmdline).
        machine.succeed("printf 'testpassword' > /tmp/alice.pw")
        machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
        machine.succeed("chmod 600 /tmp/alice.pw")

        # Drive the full handshake AS THE GREETER USER. SO_PEERCRED on
        # the greetd socket only authorizes uid 999 (halmasuit-greeter),
        # which matches services.halmasuit.greeterUid = 999 above —
        # this is the production shape, not root-as-greeter.
        #
        # /run/current-system/sw/bin/true is NixOS's stable path to
        # coreutils' true — the broker's session-leader child execs it
        # as alice (fork-then-drop, Epic R7) and it exits 0. We don't
        # track that child; the test asserts halmasuit reached the
        # broker spawn path, which the event surface tells us.
        machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
            "--password-file /tmp/alice.pw "
            "--cmd /run/current-system/sw/bin/true "
            "--timeout 15"
        )

        # halmasuit emits SessionRequested right before it relays
        # StartSession to the broker (which forks the session leader).
        # Wait for it explicitly because the auth flow is asynchronous
        # from the daemon's perspective.
        machine.wait_until_succeeds(
            "journalctl -u halmasuit | grep -qF 'session_requested'",
            timeout=10,
        )
        events = captured_events()
        session = find(events, "session_requested")
        assert session is not None, (
            f"no session_requested event captured. Events tail: {events[-10:]}"
        )
        assert session.get("uid") == 1000, (
            f"session_requested.uid must be alice's 1000, got: {session}"
        )
        assert session.get("gid") == 1000, (
            f"session_requested.gid must be alice's 1000, got: {session}"
        )

        # Proof the privileged broker lifecycle fired end to end, on
        # the event surface (the old in-compositor `halmasuit-spawn
        # launched` log is gone with the setuid helper — R15). The
        # broker is socket-activated by the compositor's StartSession
        # relay, so its unit must have run — real pam_unix, no mock
        # (R12).
        #
        # `/run/current-system/sw/bin/true` exits 0 IMMEDIATELY and
        # NEVER connects a Wayland client / paints a frame. Under
        # Amendment A5 (the project's reason to exist) the VISIBLE
        # greeter→session swap is two-key-gated:
        # AND(`session_opened`, the session client's first non-empty
        # frame). A session that exits before painting satisfies key 1
        # but never key 2 → the swap MUST NOT fire and the greeter MUST
        # NOT be torn down. Tearing it down here (blanking the visible
        # greeter for a session that never shows) is the precise flash
        # this project deletes. So the A5-correct lifecycle for a
        # `true` session is: session_requested → session_opened →
        # session_ended{exited:0}, with NO greeter_terminated and NO
        # foreground_changed{to:session}, and the greeter still alive.
        #
        # (The actual two-key swap + revert WITH a painting session is
        # proven by tests/visual-revert.nix and visual-foreground.nix.)
        #
        # Bare-token grep: journald backslash-escapes the inner tracing
        # JSON, so `"event":"…"` substrings never match.
        machine.wait_until_succeeds(
            "journalctl -u halmasuit -o cat | grep -qF session_ended",
            timeout=15,
        )
        machine.wait_until_succeeds(
            "journalctl -u halmasuit-session.service | grep -q .",
            timeout=10,
        )
        events = captured_events()

        opened = find(events, "session_opened")
        assert opened is not None, (
            f"broker pam_open_session must surface as session_opened "
            f"(A5 key 1). Events tail: {[i for (_, i) in events[-10:]]}"
        )
        ended = find(events, "session_ended")
        assert ended is not None, (
            f"`true` session must end → session_ended. Events tail: "
            f"{[i for (_, i) in events[-10:]]}"
        )
        assert ended.get("outcome") == {"exited": {"code": 0}}, (
            f"`true` exits 0 cleanly; session_ended.outcome must be "
            f"exited/0 (crash-vs-clean preserved, A5.2): {ended}"
        )

        # A5 invariant: a session that never painted must NOT have
        # blanked/replaced the visible greeter. No swap, no kill.
        assert find(events, "greeter_terminated") is None, (
            "greeter_terminated emitted for a session that never "
            "painted — that is the flash A5 forbids: "
            f"{[i for (_, i) in events if i.get('event') == 'greeter_terminated']}"
        )
        fg_session = [
            inner
            for (_, inner) in events
            if inner.get("event") == "foreground_changed"
            and inner.get("to") == "session"
        ]
        assert not fg_session, (
            "foreground flipped to session WITHOUT the session ever "
            f"painting (A5 two-key violated — the flash): {fg_session}"
        )

        assert find(events, "session_client_first_frame") is None
        assert [e["pid"] for _, e in events if e["event"] == "greeter_spawned"] == [greeter_pid]
        assert greeter_instance(greeter_pid) == initial_instance
        machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {pid}")

    # The opposite ordering to halmasuit-session-handover. The leader
    # and broker have already finished when the greeter finally exits.
    with subtest("late greeter exit after a session that never painted"):
        machine.succeed(f"kill -USR1 {greeter_pid}")
        wait_for_cleanup(initial_instance)
        replacement = next_instance(2)
        assert replacement[0] != initial_instance[0], replacement
        events = captured_events()
        assert find(events, "greeter_died_pre_auth") is None
        assert [e["to"] for _, e in events if e["event"] == "foreground_changed"] == ["greeter"]
        machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {pid}")

    # ──────────────────────────────────────────────────────────────────
    # Suite 5: Clean shutdown
    # ──────────────────────────────────────────────────────────────────
    with subtest("clean shutdown via SIGTERM"):
        machine.succeed("systemctl stop halmasuit")
        machine.wait_until_succeeds(
            "journalctl -u halmasuit | grep -qF 'signal_term'",
            timeout=30,
        )
        events = captured_events()
        shutdown = find(events, "shutdown")
        assert shutdown is not None, f"no shutdown event: {events}"
        assert shutdown.get("reason") == "signal_term", (
            f"shutdown.reason must be signal_term: {shutdown}"
        )
        active_state = machine.succeed(
            "systemctl show -p ActiveState --value halmasuit.service"
        ).strip()
        assert active_state == "inactive", (
            f"halmasuit.service must be inactive (clean stop), got {active_state!r}"
        )

        wait_for_cleanup(replacement)

    # Exercise crash recovery only after the uninterrupted boot-to-stop checks.
    with subtest("renderer failure retires only its own greeter instance"):
        machine.succeed("systemctl start halmasuit.service")
        before_failure = next_instance(3)
        machine.succeed("systemctl kill --kill-whom=main --signal=SIGKILL halmasuit.service")
        wait_for_cleanup(before_failure)
        recovered = next_instance(4)
        assert recovered[0] != before_failure[0], (before_failure, recovered)

    with subtest("greeter exits successfully with a live descendant"):
        # The script exits 0 without touching its helper. The supervisor
        # must notice the child exit while the renderer still holds its end.
        renderer = machine.succeed("systemctl show -P MainPID halmasuit.service").strip()
        machine.succeed(f"kill -USR1 {recovered[2]}")
        wait_for_cleanup(recovered)
        machine.succeed("systemctl is-active halmasuit.service")
        machine.succeed(f"test $(systemctl show -P MainPID halmasuit.service) = {renderer}")
        machine.succeed("systemctl stop halmasuit.service")

    # Envelope guard: every halmasuit::event line carries the right
    # tracing target. Catches accidental loss of the `target:` attr.
    for envelope, _ in captured_events():
        assert envelope.get("target") == "halmasuit::event", (
            f"envelope must carry halmasuit::event target: {envelope}"
        )

    with subtest("pivot retires initrd scene and client authority"):
        pivot.start()
        pivot.wait_for_unit("multi-user.target")
        pivot.succeed("test -f /run/halmasuit-pivot-scene-ready")
        raw = pivot.succeed("journalctl -b -u halmasuit -o cat --no-pager")
        cleared = [json.loads(line)["fields"] for line in raw.splitlines()
                   if line.startswith("{")
                   and json.loads(line).get("fields", {}).get("message") == "PIVOT_SCENE_CLEARED"]
        assert len(cleared) == 1, f"pivot cleanup marker missing: {raw}"
        state = cleared[0]
        assert state["retired_toplevel"] is True, state
        assert state["retired_layers"] >= 1, state
        assert state["mapped_layers"] == 0, state
        assert state["keyboard_focused"] is False, state
        assert state["pointer_focused"] is False, state
        assert state["active_clients"] == 0, state
        pivot.succeed("systemctl is-active halmasuit.service")
        assert "rootfs_ready" in raw, raw

    print("halmasuit-vm: all suites PASSED")
  '';
}
