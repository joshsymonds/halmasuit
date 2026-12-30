import json
import unittest

from turn_trace import summarize


def event(connector, desktop, message, **fields):
    return json.dumps({
        "target": "halmasuit::drm",
        "fields": dict(connector=connector, desktop_us=desktop, message=message, **fields),
    })


def flip(start, end, **fields):
    return event("DP-1", 100, "turn flip", gap_start_us=start, gap_end_us=end,
                 gap_us=end - start, **fields)


def finish(count, overflow=False):
    return event("DP-1", 100, "turn trace end", flips=count, overflow=overflow)


class TurnTraceTests(unittest.TestCase):
    def test_connectors_and_resumes_are_separate(self):
        first, other, resume = summarize([
            "noise", event("DP-1", 100, "desktop flip gap"),
            flip(70, 90), event("DP-2", 100, "turn trace end", flips=0, overflow=False),
            flip(90, 140, draw_us=22), flip(140, 150), finish(3),
            event("DP-1", 200, "turn trace end", flips=0, overflow=False),
        ])
        self.assertTrue(first["complete"])
        self.assertEqual(first["pre"]["p95_gap_us"], 20)
        self.assertEqual(first["post"]["p95_gap_us"], 50)
        self.assertEqual(first["post"]["worst_end_relative_us"], 40)
        self.assertEqual(first["post"]["worst"]["draw_us"], 22)
        self.assertEqual(first["post"]["stage_p95"], {"draw_us": 22})
        self.assertNotIn("draw_us", first["pre"]["worst"])
        self.assertEqual(other["connector"], "DP-2")
        self.assertEqual(other["post"]["flips"], 0)
        self.assertEqual(resume["desktop_us"], 200)

    def test_detects_missing_lines_discontinuity_and_overflow(self):
        for tail in ([], [finish(2)], [flip(106, 120), finish(2)], [finish(1, True)]):
            report, = summarize([flip(90, 105), *tail])
            self.assertFalse(report["complete"])

    def test_startup_excludes_idle_but_matches_other_head_draw_to_late_dispatch(self):
        report, sibling = summarize([
            flip(110, 140, prev_dispatch_us=15),
            flip(140, 700100), finish(2),
            event("DP-2", 100, "turn flip", gap_start_us=100, gap_end_us=128,
                  gap_us=28, scene_start_us=105, scene_us=2, draw_us=16),
            event("DP-2", 100, "turn trace end", flips=1, overflow=False),
        ])
        self.assertEqual(report["startup"]["max_gap_us"], 30)
        self.assertEqual(report["post"]["max_gap_us"], 699960)
        self.assertEqual(report["startup"]["dispatch_overlaps"], [
            {"connector": "DP-2", "start_relative_us": 7, "overlap_us": 13,
             "source": "draw_us"},
        ])
        self.assertNotIn("render_calls", sibling)

    def test_slow_calls_include_non_presented_work_and_require_complete_counts(self):
        call = event("DP-1", 100, "turn render", start_us=105, end_us=121,
                     cpu_us=5, voluntary=1, involuntary=0)
        for count, complete in [(1, True), (2, False)]:
            report, = summarize([
                flip(110, 140, prev_dispatch_us=15), call,
                event("DP-1", 100, "turn trace end", flips=1, renders=count, overflow=False),
            ])
            self.assertEqual(report["complete"], complete)
            self.assertEqual(report["render_calls"], [
                dict(start_relative_us=5, wall_us=16, cpu_us=5, voluntary=1, involuntary=0),
            ])
            self.assertEqual(report["startup"]["dispatch_overlaps"][0]["overlap_us"], 11)

    def test_service_stamps_use_same_boot_clock_and_ignore_missing_or_stale_starts(self):
        report, = summarize([flip(99, 101), finish(1)], """
Id=dms.service
ExecMainStartTimestampMonotonic=125
ActiveEnterTimestampMonotonic=0

ActiveEnterTimestampMonotonic=4000101
ExecMainStartTimestampMonotonic=70
Id=halmasuit-niri.service
""")
        self.assertEqual(report["services"], [
            dict(unit="halmasuit-niri.service", event="exec", relative_us=-30),
            dict(unit="dms.service", event="exec", relative_us=25),
        ])
