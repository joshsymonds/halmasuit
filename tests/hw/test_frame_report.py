import unittest
from frame_report import analyze, compare, document


def sample(frame, seq, delay=6, flags=7, refresh=10_000_000):
    start = frame * 10_000_000
    stamp = start + delay * 1_000_000
    return dict(frame=frame, submit_ns=start, presented_ns=stamp, received_ns=stamp + 1,
                sequence=seq, output="DP-3", result="presented", refresh_ns=refresh, flags=flags)


def run(rows, **meta):
    return analyze(rows, dict(output="DP-3", mode_millihz=100000, frames=len(rows),
                              size=[2560, 1440], **meta))


class Frames(unittest.TestCase):
    def test_one_to_one_is_independent_of_latency(self):
        fast = run([sample(i, i) for i in range(1, 5)])
        slow = run([sample(i, i, 16) for i in range(1, 5)])
        self.assertTrue(slow["consecutive"])
        self.assertEqual(slow["within"], 0)
        self.assertEqual(compare(fast, slow)["p99_ms"], 10)
        self.assertEqual(fast["within"], 4)

    def test_missing_sequence_or_hw_time_is_inconclusive(self):
        for rows in ([sample(1, 0), sample(2, 0)], [sample(1, 1, flags=5), sample(2, 2)]):
            self.assertIsNone(run(rows)["consecutive"])

    def test_discard_and_skipped_refresh_are_counted_separately(self):
        rows = [sample(1, 5), dict(frame=2, result="discarded", submit_ns=20000000), sample(3, 7)]
        result = run(rows)
        self.assertEqual((result["skipped"], result["discarded"]), (1, 1))
        self.assertFalse(result["consecutive"])
        self.assertFalse(run([sample(1, 5), sample(2, 7)])["consecutive"])

    def test_unknown_refresh_and_virtual_output_never_certify_hardware(self):
        variable = run([sample(1, 2, refresh=0), sample(2, 3, refresh=0)])
        self.assertEqual(variable["variable"], 2)
        self.assertIsNone(run([sample(1, 1), sample(2, 2)], vm=True)["consecutive"])
        with self.assertRaises(ValueError):
            compare(variable, run([sample(1, 1), sample(2, 2)]))

    def test_fixed_startup_window_is_visible_but_separate(self):
        rows = [dict(frame=1, result="discarded", submit_ns=10_000_000),
                sample(2, 2, flags=0), sample(3, 4, refresh=0), sample(4, 5, refresh=0)]
        settled = analyze(rows, dict(output="DP-3", mode_millihz=100000, frames=2,
                                     warmup=2, size=[2560, 1440]))
        self.assertTrue(settled["consecutive"])
        self.assertEqual(settled["variable"], 2)
        self.assertEqual(settled["startup"], [None, 6.0])
        html = document({"hosted": settled})
        self.assertIn("1 discarded during startup", html)
        self.assertIn("Frame 4 · 6.000 ms", html)
        with self.assertRaises(ValueError):
            compare(settled, {**settled, "warmup": 0})

    def test_mixed_refresh_cannot_establish_a_steady_comparison(self):
        mixed = run([sample(1, 1), sample(2, 2, refresh=0)])
        with self.assertRaises(ValueError):
            compare(mixed, mixed)

    def test_bad_traces_and_mismatched_runs(self):
        for rows in ([sample(2, 4), sample(3, 5)], [sample(1, 1), sample(2, 2, -1)],
                     [sample(1, 1), sample(2, 2, refresh=33333333)]):
            with self.assertRaises(ValueError):
                run(rows)
        result = run([sample(1, 1), sample(2, 2)])
        self.assertIsNone(run([sample(1, 8), sample(2, 7)])["consecutive"])
        for key, value in (("size", [640, 480]), ("output", "DP-2"), ("frames", 500)):
            with self.assertRaises(ValueError):
                compare(result, {**result, key: value})
        rendered = document({"hosted": dict(result, output="<script>")})
        self.assertIn("&lt;script&gt;", rendered)
        self.assertNotIn("<script>", rendered)
