import json
import unittest

from scanout import check, probe_bounds, summarize


def window(connector="DP-1", start=1, **values):
    fields = dict(message="flip cadence", connector=connector, start_us=start,
                  flip_us=start + 1_000_000, intervals=60, direct_primary=60,
                  gpu_composed=0, cpu_copy=0, unattributed=0, gpu_scene=0,
                  gpu_buffer=0, gpu_format=0, gpu_rejected=0, gpu_other=0)
    fields.update(values)
    return json.dumps({"target": "halmasuit::drm", "fields": fields})


class ScanoutTests(unittest.TestCase):
    def test_separate_outputs_and_check_only_requested_path(self):
        reports = summarize([
            "noise", window(), window("DP-2", direct_primary=0, cpu_copy=60),
            window(start=1_000_001, direct_primary=56, gpu_composed=4, gpu_format=4),
        ])
        self.assertEqual(reports["DP-1"]["direct_primary"], 116)
        self.assertEqual(reports["DP-1"]["gpu_format"], 4)
        self.assertEqual(reports["DP-2"]["cpu_copy"], 60)
        check(reports, "DP-1", "direct", 2)
        check(reports, "DP-2", "copy", 1)
        for connector, path, minimum in [
            ("DP-2", "direct", 1), ("DP-1", "gpu", 1),
            ("DP-3", "direct", 1), ("DP-1", "direct", 3),
        ]:
            with self.assertRaises(ValueError):
                check(reports, connector, path, minimum)

    def test_gpu_fallback_and_missing_attribution(self):
        report = summarize([window(direct_primary=0, gpu_composed=60, gpu_scene=60)])
        check(report, "DP-1", "gpu", 1)
        for changes in [dict(direct_primary=59, unattributed=1),
                        dict(direct_primary=0, gpu_composed=60, gpu_rejected=60)]:
            with self.assertRaises(ValueError):
                check(summarize([window(**changes)]), "DP-1", "direct", 1)

    def test_only_whole_steady_probe_windows_and_no_inner_zero_copy(self):
        meta = dict(output="DP-1", mode_millihz=60000, frames=2, warmup=1)
        samples = [dict(frame=i, result="presented", output="DP-1", flags=7,
                        submit_ns=t-100, presented_ns=t, received_ns=t+100,
                        sequence=i, refresh_ns=16666666)
                   for i, t in enumerate([1000, 1_000_001_000, 2_000_001_000], 1)]
        bounds = probe_bounds(samples, meta)
        reports = summarize([window(), window(start=1_000_001), window(start=2_000_001)], bounds)
        self.assertEqual(reports["DP-1"]["windows"], 1)
        self.assertEqual(reports["DP-1"]["start_us"], 1_000_001)
        samples[1]["flags"] |= 8
        with self.assertRaises(ValueError):
            probe_bounds(samples, meta)

    def test_no_inference_from_sync_or_inconsistent_windows(self):
        for lines in [
            [], [window(), window()], [window(), window(start=2_000_001)],
            [window(intervals=61)], [window(gpu_other=1)], [window(cpu_copy=-1)],
            [window(direct_primary=True)], [window().replace("direct_primary", "sync")],
        ]:
            with self.assertRaises(ValueError):
                summarize(lines)
