"""Synthetic phone video signals for camera.py. No codecs or hardware needed."""

import contextlib
import io
import json
import unittest
from unittest.mock import patch

import camera


def event(visible, time):
    return {
        "kind": "handoff",
        "detail": "camera sync",
        "mono_us": time,
        "fields": {"visible": visible, "connector": "DP-3"},
    }


class CameraTest(unittest.TestCase):
    def test_timeline_uses_visible_edge_on_boot_clock(self):
        start = event(True, 1_200_000)
        stop = event(False, 1_800_000)
        self.assertEqual(camera.boot_sync([stop, start]), (1.2, "DP-3", 0.6))
        for events in ([stop], [start], [start, start], [event("false", 0), stop]):
            with self.assertRaises(ValueError):
                camera.boot_sync(events)

    def test_single_complete_white_pulse(self):
        pulse = [20] * 30 + [230] * 18 + [30] * 12
        self.assertEqual(camera.video_sync(pulse, 30), 1)
        delayed = [20] * 30 + [230] * 25 + [30] * 12
        self.assertEqual(camera.video_sync(delayed, 30, duration=0.817), 1)
        for bad in (
            pulse * 2, pulse[30:], pulse[:-12], [10] * 60,
            [10] + [90] * 18 + [10], [10] + [255] * 4 + [10], [149] + [151] * 18 + [149],
        ):
            with self.assertRaises(ValueError):
                camera.video_sync(bad, 30)

    def test_capture_rate_and_manual_sync(self):
        slow = [10] * 120 + [240] * 144 + [10] * 24
        self.assertEqual(camera.video_sync(slow, 240), 0.5)
        with self.assertRaises(ValueError):
            camera.video_sync(slow, 30)
        missing = [10] * 120
        self.assertEqual(camera.video_sync(missing, 60, frame=30), 0.5)
        self.assertEqual(camera.video_sync(missing, 60, seconds=0.51), 0.51)
        with self.assertRaises(ValueError):
            camera.video_sync(missing, 60, frame=len(missing))

    def test_dark_runs_keep_small_bright_features_and_dim_shader(self):
        # Mean and brightest tile after downsampling. A logo or OSD barely
        # changes the mean. Even a flat dim shader raises the background.
        logo, black, osd, shader = (6, 180), (5, 9), (6, 65), (18, 20)
        samples = [logo] * 10 + [black] * 2 + [osd, black, shader, logo, black]
        mean, peak = zip(*samples)
        self.assertEqual(list(camera.dark_runs(mean, peak, 15)), [(10, 12), (13, 14), (16, 17)])

    def test_peak_threshold_tracks_pre_marker_light(self):
        # A faint OSD still stands out against a low-exposure boot logo.
        mean = [4] * 5
        peak = [32, 16, 6, 32, 255]
        self.assertEqual(list(camera.dark_runs(mean, peak, 4)), [(2, 3)])

    def test_crop_order_and_bounds(self):
        self.assertEqual(camera.crop("11:20:50:100", 100, 200), "crop=50:100:11:20:exact=1")
        for roi in ("0:0:110:50", "0:0:0:1", "-1:0:10:1", "1:2:3"):
            with self.assertRaises(ValueError):
                camera.crop(roi, 100, 200)

    def test_secondary_panel_report_uses_primary_sync(self):
        timeline = json.dumps({"events": [event(True, 1_200_000), event(False, 1_800_000)]})
        pulse = [10] * 30 + [240] * 18 + [10] * 12
        peak = [190] * 15 + [8] * 3 + [190] * 42
        args = ["timeline.json", __file__, "--marker-roi", "1:2:3:4", "--monitor-roi", "50:0:50:30", "--fps", "30"]
        out = io.StringIO()
        with (
            patch.object(camera.Path, "read_text", return_value=timeline),
            patch.object(camera, "measure", return_value=(30, pulse, [5] * 60, peak)) as measure,
            contextlib.redirect_stdout(out),
        ):
            self.assertEqual(camera.main(args), 0)
        self.assertEqual(measure.call_args.args[1:], ("1:2:3:4", "50:0:50:30", 30))
        self.assertIn("dark +0.700..+0.800s (100.0 ms)", out.getvalue())
        self.assertIn("cannot diagnose signal loss", out.getvalue())


if __name__ == "__main__":
    unittest.main()
