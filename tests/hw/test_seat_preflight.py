"""Attended preflight against fake sysfs and procfs, without any device nodes."""

import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import seat_preflight


CAMERA = "/dev/v4l/by-id/usb-Example-video-index0"
CONTROL = "/dev/snd/by-path/pci-0000:00:1f.3"
LINKS = ["--link", f"{CAMERA}=../../video7", "--link", f"{CONTROL}=../controlC12"]
PORT = "pci0000:00/0000:00:1f.3"


class PreflightTest(unittest.TestCase):
    def setUp(self):
        tree = tempfile.TemporaryDirectory()
        self.addCleanup(tree.cleanup)
        self.root = Path(tree.name)
        port = self.root / "sys/devices" / PORT
        port.mkdir(parents=True)
        camera = self.root / "sys/class/video4linux/video7"
        card = self.root / "sys/class/sound/card12"
        for node in (camera, card):
            node.mkdir(parents=True)
            (node / "device").symlink_to(port)
        (camera / "name").write_text("Example\n")
        (camera / "index").write_text("0\n")
        (card / "id").write_text("PCH\n")
        self.write("proc/asound/pcm", "12-00: Speaker : playback 1\n12-03: Mic : playback 1 : capture 2\n")
        self.write("proc/asound/card12/pcm3c/sub0/status", "closed\n")
        self.other = self.write("proc/asound/card12/pcm3c/sub1/status", "closed\n")

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data)
        return path

    def check(self, *args, expected=0):
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            code = seat_preflight.main(list(args), root=self.root)
        self.assertEqual(code, expected, output.getvalue())
        return output.getvalue()

    def test_discovery_pairs_control_with_capture_only(self):
        result = self.check(*LINKS)
        self.assertIn(CAMERA, result)
        self.assertIn(f"{CONTROL}:3", result)
        self.assertNotIn(f"{CONTROL}:0", result)
        self.assertIn("/dev/snd/pcmC12D3c", result)
        self.assertIn("0000:00:1f.3", result)
        self.assertIn("unknown", result)

    def test_discover_aliases_without_opening_targets(self):
        for pair in LINKS[1::2]:
            name, target = pair.split("=")
            alias = self.root / name.lstrip("/")
            alias.parent.mkdir(parents=True, exist_ok=True)
            alias.symlink_to(target)
        self.check("--camera", CAMERA, "--microphone", f"{CONTROL}:3")
        self.check("--link", f"{CAMERA}=/dev/video8", expected=1)

    def test_no_fallback_for_missing_link_or_wrong_capture_index(self):
        self.check("--camera", CAMERA, expected=1)
        for index in ("0", "03", "4"):
            self.check(*LINKS, "--microphone", f"{CONTROL}:{index}", expected=1)
        self.check("--microphone", "/dev/snd/pcmC12D3c")

    def test_camera_port_survives_renumbering_but_detects_index_change(self):
        args = ["--camera", CAMERA, "--camera-port", f"{PORT}/video-index0"]
        self.check(*LINKS, *args)
        video = self.root / "sys/class/video4linux"
        (video / "video7").rename(video / "video2")
        self.check(*LINKS, *args, expected=1)
        new = ["--link", f"{CAMERA}=/dev/video2", *args]
        self.check(*new)
        (video / "video2/index").write_text("1\n")
        self.check(*new, expected=1)

    def test_configured_path_cannot_silently_change_ports(self):
        args = [*LINKS, "--microphone", f"{CONTROL}:3", "--microphone-port"]
        self.check(*args, f"{PORT}/pcm3c")
        self.check(*args, "another/pcm3c", expected=1)

    def test_reject_ambiguous_or_cross_class_mapping(self):
        self.check(*LINKS, "--link", f"{CAMERA}=/dev/video8", expected=1)
        for target in ("/dev/snd/controlC12", "/dev/video7/../video8"):
            self.check("--link", f"{CAMERA}={target}", expected=1)
        self.check("--link", f"{CONTROL}=/dev/video7", expected=1)

    def test_both_requested_devices_must_match(self):
        args = [*LINKS, "--camera", CAMERA, "--microphone"]
        self.check(*args, f"{CONTROL}:3")
        self.check(*args, f"{CONTROL}:4", expected=1)

    def test_all_capture_substreams_must_be_closed(self):
        args = [*LINKS, "--microphone", f"{CONTROL}:3", "--expect-closed"]
        self.check(*args)
        self.other.write_text("state: RUNNING\nowner_pid : 71\n")
        self.assertIn("RUNNING", self.check(*args, expected=1))
        self.other.unlink()
        self.check(*args, expected=1)

    def test_provider_fd_links_are_never_followed(self):
        args = [*LINKS, "--camera", CAMERA, "--expect-closed"]
        self.check(*args, expected=1)
        self.write("proc/42/cgroup", "0::/system.slice/seat-camera.service\n")
        fds = self.root / "proc/42/fd"
        fds.mkdir()
        (fds / "0").symlink_to("socket:[45]")
        args.extend(["--camera-pid", "42"])
        self.check(*args)
        (fds / "5").symlink_to("/dev/video9 (deleted)")
        self.check(*args, expected=1)
        (fds / "5").unlink()
        self.write("proc/42/cgroup", "0::/system.slice/another.service\n")
        self.check(*args, expected=1)


if __name__ == "__main__":
    unittest.main()
