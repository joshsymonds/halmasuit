"""Seatless nested sessions. The physical seat stays with Halmasuit."""


class Topology:
    seat = ""

    def __init__(self, machine):
        self.machine = machine
        machine.wait_until_succeeds(
            "loginctl show-seat seat0 -p CanTTY | grep -x CanTTY=yes", timeout=10
        )
        machine.fail("loginctl show-seat seat-lab")

    def selected(self, sid):
        # Both sessions are active. Neither is the physical seat's active UID.
        info = self.machine.succeed(
            f"loginctl show-session {sid} -p Seat -p Active -p State"
        )
        assert set(info.splitlines()) == {"Seat=", "Active=yes", "State=active"}, info
        assert not self.machine.succeed(
            "loginctl show-seat seat0 -p ActiveSession --value"
        ).strip()

    def interfere(self, sid):
        self.machine.fail(f"loginctl activate {sid}")
        self.selected(sid)
