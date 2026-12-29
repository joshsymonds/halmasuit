"""Negative controls for the Arch journal checks. No guest or credentials."""

import unittest

from login import verify


def frame(number):
    return {
        "event": "frame_rendered",
        "frame_id": number,
        "degenerate": False,
        "pixel_count": 10,
        "clear_pixel_count": 0,
    }


class LoginEvents(unittest.TestCase):
    def setUp(self):
        self.events = [
            {"event": "phase_entered", "phase": "scanout_active"},
            {"event": "client_first_frame", "role": "wallpaper"},
            {"event": "foreground_changed", "to": "greeter"},
            frame(0),
            {"event": "session_opened"},
            {"event": "session_client_first_frame"},
            {"event": "foreground_changed", "to": "session"},
            frame(1),
        ]

    def test_audit(self):
        verify(self.events, "audit")
        with self.assertRaises(AssertionError):
            verify(self.events, "production")

    def test_flash(self):
        self.events[3]["clear_pixel_count"] = 1
        with self.assertRaisesRegex(AssertionError, "no-flash invariant"):
            verify(self.events, "audit")

    def test_missing_frames(self):
        with self.assertRaises(AssertionError):
            verify(self.events[:-1], "audit")
        self.events[-1] = frame(2)
        with self.assertRaisesRegex(AssertionError, "frame IDs"):
            verify(self.events, "audit")

    def test_premature_swap(self):
        for key in ("session_opened", "session_client_first_frame"):
            events = sorted(self.events, key=lambda event: event["event"] == key)
            with self.assertRaisesRegex(AssertionError, key):
                verify(events, "audit")

    def test_early_guard(self):
        events = [e for e in self.events if e["event"] != "frame_rendered"]
        verify(events, "guarded")
        early = [
            {"event": "phase_entered", "phase": "initramfs_init"},
            events[0],
            {"event": "phase_entered", "phase": "rootfs_ready"},
            *events[1:],
        ]
        verify(early, "early")
        with self.assertRaises(AssertionError):
            verify(early, "guarded")
        # A new renderer after switch_root can make a perfectly good login.
        with self.assertRaises(AssertionError):
            verify([early[0], *events], "early")
        with self.assertRaises(AssertionError):
            verify([early[0], early[2], *events], "early")


if __name__ == "__main__":
    unittest.main()
