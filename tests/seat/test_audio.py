"""Run with python3 -B -m unittest discover -s tests/seat."""

import math
import tempfile
import unittest
import wave

from audio import BLOCK, WINDOW, Audio
from usb import Headset


def stereo(left, right, frames=BLOCK):
    return [
        round(11000 * math.sin(math.tau * freq * i / 48000))
        for i in range(frames)
        for freq in (left, -right if right == 880 else right)
    ]


class PlaybackTests(unittest.TestCase):
    def test_each_owner_needs_two_new_windows(self):
        for user, hz in (("test", 440), ("alice", 880)):
            window = stereo(hz, hz, WINDOW)
            chunks = iter([window, window, window])
            audio = Audio(chunks.__next__, user)
            audio.audible(user)
            self.assertEqual(audio.frames, 3 * WINDOW)

    def test_wrong_channel_straddling_reads_before_good_audio(self):
        bad = stereo(440, 440, 50) + stereo(440, 880, BLOCK - 50)
        chunks = iter([bad[:100], bad[100:] + stereo(440, 440, WINDOW)])
        audio = Audio(chunks.__next__, "test")
        audio.observe()
        with self.assertRaisesRegex(AssertionError, "foreign tone"):
            audio.observe()

    def test_dropped_milliseconds_can_fail_spectrum_with_correct_identity(self):
        # Just one writer. Four 1 ms gaps, 7 ms apart, leak energy into
        # the other bin. Keep the spectral failure and label it precisely.
        signal = stereo(440, 440)
        for end in range(7, 29, 7):
            signal[(end - 1) * 96 : end * 96] = [0] * 96
        with self.assertRaisesRegex(AssertionError, "stereo identity matched test"):
            Audio(lambda: signal, "test").observe()

    def test_single_foreign_frame_between_windows(self):
        for owner, wanted, other in (("test", 440, 880), ("alice", 880, 440)):
            frame = stereo(wanted, wanted)
            frame[20:22] = stereo(other, other, 11)[-2:]
            with self.assertRaisesRegex(AssertionError, "stereo identity"):
                Audio(iter([frame]).__next__, owner).observe()

    def test_trailing_audio_at_withdrawal(self):
        audio = Audio(lambda: stereo(440, 440, BLOCK // 4), "alice")
        with self.assertRaisesRegex(AssertionError, "foreign tone"):
            audio.allow(None)

    def test_parked_interval_includes_wait_before_return(self):
        chunks = iter([[], [0, 0], [0, 1]])
        audio = Audio(chunks.__next__)
        audio.observe()
        audio.observe()
        with self.assertRaisesRegex(AssertionError, "nonzero while parked"):
            audio.allow("test")

    def test_silent_tail_counts_only_complete_frames_of_the_outgoing_route(self):
        chunks = iter([[8, 8, 0, 0], [0, 0, 1, 0, 0, 0, 0, 0], [], []])
        audio = Audio(chunks.__next__, "test")
        audio.observe()
        audio.allow(None)
        assert audio.trailing_silence == 2
        audio.allow("alice")
        assert audio.trailing_silence == 0

    def test_cannot_change_owners_without_cutoff(self):
        audio = Audio(list, "alice")
        with self.assertRaisesRegex(AssertionError, "missing cutoff"):
            audio.allow("test")


class RecorderTests(unittest.TestCase):
    def test_partial_frame_survives_reads_and_truncation_fails(self):
        with tempfile.NamedTemporaryFile() as stream:
            with wave.open(stream, "wb") as wav:
                wav.setparams((2, 2, 48000, 0, "NONE", ""))
                wav.writeframes(b"\x01\x00\x02\x00")
            recorder = Headset(None, path=stream.name)
            stream.write(b"\x03")
            stream.flush()
            self.assertEqual(list(recorder.read()), [1, 2])
            self.assertEqual(list(recorder.read()), [])
            stream.write(b"\x00\x04\x00")
            stream.flush()
            self.assertEqual(list(recorder.read()), [3, 4])
            stream.truncate(44)
            with self.assertRaises(AssertionError):
                recorder.read()

    def test_reopen_preserves_unread_tail_and_checks_new_header(self):
        with tempfile.TemporaryDirectory() as directory:
            path = directory + "/seat.wav"
            for suffix, rate in (("", 48000), (".1", 48000), (".2", 44100)):
                with wave.open(path + suffix, "wb") as wav:
                    wav.setparams((2, 2, rate, 0, "NONE", ""))
                    wav.writeframes(bytes([1 if not suffix else 2, 0, 3, 0]))
                if not suffix:
                    recorder = Headset(None, path)
                elif suffix == ".1":
                    self.assertEqual(list(recorder.read()), [1, 3, 2, 3])
                    self.assertEqual(list(recorder.read()), [])
                else:
                    with self.assertRaises(AssertionError):
                        recorder.read()
