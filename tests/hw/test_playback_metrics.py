"""Synthetic proc data and clock only. Run just lab-selftest test_playback_metrics."""

import io
import unittest
from unittest.mock import Mock, patch

import playback_metrics as metrics


class PlaybackMetricsTest(unittest.TestCase):
    @patch.object(metrics, "tgid", side_effect=AssertionError("unexpected proc read"))
    def test_opt_in_and_complete_distinct_roles_before_proc_reads(self, _tgid):
        args = [
            "observer",
            "play",
            "--card",
            "DAC",
            "--pipewire",
            "1",
            "--wireplumber",
            "2",
            "--player",
            "3",
        ]
        for extra in (
            [],
            ["--arm", "native"],
            ["--arm", "native", "--adapter", "3", "--output", "4"],
        ):
            with patch("sys.argv", args + extra), patch("sys.stderr", io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    metrics.main()
                self.assertEqual(error.exception.code, 2)

    def test_group_ticks_exclude_children_and_sum_both_threads_once(self):
        process = Mock()
        process.read_bytes.return_value = (
            b"7 (a ) name) S " + b"0 " * 10 + b"4 5 80 90 0 0 2 0 123"
        )
        self.assertEqual(metrics.stat(process), (123, 9))
        before = (123, 9, {("7", 123): (100, 4, 2), ("9", 124): (7, 2, 1)})
        after = (123, 12, {("7", 123): (130, 5, 4), ("9", 124): (57, 8, 9)})
        row = metrics.delta(before, after, 200, 100, True)
        self.assertEqual(row["process_cpu_ms"], 30)
        self.assertEqual(row["runtime_ns"], 80)
        self.assertEqual(row["core_percent"], 40)
        self.assertEqual(row["runqueue_ns"], 7)
        self.assertEqual(row["timeslices"], 10)
        self.assertIsNone(metrics.delta(before, after, 200, 100, False)["runqueue_ns"])

    def test_no_partial_totals_on_reuse_churn_or_reset(self):
        before = (3, 10, {("7", 3): (12, 2, 1)})
        for after in [
            (4, 10, before[2]),
            (3, 10, {}),
            (3, 9, before[2]),
            (3, 10, {("7", 4): (12, 2, 1)}),
            (3, 10, {("7", 3): (11, 2, 1)}),
        ]:
            with self.assertRaises(ValueError):
                metrics.delta(before, after, 200, 100, True)

    @patch.object(metrics, "tgid", return_value=12)
    def test_pcm_checks_opener_thread_group(self, tgid):
        path = Mock()
        path.read_text.side_effect = [FileNotFoundError(), "closed\n"] + [
            "state: RUNNING\nowner_pid   : 13\nhw_ptr      : 440\n"
        ] * 2
        self.assertEqual(metrics.pcm(path, 12), ("absent", None))
        self.assertEqual(metrics.pcm(path, 12), ("closed", None))
        self.assertEqual(metrics.pcm(path, 12), ("RUNNING", 440))
        tgid.assert_called_once_with(13)
        with self.assertRaises(ValueError):
            metrics.pcm(path, 13)

    def observe(self, samples):
        with patch.object(metrics, "time") as clock, patch("sys.stderr", io.StringIO()):
            clock.monotonic_ns.side_effect = range(0, 2_000_000_000, 100_000_000)
            return metrics.recovery(iter(samples).__next__, 1)

    def test_replug_bounds_allow_for_delayed_reads(self):
        samples = [
            ("RUNNING", 20),
            ("absent", None),
            ("closed", None),
            ("RUNNING", 1),
            ("RUNNING", 1),
            ("RUNNING", 2),
        ]
        result = self.observe(samples)
        self.assertEqual(result["edges_ns"]["present"], [100_000_000, 400_000_000])
        self.assertEqual(result["present_to_running_ns"], [0, 500_000_000])
        self.assertEqual(result["progress_ns"], 1_000_000_000)
        self.assertFalse(result["timeout"])

    def test_timeout_without_loss_or_pointer_progress(self):
        playing = ("RUNNING", 20)
        for second in (playing, ("absent", None)):
            result = self.observe([playing, second] + [playing] * 5)
            self.assertTrue(result["timeout"])
            self.assertNotIn("present_to_running_ns", result)
