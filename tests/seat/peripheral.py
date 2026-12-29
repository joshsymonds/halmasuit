"""The non-VT peripheral seat experiment. Only fault injection selects a login."""


class Topology:
    seat = "seat-lab"

    def __init__(self, machine):
        self.machine = machine
        machine.wait_until_succeeds(
            "loginctl show-seat seat-lab -p CanTTY | grep -x CanTTY=no", timeout=10
        )

    def selected(self, sid):
        self.machine.wait_until_succeeds(
            f"test $(loginctl show-seat seat-lab -p ActiveSession --value) = {sid}",
            timeout=10,
        )

    def interfere(self, sid):
        self.machine.succeed(f"loginctl activate {sid}")
        self.selected(sid)
