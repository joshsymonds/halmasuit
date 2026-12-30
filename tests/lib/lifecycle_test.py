"""Offline event-order regressions. Run with python3 -B tests/lib/lifecycle_test.py."""

import unittest

from lifecycle import FOREGROUND, LOGIN_FLASH, PIDFD, REVERT, assert_cold, assert_revert, assert_swap


PID = 42
COLD = [
    dict(event="started", pid=PID),
    dict(event="greeter_spawned", pid=51),
    dict(event="foreground_changed", to="greeter"),
]
REQUEST = dict(event="session_requested")
OPEN = dict(event="session_opened")
FRAME = dict(event="session_client_first_frame")
ARM = dict(event="session_leader_pidfd_armed")
SWAP = [
    dict(event="greeter_terminated", pid=51),
    dict(event="foreground_changed", to="session"),
]
LIVE = COLD + [REQUEST, OPEN, ARM, FRAME] + SWAP
EXIT = dict(event="session_leader_exited_via_pidfd")
END = dict(event="session_ended")
RETURN = dict(event="foreground_changed", to="greeter")


def rendered(number):
    return dict(event="frame_rendered", frame_id=number)


class Lifecycle(unittest.TestCase):
    def test_login_flash_requires_the_whole_transition(self):
        top = dict(event="client_first_frame", role="top")
        cold = COLD + [dict(event="client_first_frame", role="wallpaper"), top, rendered(0)]
        for keys in ([OPEN, FRAME], [FRAME, OPEN]):
            live = cold + [REQUEST, *keys] + SWAP + [rendered(1)]
            assert_swap(LOGIN_FLASH, cold, live, PID, PID)
        for before, after in (
            (cold[:-2] + [rendered(0), top], [REQUEST, OPEN, FRAME] + SWAP + [rendered(1)]),
            (cold[:-1], [REQUEST, OPEN, FRAME] + SWAP + [rendered(0)]),
            (cold, [REQUEST, OPEN, FRAME, rendered(1)] + SWAP),
            (cold, [REQUEST, OPEN] + SWAP + [FRAME, rendered(1)]),
            (cold, [REQUEST, FRAME] + SWAP + [OPEN, rendered(1)]),
            (cold, [REQUEST, OPEN, FRAME] + SWAP + [rendered(2)]),
            (cold, [REQUEST, OPEN, FRAME] + SWAP + [rendered(0)]),
        ):
            with self.subTest(after=after), self.assertRaises(AssertionError):
                assert_swap(LOGIN_FLASH, before, before + after, PID, PID)
        with self.assertRaises(AssertionError):
            assert_swap(LOGIN_FLASH, cold, live, PID, PID + 1)

    def test_both_key_orders_and_exit_races(self):
        assert_cold(COLD, PID)
        for live in (LIVE, COLD + [REQUEST, FRAME, OPEN] + SWAP + [ARM]):
            for name in (FOREGROUND, REVERT, PIDFD):
                assert_swap(name, COLD, live, PID, PID)
            for signals in ([EXIT, RETURN, END], [END, RETURN, EXIT], [RETURN, EXIT, END]):
                for name in (REVERT, PIDFD):
                    assert_revert(name, live, live + signals, PID, PID)

    def test_no_previous_episode_or_lost_journal(self):
        for cold in (COLD + [OPEN], COLD + [EXIT], COLD + [COLD[1]], COLD + COLD):
            with self.assertRaises(AssertionError):
                assert_cold(cold, PID)
        with self.assertRaises(AssertionError):
            assert_swap(REVERT, COLD, LIVE[1:], PID, PID)
        with self.assertRaises(AssertionError):
            assert_revert(PIDFD, LIVE, LIVE[1:] + [EXIT, RETURN], PID, PID)

    def test_missing_swap_evidence(self):
        for name, required in ((REVERT, [REQUEST, OPEN, FRAME]), (PIDFD, [OPEN, ARM])):
            for missing in [*required, *SWAP]:
                with self.assertRaises(AssertionError):
                    assert_swap(name, COLD, [e for e in LIVE if e != missing], PID, PID)

    def test_wrong_order(self):
        for live in (
            COLD + [REQUEST, OPEN] + SWAP + [FRAME],
            COLD + [REQUEST, FRAME] + SWAP + [OPEN],
            COLD + [OPEN, REQUEST, FRAME] + SWAP,
        ):
            with self.assertRaises(AssertionError):
                assert_swap(REVERT, COLD, live, PID, PID)
        with self.assertRaises(AssertionError):
            assert_swap(PIDFD, COLD, COLD + [REQUEST, ARM, OPEN, FRAME] + SWAP, PID, PID)

    def test_exit_signals_are_independent_and_must_be_fresh(self):
        for name, signal, other in ((REVERT, END, EXIT), (PIDFD, EXIT, END)):
            with self.assertRaises(AssertionError):
                assert_swap(name, COLD, LIVE + [signal], PID, PID)
            stale = LIVE + [signal]
            with self.assertRaises(AssertionError):
                assert_revert(name, stale, stale + [other, RETURN], PID, PID)
            for signals in ([other, RETURN], [signal], [signal, RETURN, other, RETURN]):
                with self.assertRaises(AssertionError):
                    assert_revert(name, LIVE, LIVE + signals, PID, PID)

    def test_pid_continuity_at_each_boundary(self):
        with self.assertRaises(AssertionError):
            assert_cold(COLD, PID + 1)
        for name in (FOREGROUND, REVERT, PIDFD):
            with self.assertRaises(AssertionError):
                assert_swap(name, COLD, LIVE, PID, PID + 1)
        for name in (REVERT, PIDFD):
            with self.assertRaises(AssertionError):
                assert_revert(name, LIVE, LIVE + [EXIT, RETURN, END], PID, PID + 1)


if __name__ == "__main__":
    unittest.main()
