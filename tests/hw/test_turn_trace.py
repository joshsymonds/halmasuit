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
