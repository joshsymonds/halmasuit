import os
import socket
import tempfile
import unittest
from unittest.mock import Mock

from adapter import Devices


class AdapterTest(unittest.TestCase):
    def setUp(self):
        reader, self.writer = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.addCleanup(reader.close)
        self.addCleanup(self.writer.close)
        self.feed = Devices(reader)
        self.output = Mock(spec=["close"])

    def send(self, record):
        self.writer.send(record)
        return self.feed.sync(self.output)

    def test_generation_replacement_and_monitor_loss_close(self):
        initial = b"1 4 2 88 70 100"
        target = self.send(initial)
        self.output.reset_mock()
        self.assertEqual(self.send(initial), target)
        self.output.close.assert_not_called()
        self.writer.send(b"-")
        self.assertNotEqual(self.send(b"2" + initial[1:]), target)
        self.output.close.assert_called_once()
        self.writer.close()
        self.assertIsNone(self.feed.sync(self.output))
        self.assertEqual(self.output.close.call_count, 2)

    def test_no_open_or_route_required_for_discovery(self):
        self.writer.send(b"1 9 2 88 70 100")
        self.assertEqual(self.feed.sync(None).hardware, b"hw:9,2")
        self.writer.send(b"-")
        self.assertIsNone(self.feed.sync(None))

    def test_timeout_and_invalid_record_cannot_retain_pcm(self):
        packet = b"1 4 2 88 70 100"
        self.send(packet)
        self.output.reset_mock()
        self.feed.deadline = 0
        self.assertIsNone(self.feed.sync(self.output))
        self.output.close.assert_called_once()
        self.send(packet)
        self.output.reset_mock()
        self.assertIsNone(self.send(packet + b" " * 128))
        self.output.close.assert_called_once()

    def test_check_actual_descriptor_after_open(self):
        with (
            tempfile.NamedTemporaryFile() as expected,
            tempfile.NamedTemporaryFile() as recycled,
        ):
            info = os.fstat(expected.fileno())
            target = self.send(
                f"1 9 2 {info.st_dev} {info.st_ino} {info.st_rdev}".encode()
            )
            self.assertEqual(target.hardware, b"hw:9,2")
            alsa = Mock()
            alsa.snd_pcm_poll_descriptors_count.return_value = 1

            def descriptors(handle, poll, count):
                poll._obj.fd = handle.fileno()
                return count

            alsa.snd_pcm_poll_descriptors.side_effect = descriptors
            self.assertTrue(target.matches(alsa, expected))
            self.assertFalse(target.matches(alsa, recycled))
