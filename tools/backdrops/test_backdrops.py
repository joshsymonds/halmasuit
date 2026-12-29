"""Check timing and workload bookkeeping without an EGL device."""

import itertools
import json
import unittest
from pathlib import Path

import gallery
import measure


class GalleryTests(unittest.TestCase):
    def test_clock(self):
        times = list(map(gallery.frame_ms, range(gallery.FRAMES)))
        self.assertEqual(len(times), 750)
        self.assertEqual(times[-1], 12483)
        self.assertEqual({b - a for a, b in itertools.pairwise(times)}, {16, 17})
        for ms in (0, 1000, 2000, 4000, 7000, 8500, 10500):
            self.assertEqual(times[ms * 60 // 1000], ms)
        for _, ms in gallery.GALLERY.values():
            self.assertEqual(times[ms * 60 // 1000], ms)


class ProfileTests(unittest.TestCase):
    def test_settled_desktop(self):
        bindings = {
            "light": {
                "kind": "event_track",
                "initial": 0,
                "targets": {measure.DESKTOP: {"value": 0.75, "duration_ms": 1500}},
            },
            "fade": {
                "kind": "event_track",
                "targets": {"halmasuit.visual.shutdown": {"value": 1}},
            },
            "clock": {"kind": "auto_time"},
        }
        manifest = {"type": "shader", "source": "main.glsl", "uniforms": bindings}
        config = measure.desktop_config(json.dumps(manifest), Path("main.glsl"))
        bindings["light"]["initial"] = 0.75
        self.assertEqual(config["uniforms"], bindings)
        bindings["cue"] = {"kind": "event_time", "event": measure.DESKTOP}
        with self.assertRaises(ValueError):
            measure.desktop_config(json.dumps(manifest), Path("main.glsl"))

    def test_full_hardware_pairs_only(self):
        report = {
            "device": {"mesa_software": False, "timer_bits": 64},
            "heads": 2,
            "head_size": [2560, 1440],
            "scene_hz": 120,
            "pairs": 120,
            "warmup_pairs": 4,
            "samples": [
                {
                    "case": "desktop",
                    "round": i,
                    "submissions": 240,
                    "disjoint": False,
                    "gl_elapsed_ns": i * 120_000_000,
                }
                for i in range(1, 4)
            ],
        }
        self.assertEqual(measure.gpu_times(report), [1.0, 2.0, 3.0])
        for field, value in (
            ("disjoint", True),
            ("gl_elapsed_ns", None),
            ("submissions", 239),
        ):
            sample = report["samples"][1]
            original = sample[field]
            sample[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                measure.gpu_times(report)
            sample[field] = original
        report["device"]["mesa_software"] = True
        with self.assertRaises(ValueError):
            measure.gpu_times(report)
