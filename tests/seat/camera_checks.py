"""Use the seatless VM's existing real logins and lock transitions."""


class Camera:
    def __init__(self, machine, helper):
        self.machine = machine
        self.helper = helper
        self.owners = {}
        machine.wait_for_unit("camera-source.service")
        machine.succeed("test -c /dev/video0")
        self.denied()

    def denied(self):
        for user in ("test", "alice", "seat-output"):
            self.machine.succeed(
                f"setpriv --reuid={user} --regid={user} --init-groups "
                f"{self.helper} denied"
            )

    def wait(self, command):
        try:
            self.machine.wait_until_succeeds(command, timeout=10)
        except AssertionError:
            print(
                self.machine.succeed(
                    "ls -l /dev/video0 /run/seat-camera/; "
                    "journalctl -b -u seat-camera -u camera-source -u halmasuit -o cat | tail -80"
                )
            )
            raise

    def no_reader(self):
        self.machine.succeed(
            "pid=$(systemctl show -P MainPID seat-camera); test $pid -gt 1 && "
            'test -z "$(find /proc/$pid/fd -lname /dev/video0)"'
        )

    def start(self, user, tag):
        self.denied()
        log = f"/home/{user}/camera.log"
        self.wait(f"test -S /run/seat-camera/frames && tail -1 {log} | grep -x request")
        self.no_reader()
        self.machine.succeed(
            f"systemd-run --unit=approve-{tag} --property=StandardOutput=file:/run/{tag}.approved "
            f"{self.helper} $(id -u {user})"
        )
        self.wait(f"tail -3 {log} | grep -Ec '^[0-9]+$' | grep -x 3")
        first = self.machine.succeed(f"cat /run/{tag}.approved")
        self.owners[tag] = int(first)
        self.machine.succeed(
            "pid=$(systemctl show -P MainPID seat-camera); "
            'test -n "$(find /proc/$pid/fd -lname /dev/video0)"'
        )
        print("Camera frames after consent", tag, first)

    def closed(self):
        self.machine.succeed("test ! -S /run/seat-camera/frames")
        self.no_reader()

    def check(self, user, tag, before=None):
        log = f"/home/{user}/camera.log"
        self.wait(f"tail -1 {log} | grep -x closed")
        lines = self.machine.succeed(f"cat {log}").splitlines()
        start = len(lines) - lines[::-1].index("request")
        stamps = list(map(int, lines[start:-1]))
        assert len(stamps) >= 3 and stamps == sorted(set(stamps)), lines
        assert stamps[0] >= self.owners[tag], lines
        if before:
            assert stamps[-1] < self.owners[before], lines
        print("Camera cutoff", tag, len(stamps), stamps[0], stamps[-1])
