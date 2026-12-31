#!/usr/bin/env python3
"""Selftest for tests/hw/timeline.py.

Each run directory is written into a temporary directory by this file, in the
layout the lab runner collects. The values are synthetic: no machine id, MAC
address, IP address, or user name appears in them.
"""

import contextlib
import io
import json
import struct
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path

import timeline

BOOT_ID = "0f1e2d3c4b5a69788796a5b4c3d2e1f0"
GREETD_MESSAGE_ID = "39f53479d3a045ac8e11786248231fbf"
GREETD_UNIT = "greetd.service"
LOADER_GUID = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
FPDT = "firmware/acpi/fpdt/boot"
EFIVARS = "firmware/efi/efivars"
BGRT = "firmware/acpi/bgrt"
BOOT_PARAMS = "firmware/boot_params/data"
JOURNAL = "journal.json"
INITRD_UNIT = "lab-crc-initrd.service"
ROOTFS_UNIT = "lab-crc.service"
HALMASUIT_UNIT = "halmasuit.service"
VKMS_IDENTIFIER = "lab-vkms-crc"
VKMS_INITRD_UNIT = "lab-vkms-crc-initrd.service"
GL_TARGET = "smithay::backend::renderer::gles"
FATAL_ERRNO = "lab-crc: nvidia card fd lost: No such device"
FATAL_BARE = "lab-crc: nvidia card fd lost"
TIMELINE_KEYS = {
    "run",
    "boot_id",
    "clock",
    "firmware",
    "firmware_mode",
    "logo",
    "events",
    "heads",
    "sampler_starts",
    "greetd_started",
    "greeter_first_appearance",
    "probe",
}
CLOCK_KEYS = {"zero", "kernel_zero_us", "kernel_zero_source"}

# FPDT exitbootservice_end_ns is 3_250_123_456 ns, which floors to 3_250_123 us.
KERNEL_ZERO_FPDT_US = 3_250_123
# LoaderTimeExecUSec, the anchor used when exitbootservice_end is absent or zero.
KERNEL_ZERO_LOADER_US = 3_400_000
GREETD_MONO_US = 2_000_000


def journal_line(
    message,
    *,
    identifier="",
    transport="",
    mono=None,
    source=None,
    unit="",
    started_unit="",
    message_id="",
    as_bytes=False,
    pid=None,
):
    fields = {
        "MESSAGE": list(message.encode()) if as_bytes else message,
        "SYSLOG_IDENTIFIER": identifier,
        "_TRANSPORT": transport,
        "_BOOT_ID": BOOT_ID,
    }
    if mono is not None:
        fields["__MONOTONIC_TIMESTAMP"] = str(mono)
    if source is not None:
        fields["_SOURCE_MONOTONIC_TIMESTAMP"] = str(source)
    if unit:
        fields["_SYSTEMD_UNIT"] = unit
    if pid is not None:
        fields["_PID"] = str(pid)
    if started_unit:
        fields["UNIT"] = started_unit
    if message_id:
        fields["MESSAGE_ID"] = message_id
    return json.dumps(fields)


def crc_sample(card, crtc, t_us, unit, *, comp="00000001", as_bytes=False):
    message = (
        f"sample card={card} crtc={crtc} t={t_us} comp={comp} rg=00000002 "
        "out=00000003 comp_sup=1 rg_sup=1 out_sup=0"
    )
    return journal_line(message, identifier="lab-crc", unit=unit, as_bytes=as_bytes)


def crc_error(card, crtc, t_us, errno, unit):
    message = f"error card={card} crtc={crtc} t={t_us} errno={errno}"
    return journal_line(message, identifier="lab-crc", unit=unit)


def complete_journal():
    return [
        journal_line(
            "efifb: framebuffer at 0xd0000000",
            identifier="kernel",
            transport="kernel",
            mono=7,
            source=500_000,
        ),
        journal_line(
            "nvidia-drm: loading driver",
            identifier="kernel",
            transport="kernel",
            source=900_000,
        ),
        journal_line(
            "usb 1-1: new high-speed USB device",
            identifier="kernel",
            transport="kernel",
            source=950_000,
        ),
        journal_line("efifb: copied into the journal", identifier="lab", transport="journal", mono=10),
        journal_line("start t=1000000", identifier="lab-crc", unit=INITRD_UNIT, mono=5),
        crc_sample("card0", "42", 1_100_000, INITRD_UNIT),
        crc_error("card1", "7", 1_150_000, 19, INITRD_UNIT),
        crc_sample("card0", "42", 1_200_000, INITRD_UNIT),
        journal_line(
            "Started Greeter.",
            identifier="systemd",
            started_unit="greetd.service",
            message_id=GREETD_MESSAGE_ID,
            mono=GREETD_MONO_US,
        ),
        crc_sample("card1", "7", 2_000_000, ROOTFS_UNIT),
        crc_sample("card1", "7", 2_050_000, ROOTFS_UNIT),
        crc_sample("card0", "42", 2_100_000, ROOTFS_UNIT),
        journal_line("device node=/dev/dri/card0", identifier="lab-probe", mono=2_200_000),
    ]


def text(value):
    return value.encode()


def efivar(value):
    return b"\x07\x00\x00\x00" + value.encode("utf-16-le") + b"\x00\x00"


def bmp(width, height):
    header = bytearray(54)
    header[0:2] = b"BM"
    struct.pack_into("<ii", header, 18, width, height)
    return bytes(header)


def boot_params(*, efi):
    data = bytearray(0x30)
    data[0x0F] = 0x70 if efi else 0x23
    struct.pack_into("<HHH", data, 0x12, 1024, 768, 32)
    struct.pack_into("<H", data, 0x24, 4096)
    return bytes(data)


def journal_bytes(lines):
    return ("\n".join(lines) + "\n").encode()


def complete_files():
    return {
        f"{FPDT}/firmware_start_ns": text("1234567890"),
        f"{FPDT}/bootloader_load_ns": text("2000000000"),
        f"{FPDT}/bootloader_launch_ns": text("2500000000"),
        f"{FPDT}/exitbootservice_start_ns": text("3000000000"),
        f"{FPDT}/exitbootservice_end_ns": text("3250123456"),
        f"{EFIVARS}/LoaderTimeInitUSec-{LOADER_GUID}": efivar("1500000"),
        f"{EFIVARS}/LoaderTimeExecUSec-{LOADER_GUID}": efivar("3400000"),
        f"{EFIVARS}/LoaderFirmwareInfo-{LOADER_GUID}": efivar("EDK II 1.0"),
        f"{BGRT}/status": text("1"),
        f"{BGRT}/type": text("0"),
        f"{BGRT}/version": text("1"),
        f"{BGRT}/xoffset": text("100"),
        f"{BGRT}/yoffset": text("200"),
        f"{BGRT}/image": bmp(1024, -768),
        BOOT_PARAMS: boot_params(efi=True),
        JOURNAL: journal_bytes(complete_journal()),
    }


def without(files, *paths):
    return {path: data for path, data in files.items() if path not in paths}


def journal_of(files):
    return files[JOURNAL].decode().splitlines()


def with_journal(files, lines):
    return {**files, JOURNAL: journal_bytes(lines)}


def without_lines(files, marker):
    return with_journal(files, [line for line in journal_of(files) if marker not in line])


def replacing_lines(files, marker, replacement):
    return with_journal(files, [replacement if marker in line else line for line in journal_of(files)])


def inserting_after(files, marker, *lines):
    existing = journal_of(files)
    index = next(i for i, line in enumerate(existing) if marker in line)
    return with_journal(files, existing[: index + 1] + list(lines) + existing[index + 1 :])


def sampler_fatal(message, mono):
    return journal_line(message, identifier="lab-crc", transport="stdout", unit=ROOTFS_UNIT, mono=mono)


def tracing_line(json_field, *, target="halmasuit::event", level="INFO"):
    return json.dumps(
        {
            "timestamp": "2026-10-22T00:00:00.000000Z",
            "level": level,
            "fields": {"json": json_field},
            "target": target,
        }
    )


def halmasuit_line(event, *, mono, unit=HALMASUIT_UNIT, as_bytes=False, pid=None):
    return journal_line(
        tracing_line(json.dumps(event)),
        identifier="halmasuit",
        transport="stdout",
        unit=unit,
        mono=mono,
        as_bytes=as_bytes,
        pid=pid,
    )


def gl_line(message, *, mono, pid=None, target=GL_TARGET):
    line = json.dumps(
        {
            "timestamp": "2026-10-22T00:00:00.000000Z",
            "level": "INFO",
            "fields": {"message": message},
            "target": target,
        }
    )
    return journal_line(
        line, identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=mono, pid=pid
    )


def vkms_sample(card, crtc, t_us, active, *, crc="1a2b3c4d", unit=VKMS_INITRD_UNIT):
    message = f"sample card={card} crtc={crtc} t={t_us} crc={crc} active={active}"
    return journal_line(message, identifier=VKMS_IDENTIFIER, unit=unit)


def vkms_line(message, *, unit=VKMS_INITRD_UNIT):
    return journal_line(message, identifier=VKMS_IDENTIFIER, unit=unit)


def frame_payload(frame_id, *, phash=18364758544493064720):
    return {
        "event": "frame_rendered",
        "frame_id": frame_id,
        "pixel_count": 3686400,
        "clear_pixel_count": 0,
        "black_pixel_count": 0,
        "degenerate": False,
        "phash": phash,
    }


PHASE_PAYLOAD = {"event": "phase_entered", "phase": "drm_master_acquired"}
WALLPAPER_PAYLOAD = {"event": "client_first_frame", "role": "wallpaper"}
CLIENT_PAYLOAD = {"event": "client_first_frame", "role": "overlay"}
FOREGROUND_PAYLOAD = {"event": "foreground_changed", "to": "greeter"}
SESSION_PAYLOAD = {"event": "foreground_changed", "to": "session"}
STARTED_PAYLOAD = {"event": "started", "pid": 1184, "version": "0.1.0"}
SESSION_OPENED_PAYLOAD = {"event": "session_opened"}
SESSION_FIRST_FRAME_PAYLOAD = {"event": "session_client_first_frame"}
BIOS_PHASHES = (
    0x0000000000000000,
    0xFFFFFFFFFFFFFFFF,
    0x00000000FFFFFFFF,
    0xFFFFFFFF00000000,
    0x5555555555555555,
    0xAAAAAAAAAAAAAAAA,
    0x0F0F0F0F0F0F0F0F,
    0xF0F0F0F0F0F0F0F0,
)


def halmasuit_events(doc):
    return [event for event in doc["events"] if event["kind"] == "halmasuit"]


def write_run(root, files):
    run = root / "run"
    for rel, data in files.items():
        target = run / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    return run


def build(files=None):
    files = complete_files() if files is None else files
    with tempfile.TemporaryDirectory() as tmp:
        return timeline.build_timeline(write_run(Path(tmp), files))


def one_event(doc, detail):
    matches = [event for event in doc["events"] if event["detail"] == detail]
    if len(matches) != 1:
        raise AssertionError(f"expected one event with detail {detail!r}, got {len(matches)}")
    return matches[0]


def run_cli(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = timeline.main(argv)
    return code, out.getvalue(), err.getvalue()


def kernel_line(message, mono):
    return journal_line(message, identifier="kernel", transport="kernel", source=mono)


def bios_frame_payloads():
    return [frame_payload(frame_id, phash=phash) for frame_id, phash in enumerate(BIOS_PHASHES)]


def bios_lines(*, drop=(), extra=(), frames=None):
    """A bios-shader-greeter run's journal lines: NVIDIA loads before drm_master_acquired,
    takeover and the greeter's frames after it, the greeter in the foreground until the
    session takes over at 2_000_000."""
    frames = bios_frame_payloads() if frames is None else frames
    named = {
        "nvrm_module": kernel_line("NVRM: loading NVIDIA UNIX Open Kernel Module for x86_64", 300_000),
        "nvrm_modeset": kernel_line(
            "nvidia-modeset: Loading NVIDIA UNIX Open Kernel Mode Setting Driver", 310_000
        ),
        "nvrm_load": kernel_line("[drm] [nvidia-drm] [GPU ID 0x00000100] Loading driver", 320_000),
        "nvrm_init": kernel_line(
            "[drm] Initialized nvidia-drm 0.0.0 for 0000:01:00.0 on minor 1", 330_000
        ),
        "pre_card0": crc_sample("card0", "42", 1_000_000, INITRD_UNIT, comp="00000000"),
        "phase": halmasuit_line(PHASE_PAYLOAD, mono=1_500_000),
        "wallpaper": halmasuit_line(WALLPAPER_PAYLOAD, mono=1_505_000),
        "overlay": halmasuit_line(CLIENT_PAYLOAD, mono=1_510_000),
        "takeover": kernel_line("Console: switching to colour frame buffer device 160x45", 1_520_000),
        "fbcon_primary": kernel_line("fbcon: nvidia-drmdrmfb (fb0) is primary device", 1_521_000),
        "nvidia_fb": kernel_line(
            "nvidia 0000:01:00.0: [drm] fb0: nvidia-drmdrmfb frame buffer device", 1_522_000
        ),
        "greeter": halmasuit_line(FOREGROUND_PAYLOAD, mono=1_530_000),
        **{
            f"frame{frame_id}": halmasuit_line(payload, mono=1_540_000 + 10_000 * frame_id)
            for frame_id, payload in enumerate(frames)
        },
        "c0_1600": crc_sample("card0", "42", 1_600_000, ROOTFS_UNIT, comp="1a2b3c4d"),
        "c1_1650": crc_sample("card1", "7", 1_650_000, ROOTFS_UNIT, comp="0000abcd"),
        "c0_1700": crc_sample("card0", "42", 1_700_000, ROOTFS_UNIT, comp="5e6f7081"),
        "c1_1800": crc_sample("card1", "7", 1_800_000, ROOTFS_UNIT, comp="0000ef01"),
        "c0_1900": crc_sample("card0", "42", 1_900_000, ROOTFS_UNIT, comp="1a2b3c4d"),
        "session": halmasuit_line(SESSION_PAYLOAD, mono=2_000_000),
    }
    return [line for name, line in named.items() if name not in drop] + list(extra)


def bios_files(**kwargs):
    return with_journal(complete_files(), bios_lines(**kwargs))


def bios_failures(files):
    with contextlib.redirect_stdout(io.StringIO()):
        return timeline.PROFILES["bios-shader-greeter"](build(files))


def production_failures(files):
    with contextlib.redirect_stdout(io.StringIO()):
        return timeline.PROFILES["production"](build(files))


def attended_frame_payloads():
    return [frame_payload(frame_id) for frame_id in range(4)]


def attended_lines(*, drop=(), extra=(), frames=None):
    """An attended-login run's halmasuit lines: one started, the wallpaper's first frame and
    the greeter's foreground, then frames on both sides of session_opened at 2_000_000, and
    the session's first frame and foreground after it."""
    frames = attended_frame_payloads() if frames is None else frames
    named = {
        "started": halmasuit_line(STARTED_PAYLOAD, mono=1_000_000),
        "wallpaper": halmasuit_line(WALLPAPER_PAYLOAD, mono=1_100_000),
        "greeter": halmasuit_line(FOREGROUND_PAYLOAD, mono=1_200_000),
        **{
            f"frame{frame_id}": halmasuit_line(payload, mono=1_300_000 + 400_000 * frame_id)
            for frame_id, payload in enumerate(frames)
        },
        "opened": halmasuit_line(SESSION_OPENED_PAYLOAD, mono=2_000_000),
        "session_frame": halmasuit_line(SESSION_FIRST_FRAME_PAYLOAD, mono=2_010_000),
        "session": halmasuit_line(SESSION_PAYLOAD, mono=2_020_000),
    }
    return [line for name, line in named.items() if name not in drop] + list(extra)


def attended_files(**kwargs):
    return with_journal(complete_files(), attended_lines(**kwargs))


def attended_failures(files):
    with contextlib.redirect_stdout(io.StringIO()):
        return timeline.PROFILES["attended-login"](build(files))


class HeaderTest(unittest.TestCase):
    def test_document_has_frozen_keys_and_identity(self):
        doc = build()
        self.assertEqual(set(doc), TIMELINE_KEYS)
        self.assertEqual(set(doc["clock"]), CLOCK_KEYS)
        self.assertEqual(doc["run"], "run")
        self.assertEqual(doc["boot_id"], BOOT_ID)


class AnchorTest(unittest.TestCase):
    def test_kernel_zero_is_fpdt_exit_boot_services_end(self):
        doc = build()
        self.assertEqual(
            doc["clock"],
            {
                "zero": "cpu-reset",
                "kernel_zero_us": KERNEL_ZERO_FPDT_US,
                "kernel_zero_source": "fpdt.exitbootservice_end",
            },
        )
        efifb = one_event(doc, "efifb: framebuffer at 0xd0000000")
        self.assertEqual(efifb["kind"], "kernel-display")
        self.assertEqual(efifb["t_us"], KERNEL_ZERO_FPDT_US + 500_000)
        self.assertEqual(efifb["mono_us"], 500_000)

    def test_kernel_zero_falls_back_to_loader_exec(self):
        cases = {
            "exitbootservice_end zero": {**complete_files(), f"{FPDT}/exitbootservice_end_ns": text("0")},
            "exitbootservice_end absent": without(complete_files(), f"{FPDT}/exitbootservice_end_ns"),
        }
        for label, files in cases.items():
            with self.subTest(label):
                doc = build(files)
                self.assertEqual(
                    doc["clock"],
                    {
                        "zero": "cpu-reset",
                        "kernel_zero_us": KERNEL_ZERO_LOADER_US,
                        "kernel_zero_source": "LoaderTimeExecUSec",
                    },
                )
                efifb = one_event(doc, "efifb: framebuffer at 0xd0000000")
                self.assertEqual(efifb["t_us"], KERNEL_ZERO_LOADER_US + 500_000)

    def test_times_stay_null_without_an_anchor(self):
        files = without(
            complete_files(),
            f"{FPDT}/exitbootservice_end_ns",
            f"{EFIVARS}/LoaderTimeExecUSec-{LOADER_GUID}",
        )
        doc = build(files)
        self.assertEqual(
            doc["clock"],
            {"zero": "cpu-reset", "kernel_zero_us": None, "kernel_zero_source": None},
        )
        self.assertEqual(doc["greetd_started"], {"t_us": None, "mono_us": GREETD_MONO_US})
        for event in doc["events"]:
            if event["mono_us"] is not None:
                self.assertIsNone(event["t_us"], event)

    def test_kmsg_source_time_wins_over_journal_timestamp(self):
        doc = build()
        efifb = one_event(doc, "efifb: framebuffer at 0xd0000000")
        self.assertEqual(efifb["mono_us"], 500_000)

    def test_lab_crc_time_wins_over_journal_timestamp(self):
        doc = build()
        self.assertEqual(
            doc["sampler_starts"],
            [{"t_us": KERNEL_ZERO_FPDT_US + 1_000_000, "mono_us": 1_000_000, "unit": INITRD_UNIT}],
        )

    def test_byte_list_messages_are_decoded(self):
        files = replacing_lines(
            complete_files(),
            "efifb: framebuffer",
            journal_line(
                "efifb: framebuffer at 0xd0000000",
                identifier="kernel",
                transport="kernel",
                mono=7,
                source=500_000,
                as_bytes=True,
            ),
        )
        files = replacing_lines(
            files,
            "t=2050000",
            crc_sample("card1", "7", 2_050_000, ROOTFS_UNIT, as_bytes=True),
        )
        doc = build(files)
        self.assertEqual(one_event(doc, "efifb: framebuffer at 0xd0000000")["kind"], "kernel-display")
        self.assertEqual(
            [sample["mono_us"] for sample in doc["heads"]["card1/crtc7"]["samples"]],
            [2_000_000, 2_050_000],
        )

    def test_events_sorted_by_time(self):
        doc = build()
        times = [event["t_us"] for event in doc["events"]]
        self.assertEqual(times, sorted(times))


class HeadTest(unittest.TestCase):
    def test_samples_and_errors_attributed_to_their_head(self):
        doc = build()
        self.assertEqual(set(doc["heads"]), {"card0/crtc42", "card1/crtc7"})
        card0 = doc["heads"]["card0/crtc42"]
        card1 = doc["heads"]["card1/crtc7"]
        self.assertEqual(
            card0["samples"][0],
            {
                "t_us": KERNEL_ZERO_FPDT_US + 1_100_000,
                "mono_us": 1_100_000,
                "unit": INITRD_UNIT,
                "comp": "00000001",
                "rg": "00000002",
                "out": "00000003",
                "comp_sup": True,
                "rg_sup": True,
                "out_sup": False,
            },
        )
        self.assertEqual(
            [sample["mono_us"] for sample in card0["samples"]],
            [1_100_000, 1_200_000, 2_100_000],
        )
        self.assertEqual(card0["errors"], [])
        self.assertEqual([sample["mono_us"] for sample in card1["samples"]], [2_000_000, 2_050_000])
        self.assertEqual(
            card1["errors"],
            [
                {
                    "t_us": KERNEL_ZERO_FPDT_US + 1_150_000,
                    "mono_us": 1_150_000,
                    "unit": INITRD_UNIT,
                    "errno": 19,
                }
            ],
        )

    def test_sampler_fatal_output_attributed_to_no_head(self):
        doc = build(
            inserting_after(
                complete_files(),
                "t=1200000",
                sampler_fatal(FATAL_ERRNO, 1_250_000),
                sampler_fatal(FATAL_BARE, 1_260_000),
            )
        )
        self.assertEqual(doc["heads"], build()["heads"])
        self.assertEqual(doc["greeter_first_appearance"], build()["greeter_first_appearance"])

    def test_greeter_first_appearance_is_first_sample_strictly_after_greetd(self):
        doc = build()
        self.assertEqual(
            doc["greeter_first_appearance"],
            {
                "card0/crtc42": {"t_us": KERNEL_ZERO_FPDT_US + 2_100_000, "mono_us": 2_100_000},
                "card1/crtc7": {"t_us": KERNEL_ZERO_FPDT_US + 2_050_000, "mono_us": 2_050_000},
            },
        )

    def test_greetd_start_needs_message_id_and_unit(self):
        decoys = [
            journal_line(
                "Started other.",
                identifier="systemd",
                started_unit="other.service",
                message_id=GREETD_MESSAGE_ID,
                mono=100,
            ),
            journal_line(
                "Started unrelated.",
                identifier="systemd",
                started_unit="greetd.service",
                message_id="ffffffffffffffffffffffffffffffff",
                mono=200,
            ),
        ]
        doc = build(with_journal(complete_files(), decoys + journal_of(complete_files())))
        self.assertEqual(doc["greetd_started"], {"t_us": KERNEL_ZERO_FPDT_US + GREETD_MONO_US, "mono_us": GREETD_MONO_US})

    def test_no_greeter_without_greetd_start(self):
        doc = build(without_lines(complete_files(), "greetd.service"))
        self.assertIsNone(doc["greetd_started"])
        self.assertEqual(doc["greeter_first_appearance"], {})


class EventTest(unittest.TestCase):
    def test_display_lines_are_classified_by_kind(self):
        doc = build()
        self.assertEqual(one_event(doc, "efifb: framebuffer at 0xd0000000")["kind"], "kernel-display")
        self.assertEqual(one_event(doc, "nvidia-drm: loading driver")["kind"], "driver-display")
        details = [event["detail"] for event in doc["events"]]
        self.assertFalse(any("usb" in detail for detail in details))
        self.assertNotIn("efifb: copied into the journal", details)

    def test_sampler_fatal_output_is_a_crc_event(self):
        doc = build(
            inserting_after(
                complete_files(),
                "t=1200000",
                sampler_fatal(FATAL_ERRNO, 1_250_000),
                sampler_fatal(FATAL_BARE, 1_260_000),
            )
        )
        for message, mono in ((FATAL_ERRNO, 1_250_000), (FATAL_BARE, 1_260_000)):
            with self.subTest(message):
                event = one_event(doc, message)
                self.assertEqual(event["kind"], "crc")
                self.assertEqual(event["source"], ROOTFS_UNIT)
                self.assertEqual(event["mono_us"], mono)
                self.assertEqual(event["t_us"], KERNEL_ZERO_FPDT_US + mono)

    def test_probe_lines_recorded(self):
        doc = build()
        self.assertEqual(
            doc["probe"],
            [
                {
                    "t_us": KERNEL_ZERO_FPDT_US + 2_200_000,
                    "mono_us": 2_200_000,
                    "line": "device node=/dev/dri/card0",
                }
            ],
        )
        self.assertEqual(one_event(doc, "device node=/dev/dri/card0")["kind"], "probe")

    def test_greetd_start_event(self):
        doc = build()
        event = one_event(doc, "greetd.service started")
        self.assertEqual(event["kind"], "unit")
        self.assertEqual(event["t_us"], KERNEL_ZERO_FPDT_US + GREETD_MONO_US)


class HalmasuitEventTest(unittest.TestCase):
    def test_event_carries_the_journal_pid_as_an_int(self):
        files = with_journal(
            complete_files(),
            journal_of(complete_files()) + [halmasuit_line(STARTED_PAYLOAD, mono=1_300_000, pid=1184)],
        )
        self.assertEqual(one_event(build(files), "started")["pid"], 1184)

    def test_each_event_carries_its_detail_and_exact_payload(self):
        cases = [
            (PHASE_PAYLOAD, 1_300_000),
            (CLIENT_PAYLOAD, 1_310_000),
            (FOREGROUND_PAYLOAD, 1_320_000),
            (frame_payload(0), 1_330_000),
        ]
        files = with_journal(
            complete_files(),
            journal_of(complete_files()) + [halmasuit_line(payload, mono=mono) for payload, mono in cases],
        )
        doc = build(files)
        for payload, mono in cases:
            with self.subTest(payload["event"]):
                self.assertEqual(
                    one_event(doc, payload["event"]),
                    {
                        "t_us": KERNEL_ZERO_FPDT_US + mono,
                        "mono_us": mono,
                        "kind": "halmasuit",
                        "source": HALMASUIT_UNIT,
                        "detail": payload["event"],
                        "payload": payload,
                        "pid": None,
                    },
                )

    def test_byte_list_message_is_decoded(self):
        files = with_journal(
            complete_files(),
            journal_of(complete_files()) + [halmasuit_line(PHASE_PAYLOAD, mono=1_300_000, as_bytes=True)],
        )
        self.assertEqual(one_event(build(files), "phase_entered")["payload"], PHASE_PAYLOAD)

    def test_every_frame_rendered_reaches_the_timeline(self):
        frames = [frame_payload(frame_id) for frame_id in range(200)]
        lines = [halmasuit_line(frame, mono=1_400_000 + 1_000 * frame_id) for frame_id, frame in enumerate(frames)]
        # Identical frames at one instant are still two frames: neither may be deduplicated.
        lines += [halmasuit_line(frame_payload(7), mono=1_700_000)] * 2
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        frame_events = [event for event in halmasuit_events(doc) if event["detail"] == "frame_rendered"]
        self.assertEqual([event["payload"] for event in frame_events], frames + [frame_payload(7)] * 2)

    def test_equal_times_keep_journal_order(self):
        lines = [halmasuit_line(PHASE_PAYLOAD, mono=1_500_000), halmasuit_line(CLIENT_PAYLOAD, mono=1_500_000)]
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        self.assertEqual(
            [event["detail"] for event in halmasuit_events(doc)],
            ["phase_entered", "client_first_frame"],
        )

    def test_times_are_null_without_an_anchor(self):
        files = without(
            complete_files(),
            f"{FPDT}/exitbootservice_end_ns",
            f"{EFIVARS}/LoaderTimeExecUSec-{LOADER_GUID}",
        )
        doc = build(with_journal(files, journal_of(files) + [halmasuit_line(PHASE_PAYLOAD, mono=1_300_000)]))
        event = one_event(doc, "phase_entered")
        self.assertIsNone(event["t_us"])
        self.assertEqual(event["mono_us"], 1_300_000)

    def test_only_halmasuit_event_lines_produce_events(self):
        lines = [
            journal_line("plain text from the service", identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_000),
            journal_line(
                '{"timestamp":"2026-10-22T00:00:00Z","level":"WARN","fields":{"message":"DRM device error"},"target":"halmasuit::drm"}',
                identifier="halmasuit",
                transport="stdout",
                unit=HALMASUIT_UNIT,
                mono=1_700_100,
            ),
            journal_line(tracing_line("not json"), identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_110),
            journal_line(tracing_line("[1, 2]"), identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_120),
            journal_line(
                tracing_line('{"phase":"drm_master_acquired"}'),
                identifier="halmasuit",
                transport="stdout",
                unit=HALMASUIT_UNIT,
                mono=1_700_130,
            ),
            journal_line('{"fields":"not an object"}', identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_140),
            journal_line("42", identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_150),
            journal_line(
                tracing_line(json.dumps(PHASE_PAYLOAD)),
                identifier="halmasuit",
                transport="stdout",
                unit="other.service",
                mono=1_700_200,
            ),
            journal_line(
                "Started halmasuit.service.",
                identifier="systemd",
                transport="journal",
                unit="init.scope",
                started_unit=HALMASUIT_UNIT,
                mono=1_700_300,
            ),
            halmasuit_line(CLIENT_PAYLOAD, mono=1_700_400),
        ]
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        self.assertEqual([event["mono_us"] for event in halmasuit_events(doc)], [1_700_400])
        self.assertEqual(one_event(doc, "client_first_frame")["payload"], CLIENT_PAYLOAD)


class GlLineTest(unittest.TestCase):
    def test_gl_lines_are_gl_events_with_detail_and_pid(self):
        version = 'GL Version: "OpenGL ES 3.2 NVIDIA 615.78.08"'
        vendor = 'GL Vendor: "NVIDIA Corporation"'
        renderer = 'GL Renderer: "Tesla T4/PCIe/SSE2"'
        lines = [
            gl_line(version, mono=1_200_000, pid=1184),
            gl_line(vendor, mono=1_200_001, pid=1184),
            gl_line(renderer, mono=1_200_002),
        ]
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        self.assertEqual(
            [event for event in doc["events"] if event["kind"] == "gl"],
            [
                {
                    "t_us": KERNEL_ZERO_FPDT_US + 1_200_000,
                    "mono_us": 1_200_000,
                    "kind": "gl",
                    "source": HALMASUIT_UNIT,
                    "detail": version,
                    "pid": 1184,
                },
                {
                    "t_us": KERNEL_ZERO_FPDT_US + 1_200_001,
                    "mono_us": 1_200_001,
                    "kind": "gl",
                    "source": HALMASUIT_UNIT,
                    "detail": vendor,
                    "pid": 1184,
                },
                {
                    "t_us": KERNEL_ZERO_FPDT_US + 1_200_002,
                    "mono_us": 1_200_002,
                    "kind": "gl",
                    "source": HALMASUIT_UNIT,
                    "detail": renderer,
                    "pid": None,
                },
            ],
        )

    def test_other_gl_messages_targets_and_plain_text_are_not_gl_events(self):
        lines = [
            gl_line('GL Extensions: ["GL_KHR_debug"]', mono=1_200_000, pid=1184),
            gl_line('GL Vendor: "NVIDIA Corporation"', mono=1_200_001, pid=1184, target="smithay::backend::egl::display"),
            journal_line(
                'GL Vendor: "NVIDIA Corporation"',
                identifier="halmasuit",
                transport="stdout",
                unit=HALMASUIT_UNIT,
                mono=1_200_002,
            ),
        ]
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        self.assertFalse([event for event in doc["events"] if event["kind"] == "gl"])


class VkmsCrcTest(unittest.TestCase):
    def test_start_is_a_vkms_sampler_start_event(self):
        message = "start t=1600000"
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + [vkms_line(message)]))
        self.assertEqual(
            one_event(doc, message),
            {
                "t_us": KERNEL_ZERO_FPDT_US + 1_600_000,
                "mono_us": 1_600_000,
                "kind": "vkms-sampler-start",
                "source": VKMS_INITRD_UNIT,
                "detail": message,
            },
        )

    def test_sample_carries_head_crc_and_active_flag(self):
        for digit, active in (("0", False), ("1", True)):
            message = f"sample card=card1 crtc=72 t=1700000 crc=1a2b3c4d active={digit}"
            with self.subTest(active=digit):
                doc = build(with_journal(complete_files(), journal_of(complete_files()) + [vkms_line(message)]))
                self.assertEqual(
                    one_event(doc, message),
                    {
                        "t_us": KERNEL_ZERO_FPDT_US + 1_700_000,
                        "mono_us": 1_700_000,
                        "kind": "vkms-crc",
                        "source": VKMS_INITRD_UNIT,
                        "detail": message,
                        "head": "card1/crtc72",
                        "crc": "1a2b3c4d",
                        "active": active,
                    },
                )

    def test_error_carries_head_and_errno(self):
        message = "error card=card1 crtc=72 t=1750000 errno=19"
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + [vkms_line(message)]))
        self.assertEqual(
            one_event(doc, message),
            {
                "t_us": KERNEL_ZERO_FPDT_US + 1_750_000,
                "mono_us": 1_750_000,
                "kind": "vkms-crc",
                "source": VKMS_INITRD_UNIT,
                "detail": message,
                "head": "card1/crtc72",
                "errno": 19,
            },
        )

    def test_failure_line_is_a_vkms_crc_event_with_no_head(self):
        message = "lab-vkms-crc: card1 vanished: No such device"
        line = journal_line(message, identifier=VKMS_IDENTIFIER, unit=VKMS_INITRD_UNIT, mono=1_800_000)
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + [line]))
        self.assertEqual(
            one_event(doc, message),
            {
                "t_us": KERNEL_ZERO_FPDT_US + 1_800_000,
                "mono_us": 1_800_000,
                "kind": "vkms-crc",
                "source": VKMS_INITRD_UNIT,
                "detail": message,
            },
        )

    def test_vkms_lines_leave_heads_and_lab_crc_starts_unchanged(self):
        base = build()
        lines = [
            vkms_line("start t=1600000"),
            vkms_sample("card1", "72", 1_700_000, 1),
            vkms_line("error card=card1 crtc=72 t=1750000 errno=19"),
            vkms_line("lab-vkms-crc: card1 vanished"),
        ]
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + lines))
        self.assertEqual(doc["heads"], base["heads"])
        self.assertEqual(doc["sampler_starts"], base["sampler_starts"])
        self.assertEqual(doc["greeter_first_appearance"], base["greeter_first_appearance"])


class NullMessageTest(unittest.TestCase):
    def test_entries_without_a_message_yield_no_event(self):
        null_lines = {
            "null halmasuit": journal_line(
                None, identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_000
            ),
            "number halmasuit": journal_line(
                42, identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_010
            ),
            "list with a non-byte halmasuit": journal_line(
                [300], identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_020
            ),
            "list with a string halmasuit": journal_line(
                ["x", 1], identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_700_030
            ),
            "missing halmasuit": json.dumps(
                {
                    "_BOOT_ID": BOOT_ID,
                    "_TRANSPORT": "stdout",
                    "SYSLOG_IDENTIFIER": "halmasuit",
                    "_SYSTEMD_UNIT": HALMASUIT_UNIT,
                    "__MONOTONIC_TIMESTAMP": "1700040",
                }
            ),
            "null kernel": journal_line(None, identifier="kernel", transport="kernel", source=1_700_050),
            "null lab-crc sample": journal_line(None, identifier="lab-crc", unit=ROOTFS_UNIT, mono=1_700_060),
            "null lab-crc failure": journal_line(None, identifier="lab-crc", unit=ROOTFS_UNIT, mono=1_700_070),
            "null lab-probe": journal_line(None, identifier="lab-probe", mono=1_700_080),
            "missing lab-probe": json.dumps(
                {"_BOOT_ID": BOOT_ID, "SYSLOG_IDENTIFIER": "lab-probe", "__MONOTONIC_TIMESTAMP": "1700090"}
            ),
        }
        expected = build()
        for label, line in null_lines.items():
            with self.subTest(label):
                doc = build(with_journal(complete_files(), journal_of(complete_files()) + [line]))
                self.assertEqual(doc, expected)

    def test_greetd_start_reads_message_id_and_unit_not_message(self):
        files = replacing_lines(
            complete_files(),
            "Started Greeter.",
            journal_line(
                None,
                identifier="systemd",
                started_unit=GREETD_UNIT,
                message_id=GREETD_MESSAGE_ID,
                mono=GREETD_MONO_US,
            ),
        )
        doc = build(files)
        self.assertEqual(one_event(doc, "greetd.service started")["t_us"], KERNEL_ZERO_FPDT_US + GREETD_MONO_US)
        self.assertEqual(
            doc["greetd_started"], {"t_us": KERNEL_ZERO_FPDT_US + GREETD_MONO_US, "mono_us": GREETD_MONO_US}
        )
        self.assertEqual(
            doc["greeter_first_appearance"],
            {
                "card1/crtc7": {"t_us": KERNEL_ZERO_FPDT_US + 2_050_000, "mono_us": 2_050_000},
                "card0/crtc42": {"t_us": KERNEL_ZERO_FPDT_US + 2_100_000, "mono_us": 2_100_000},
            },
        )

    def test_invalid_utf8_byte_list_keeps_its_halmasuit_event(self):
        body = tracing_line(json.dumps({**PHASE_PAYLOAD, "note": "MARK"}))
        raw = list(body.encode().replace(b"MARK", b"\xff"))
        line = journal_line(raw, identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_300_000)
        doc = build(with_journal(complete_files(), journal_of(complete_files()) + [line]))
        self.assertEqual(one_event(doc, "phase_entered")["payload"], {**PHASE_PAYLOAD, "note": "�"})

    def test_null_message_entries_leave_both_profiles_passing(self):
        nulls = [
            journal_line(None, identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_545_000),
            journal_line([300], identifier="halmasuit", transport="stdout", unit=HALMASUIT_UNIT, mono=1_545_500),
            journal_line(None, identifier="kernel", transport="kernel", source=1_546_000),
            journal_line(None, identifier="lab-crc", unit=ROOTFS_UNIT, mono=1_547_000),
            journal_line(None, identifier="lab-probe", mono=1_548_000),
        ]
        files = bios_files(extra=nulls)
        self.assertEqual(bios_failures(files), [])
        self.assertEqual(production_failures(files), [])
        for profile in ("bios-shader-greeter", "production"):
            with self.subTest(profile), tempfile.TemporaryDirectory() as tmp:
                run = write_run(Path(tmp), files)
                code, out, err = run_cli([str(run), "--expect", profile])
                self.assertEqual(code, 0, out + err)
                self.assertIn(f"PASS {profile}", out)


class FirmwareTest(unittest.TestCase):
    def test_firmware_times(self):
        doc = build()
        self.assertEqual(
            doc["firmware"],
            {
                "info": "EDK II 1.0",
                "loader_init_us": 1_500_000,
                "loader_exec_us": 3_400_000,
                "fpdt": {
                    "firmware_start_us": 1_234_567,
                    "bootloader_load_us": 2_000_000,
                    "bootloader_launch_us": 2_500_000,
                    "exitbootservice_start_us": 3_000_000,
                    "exitbootservice_end_us": KERNEL_ZERO_FPDT_US,
                },
            },
        )

    def test_firmware_mode_from_boot_params(self):
        doc = build()
        self.assertEqual(
            doc["firmware_mode"],
            {"width": 1024, "height": 768, "depth": 32, "linelength": 4096, "efi": True},
        )
        doc = build({**complete_files(), BOOT_PARAMS: boot_params(efi=False)})
        self.assertFalse(doc["firmware_mode"]["efi"])

    def test_logo_from_bgrt_uses_absolute_height(self):
        doc = build()
        self.assertEqual(
            doc["logo"],
            {"status": 1, "type": 0, "version": 1, "xoffset": 100, "yoffset": 200, "width": 1024, "height": 768},
        )


class BaselineTest(unittest.TestCase):
    def test_shared_sampler_requires_initrd_launch_even_when_delivered_late(self):
        profile = timeline.PROFILES["baseline-greetd"]
        for unit, stage, valid in [
            (ROOTFS_UNIT, "initrd", True),
            (ROOTFS_UNIT, "rootfs", False),
            ("other.service", "initrd", False),
        ]:
            with self.subTest(unit=unit, stage=stage):
                line = journal_line("start t=1000000", identifier="lab-crc", unit=unit, mono=3_000_000)
                record = json.dumps({**json.loads(line), "LAB_CRC_STAGE": stage})
                doc = build(replacing_lines(complete_files(), "start t=", record))
                self.assertEqual(doc["sampler_starts"][0]["mono_us"], 1_000_000)
                self.assertEqual(doc["sampler_starts"][0]["unit"], unit)
                self.assertEqual(profile(doc), [] if valid else ["no lab-crc start from the initrd"])

    def test_complete_run_passes(self):
        profile = timeline.PROFILES["baseline-greetd"]
        self.assertEqual(profile(build()), [])

    def test_each_missing_element_fails(self):
        cases: list[tuple[str, Callable[[dict], dict], str]] = [
            (
                "FPDT",
                lambda f: without(f, f"{FPDT}/bootloader_launch_ns"),
                "FPDT boot times missing",
            ),
            (
                "LoaderTimeInitUSec",
                lambda f: without(f, f"{EFIVARS}/LoaderTimeInitUSec-{LOADER_GUID}"),
                "LoaderTimeInitUSec missing",
            ),
            (
                "LoaderTimeExecUSec",
                lambda f: without(f, f"{EFIVARS}/LoaderTimeExecUSec-{LOADER_GUID}"),
                "LoaderTimeExecUSec missing",
            ),
            ("firmware mode", lambda f: without(f, BOOT_PARAMS), "firmware mode missing"),
            ("BGRT logo", lambda f: without(f, f"{BGRT}/status"), "BGRT logo missing"),
            (
                "kernel-display",
                lambda f: without_lines(f, "efifb: framebuffer"),
                "no kernel-display event",
            ),
            (
                "driver-display",
                lambda f: without_lines(f, "nvidia-drm"),
                "no driver-display event",
            ),
            ("sample", lambda f: without_lines(f, "sample card="), "no sample"),
            (
                "initrd start",
                lambda f: replacing_lines(
                    f,
                    "start t=",
                    journal_line("start t=1000000", identifier="lab-crc", unit=ROOTFS_UNIT, mono=5),
                ),
                "no lab-crc start",
            ),
            ("greetd start", lambda f: without_lines(f, "greetd.service"), "greetd start missing"),
            (
                "greeter appearance",
                lambda f: without_lines(without_lines(f, "t=2050000"), "t=2100000"),
                "no greeter first appearance",
            ),
        ]
        for label, mutate, fragment in cases:
            with self.subTest(label):
                failures = timeline.PROFILES["baseline-greetd"](build(mutate(complete_files())))
                self.assertTrue(failures, label)
                self.assertTrue(any(fragment in failure for failure in failures), failures)


class BiosShaderGreeterTest(unittest.TestCase):
    def assert_failures(self, files, fragments):
        failures = bios_failures(files)
        self.assertEqual(len(failures), len(fragments), failures)
        for failure, fragment in zip(failures, fragments):
            self.assertIn(fragment, failure)

    def test_complete_run_passes(self):
        self.assertEqual(bios_failures(bios_files()), [])

    def test_r1_ordering_checks(self):
        cases = {
            "drm_master_acquired phase missing": (
                bios_files(drop={"phase"}),
                ["drm_master_acquired"],
            ),
            "console switched before drm_master_acquired": (
                bios_files(
                    extra=[kernel_line("Console: switching to colour dummy device 80x25", 1_400_000)]
                ),
                ["console switched before drm_master_acquired"],
            ),
            "fbcon claims the primary device": (
                bios_files(
                    extra=[kernel_line("fbcon: nvidia-drmdrmfb (fb0) is primary device", 1_400_000)]
                ),
                ["claimed the primary device before drm_master_acquired"],
            ),
            "NVIDIA drm frame buffer device line": (
                bios_files(
                    extra=[
                        kernel_line(
                            "nvidia 0000:01:00.0: [drm] fb0: nvidia-drmdrmfb frame buffer device",
                            1_400_000,
                        )
                    ]
                ),
                ["frame buffer device line before drm_master_acquired"],
            ),
            "firmware mode missing": (
                without(bios_files(), BOOT_PARAMS),
                ["firmware mode missing"],
            ),
            "BGRT logo missing": (
                without(bios_files(), f"{BGRT}/status"),
                ["BGRT logo missing"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_r2_frame_and_checksum_checks(self):
        all_degenerate = [{**payload, "degenerate": True} for payload in bios_frame_payloads()]
        one_degenerate = bios_frame_payloads()
        one_degenerate[3]["degenerate"] = True
        frozen = [frame_payload(frame_id, phash=0) for frame_id in range(len(BIOS_PHASHES))]
        clear_pixels = bios_frame_payloads()
        clear_pixels[3]["clear_pixel_count"] = 5
        cases = {
            "every frame degenerate": (
                bios_files(frames=all_degenerate),
                ["no non-degenerate frame_rendered", "degenerate frame"],
            ),
            "one degenerate frame is not every frame": (
                bios_files(frames=one_degenerate),
                ["degenerate frame"],
            ),
            "frames identical": (
                bios_files(frames=frozen),
                ["distinct phash"],
            ),
            "no active head after drm_master_acquired": (
                bios_files(
                    drop={"c0_1600", "c1_1650", "c0_1700", "c1_1800", "c0_1900"}
                ),
                ["no active head after drm_master_acquired"],
            ),
            "active head checksum zero after drm_master_acquired": (
                bios_files(
                    drop={"c1_1650", "c1_1800"},
                    extra=[
                        crc_sample("card1", "7", 1_510_000, ROOTFS_UNIT, comp="00000000"),
                        crc_sample("card1", "7", 1_520_000, ROOTFS_UNIT, comp="00000000"),
                    ],
                ),
                ["no nonzero checksum after drm_master_acquired on: card1/crtc7", "takes one value"],
            ),
            "active head checksum constant": (
                bios_files(
                    drop={"c1_1800"},
                    extra=[crc_sample("card1", "7", 1_800_000, ROOTFS_UNIT, comp="0000abcd")],
                ),
                ["takes one value after drm_master_acquired on: card1/crtc7"],
            ),
            "clear pixel in a frame": (
                bios_files(frames=clear_pixels),
                ["clear_pixel_count"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_r3_overlay_and_greeter_checks(self):
        cases = {
            "overlay client missing": (
                bios_files(drop={"overlay"}),
                ["no client_first_frame{role: overlay}"],
            ),
            "greeter foreground missing": (
                bios_files(drop={"greeter"}),
                ["no foreground_changed{to: greeter}"],
            ),
            "zero checksum during greeter foreground": (
                bios_files(
                    extra=[crc_sample("card0", "42", 1_535_000, ROOTFS_UNIT, comp="00000000")]
                ),
                ["zero checksum during greeter foreground on: card0/crtc42"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_r4_flash_stream_checks(self):
        cases = {
            "wallpaper client missing": (
                bios_files(drop={"wallpaper"}),
                ["no client_first_frame{role:wallpaper}"],
            ),
            "zero checksum after first frame_rendered": (
                bios_files(
                    extra=[crc_sample("card0", "42", 2_100_000, ROOTFS_UNIT, comp="00000000")]
                ),
                ["zero checksum after first frame_rendered on: card0/crtc42"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_cli_runs_the_profile(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), bios_files())
            code, out, _ = run_cli([str(run), "--expect", "bios-shader-greeter"])
        self.assertEqual(code, 0, out)
        self.assertIn("PASS bios-shader-greeter", out)

    def test_cli_prints_each_failure_with_the_profile_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), bios_files(drop={"greeter"}))
            code, out, _ = run_cli([str(run), "--expect", "bios-shader-greeter"])
        self.assertEqual(code, 1)
        self.assertIn("FAIL bios-shader-greeter: no foreground_changed{to: greeter}", out)


class ProductionTest(unittest.TestCase):
    def assert_failures(self, files, fragments):
        failures = production_failures(files)
        self.assertEqual(len(failures), len(fragments), failures)
        for failure, fragment in zip(failures, fragments):
            self.assertIn(fragment, failure)

    def test_run_without_frame_rendered_passes(self):
        self.assertEqual(production_failures(bios_files(frames=())), [])
        self.assertTrue(bios_failures(bios_files(frames=())))

    def test_run_missing_firmware_mode_and_logo_passes(self):
        files = without(bios_files(frames=()), BOOT_PARAMS, f"{BGRT}/status")
        self.assertEqual(production_failures(files), [])

    def test_frame_stats_and_firmware_facts_are_not_checked(self):
        cases = {
            "every frame degenerate": bios_files(
                frames=[{**payload, "degenerate": True} for payload in bios_frame_payloads()]
            ),
            "frames identical": bios_files(
                frames=[frame_payload(frame_id, phash=0) for frame_id in range(len(BIOS_PHASHES))]
            ),
            "zero checksum during greeter foreground": bios_files(
                extra=[crc_sample("card0", "42", 1_535_000, ROOTFS_UNIT, comp="00000000")]
            ),
            "zero checksum after first frame_rendered": bios_files(
                extra=[crc_sample("card0", "42", 2_100_000, ROOTFS_UNIT, comp="00000000")]
            ),
        }
        for label, files in cases.items():
            with self.subTest(label):
                self.assertEqual(production_failures(files), [])

    def test_r1_ordering_checks(self):
        cases = {
            "drm_master_acquired phase missing": (
                bios_files(frames=(), drop={"phase"}),
                ["drm_master_acquired"],
            ),
            "console switched before drm_master_acquired": (
                bios_files(
                    frames=(),
                    extra=[kernel_line("Console: switching to colour dummy device 80x25", 1_400_000)],
                ),
                ["console switched before drm_master_acquired"],
            ),
            "fbcon claims the primary device": (
                bios_files(
                    frames=(),
                    extra=[kernel_line("fbcon: nvidia-drmdrmfb (fb0) is primary device", 1_400_000)],
                ),
                ["claimed the primary device before drm_master_acquired"],
            ),
            "NVIDIA drm frame buffer device line": (
                bios_files(
                    frames=(),
                    extra=[
                        kernel_line(
                            "nvidia 0000:01:00.0: [drm] fb0: nvidia-drmdrmfb frame buffer device",
                            1_400_000,
                        )
                    ],
                ),
                ["frame buffer device line before drm_master_acquired"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_r2_active_head_checks(self):
        cases = {
            "no active head after drm_master_acquired": (
                bios_files(
                    frames=(),
                    drop={"c0_1600", "c1_1650", "c0_1700", "c1_1800", "c0_1900"},
                ),
                ["no active head after drm_master_acquired"],
            ),
            "active head checksum zero after drm_master_acquired": (
                bios_files(
                    frames=(),
                    drop={"c1_1650", "c1_1800"},
                    extra=[
                        crc_sample("card1", "7", 1_510_000, ROOTFS_UNIT, comp="00000000"),
                        crc_sample("card1", "7", 1_520_000, ROOTFS_UNIT, comp="00000000"),
                    ],
                ),
                # An all-zero head has one distinct value, so it fails both checks.
                ["no nonzero checksum after drm_master_acquired on: card1/crtc7", "takes one value"],
            ),
            "active head checksum constant": (
                bios_files(
                    frames=(),
                    drop={"c1_1800"},
                    extra=[crc_sample("card1", "7", 1_800_000, ROOTFS_UNIT, comp="0000abcd")],
                ),
                ["takes one value after drm_master_acquired on: card1/crtc7"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_r3_overlay_and_greeter_checks(self):
        cases = {
            "overlay client missing": (
                bios_files(frames=(), drop={"overlay"}),
                ["no client_first_frame{role: overlay}"],
            ),
            "greeter foreground missing": (
                bios_files(frames=(), drop={"greeter"}),
                ["no foreground_changed{to: greeter}"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_cli_runs_the_profile(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), bios_files(frames=()))
            code, out, _ = run_cli([str(run), "--expect", "production"])
        self.assertEqual(code, 0, out)
        self.assertIn("PASS production", out)

    def test_cli_prints_each_failure_with_the_profile_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), bios_files(frames=(), drop={"greeter"}))
            code, out, _ = run_cli([str(run), "--expect", "production"])
        self.assertEqual(code, 1)
        self.assertIn("FAIL production: no foreground_changed{to: greeter}", out)


class AttendedLoginTest(unittest.TestCase):
    def assert_failures(self, files, fragments):
        failures = attended_failures(files)
        self.assertEqual(len(failures), len(fragments), failures)
        for failure, fragment in zip(failures, fragments):
            self.assertIn(fragment, failure)

    def test_complete_run_passes(self):
        self.assertEqual(attended_failures(attended_files()), [])

    def test_swap_requires_both_keys_in_either_order_and_a_render_afterwards(self):
        early = halmasuit_line(SESSION_FIRST_FRAME_PAYLOAD, mono=1_950_000)
        self.assertEqual(attended_failures(attended_files(drop={"session_frame"}, extra=[early])), [])
        self.assert_failures(attended_files(drop={"session"}), ["no session foreground"])
        premature = halmasuit_line(SESSION_PAYLOAD, mono=2_000_500)
        self.assert_failures(attended_files(extra=[premature]), ["no session_client_first_frame before session foreground"])
        self.assert_failures(attended_files(drop={"frame2", "frame3"}), ["no frame_rendered after"])

    def test_session_events_are_required(self):
        cases = {
            "session_opened missing": (attended_files(drop={"opened"}), ["no session_opened"]),
            "session_client_first_frame missing": (
                attended_files(drop={"session_frame"}),
                ["no session_client_first_frame"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_exactly_one_started_before_session_opened(self):
        cases = {
            "zero started": (
                attended_files(drop={"started"}),
                ["0 halmasuit started events; expected exactly one"],
            ),
            "two started": (
                attended_files(extra=[halmasuit_line(STARTED_PAYLOAD, mono=1_050_000)]),
                ["2 halmasuit started events; expected exactly one"],
            ),
            "two started, one after session_opened": (
                attended_files(extra=[halmasuit_line(STARTED_PAYLOAD, mono=2_100_000)]),
                ["2 halmasuit started events; expected exactly one"],
            ),
            "started after session_opened": (
                attended_files(drop={"started"}, extra=[halmasuit_line(STARTED_PAYLOAD, mono=2_100_000)]),
                ["halmasuit started after session_opened"],
            ),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_no_flash_stream_is_checked(self):
        frames = attended_frame_payloads()
        cases = {
            "frame with a nonzero clear_pixel_count": (
                attended_files(frames=[frames[0], {**frames[1], "clear_pixel_count": 5}, *frames[2:]]),
                ["clear_pixel_count != 0"],
            ),
            "degenerate frame": (
                attended_files(frames=[frames[0], {**frames[1], "degenerate": True}, *frames[2:]]),
                ["degenerate frame"],
            ),
            "no frames": (attended_files(frames=()), ["no frame_rendered after", "no frame_rendered events"]),
        }
        for label, (files, fragments) in cases.items():
            with self.subTest(label):
                self.assert_failures(files, fragments)

    def test_cli_runs_the_profile(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), attended_files())
            saved = run / "timeline.json"
            saved.write_text("original")
            code, out, _ = run_cli([str(run), "--expect", "attended-login", "--no-write"])
            self.assertEqual(saved.read_text(), "original")
        self.assertEqual(code, 0, out)
        self.assertIn("PASS attended-login", out)

    def test_cli_prints_each_failure_with_the_profile_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), attended_files(drop={"opened"}))
            code, out, _ = run_cli([str(run), "--expect", "attended-login"])
        self.assertEqual(code, 1)
        self.assertIn("FAIL attended-login: no session_opened", out)


class HandoffTest(unittest.TestCase):
    def test_gop_report_only_accepts_metadata_from_the_initrd_unit(self):
        message = "halmasuit-gop stage=entry width=800 height=600 elapsed_us=300 match=1 band=0 skip=0"
        skipped = message.replace("match=1", "match=0").replace("skip=0", "skip=1")
        diagnostic = skipped + " reason=ambiguous"
        out = self.report(attended_files(extra=[
            journal_line(message, unit="halmasuit-gop.service", mono=100),
            journal_line(diagnostic, unit="halmasuit-gop.service", mono=103),
            journal_line(skipped + " reason=other", unit="halmasuit-gop.service", mono=104),
            journal_line(message, unit="other.service", mono=101),
            journal_line(message + " extra", unit="halmasuit-gop.service", mono=102),
        ]))
        self.assertEqual(out.count(message), 1)
        self.assertIn(diagnostic, out)
        self.assertNotIn("reason=other", out)

    def test_greeter_cadence_uses_complete_windows_on_each_output_without_crc(self):
        def trace(name, detail, mono, **values):
            fields = {"message": detail, "connector": name, **values}
            target = "halmasuit" if detail == timeline.OUTPUT_BOUND else "halmasuit::drm"
            return journal_line(json.dumps({"target": target, "fields": fields}), unit=HALMASUIT_UNIT, mono=mono)

        def window(name, start, count, gap):
            return trace(name, timeline.CADENCE, start + 1_300_000, start_us=start,
                         flip_us=start + 1_200_000, intervals=count, max_gap_us=gap)

        lines = [
            halmasuit_line(PHASE_PAYLOAD, mono=100_000),
            trace("DP-1", timeline.OUTPUT_BOUND, 200_000),
            trace("DP-2", timeline.OUTPUT_BOUND, 210_000),
            halmasuit_line(FOREGROUND_PAYLOAD, mono=400_000),
            halmasuit_line(CLIENT_PAYLOAD, mono=600_000),
            window("DP-2", 500_000, 6, 200_000),  # overlaps overlay startup
            window("DP-1", 600_000, 144, 9_000),
            window("DP-1", 1_800_000, 72, 35_000),
            window("DP-2", 1_700_000, 72, 17_000),
        ]
        files = with_journal(complete_files(), lines)
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), files)
            code, out, err = run_cli([str(run), "--expect", "greeter-cadence", "--handoff"])
        self.assertEqual((code, err), (0, ""), out)
        self.assertIn("greeter DP-1 flips/s=90.00 measured_s=2.400 max_gap_ms=35.00", out)
        self.assertIn("greeter DP-2 flips/s=60.00 measured_s=1.200 max_gap_ms=17.00", out)
        self.assertTrue(production_failures(files))
        missing = build(with_journal(files, lines[:-1]))
        self.assertEqual(timeline.greeter_cadence(missing), ["no completed greeter flip window on DP-2"])
        sampled = build(with_journal(files, [*lines, crc_sample("card0", "42", 700_000, ROOTFS_UNIT)]))
        self.assertEqual(timeline.greeter_cadence(sampled), ["lab-crc ran during the timing experiment"])

    def test_cadence_rejects_early_greeter_even_if_overlay_arrives_late(self):
        def cue(name, stamp, pid=41):
            fields = {"message": "firmware dissolve " + name}
            return journal_line(json.dumps({"target": "halmasuit::drm", "fields": fields}),
                                unit=HALMASUIT_UNIT, mono=stamp, pid=pid)

        def spawn(stamp):
            return halmasuit_line({"event": "greeter_spawned", "pid": 50}, mono=stamp, pid=41)

        def failures(*extra):
            rows = [
                cue("ready", 10), cue("started", 20),
                halmasuit_line(CLIENT_PAYLOAD, mono=60, pid=41),
                *extra,
            ]
            report = timeline.greeter_cadence(build(with_journal(complete_files(), rows)))
            return [message for message in report if "dissolve" in message]

        done = cue("finished", 40)
        self.assertEqual(failures(done, spawn(50)), [])
        for early in (15, 30, 40):
            self.assertTrue(failures(done, spawn(early), spawn(55)))
        self.assertTrue(failures(spawn(50)))
        self.assertTrue(failures(done))
        self.assertTrue(failures(cue("finished", 40, pid=42), spawn(50)))
        self.assertTrue(failures(done, done, spawn(50)))
        self.assertTrue(failures(cue("timed out before greeter", 40), spawn(50)))

    def test_driver_and_camera_clocks_use_trusted_sources(self):
        driver = "nvidia-modeset: HS-DP event=mode_begin head=2 width=2560"
        pulse = json.dumps({"target": "halmasuit::drm", "fields": {
            "message": "camera sync", "connector": "DP-3", "visible": True, "flip_us": 220,
        }})
        doc = build(attended_files(extra=[
            journal_line(driver, transport="kernel", source=115, mono=600),
            journal_line(driver, mono=110),
            journal_line(pulse, unit=HALMASUIT_UNIT, mono=300, pid=77),
            journal_line(pulse, unit="other.service", mono=200),
        ]))
        markers = [e for e in doc["events"] if e["kind"] == "handoff"]
        self.assertEqual([(e["detail"], e["mono_us"]) for e in markers], [("mode_begin", 115), ("camera sync", 220)])
        self.assertEqual(markers[1]["fields"]["journal_us"], 300)
        self.assertEqual(markers[0]["fields"], {"head": "2", "width": "2560"})
        self.assertEqual(markers[1]["pid"], 77)
        self.assertIs(markers[1]["fields"]["visible"], True)

    def report(self, files, expected_code=0):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), files)
            saved = run / "timeline.json"
            saved.write_text("original")
            code, out, err = run_cli([str(run), "--expect", "attended-login", "--handoff", "--no-write"])
            self.assertEqual((code, err), (expected_code, ""), out)
            self.assertEqual(saved.read_text(), "original")
            return out

    # Selected kernel records from 20261227T000823Z. The first modeset
    # of the dual-output boot actually requested only API head zero.
    EDGES = ("sync_end_x=31 sync_end_y=4 blank_start_x=2671 blank_start_y=1477 "
             "blank_end_x=111 blank_end_y=37 hsync_polarity=0 vsync_polarity=1")
    FIRST_DP = [
        "firmware_head connector=8192 display=8192 head=0 dynamic=0 handoff=0",
        "modeset_begin gpu=0 sd=0 first_core=1 internal=0 owner_changed=1 requested_mask=1",
        "boot_head gpu=0 sd=0 head=0 vbios_dpys=8192 connector=8192 rm_id=8192",
        "armed_raster device=0 core_class=0xca7d head=0 connector_id=0x2000 display_id=0x2000 "
        "raster_width=2720 raster_height=1481 pixel_clock_hz_lo=241500000 pixel_clock_hz_hi=0 "
        "adj1000div1001=0 " + EDGES,
        "head_change gpu=0 sd=0 api_head=0 active=1 new_active=1 connector=8192 new_connector=8192 "
        "hw_mask=1 new_hw_mask=8",
        "proposed_mode gpu=0 sd=0 api_head=0 protocol=3 width=2560 height=1440 htotal=2750 "
        "vtotal=1480 pixel_khz=488400",
        "shutdown_reason gpu=0 sd=0 api_head=0 reason=dplib",
        "shutdown_stage gpu=0 sd=0 api_head=0 hw_mask=1 phase=incompatible",
    ]

    def dp_report(self, events):
        return self.report(attended_files(extra=[
            journal_line("nvidia-modeset: HS-DP event=" + row, transport="kernel", mono=1000 + i)
            for i, row in enumerate(events)
        ]))

    SST = ("sst_check connector=8192 sample=1 check=watermark ok=1 "
           "width=2560 height=1440 htotal=2720 vtotal=1481 pixel_khz=241500 "
           "bpc=8 depth=24 format=0 dsc=0 audio2=0 audio8=0 lanes=4 rate_10mbps=270 "
           "coding132=0 fec=0 enhanced=1 mst=0")
    KAPI = ("kapi_result display=8192 head=0 requested_mask=1 commit=0 width=2560 "
            "height=1440 htotal=2720 vtotal=1481 pixel_khz=241500 ioctl_ok=1 "
            "status=0 disp_status=0 head_status=0")

    def test_candidate_is_independent_of_modeset_result(self):
        rows = [self.SST, self.SST.replace("sample=1", "sample=2").replace("ok=1", "ok=0"),
                self.SST.replace("sample=1", "sample=64").replace("mbps=270", "mbps=540"),
                self.KAPI, self.KAPI.replace("commit=0", "commit=1").replace(" status=0", " status=2")]
        out = self.dp_report(rows)
        self.assertIn("SST candidate connector=8192 2560x1440@59.951", out)
        self.assertIn("4x2700Mbps", out)
        self.assertIn("pass=1 fail=1", out)
        self.assertIn("4x5400Mbps", out)
        self.assertIn("sample limit reached", out)
        self.assertIn("KMS validate display=8192", out)
        self.assertIn("result=accepted", out)
        self.assertIn("KMS commit display=8192", out)
        self.assertIn("result=rejected status=2", out)

    def test_missing_or_failed_validation_never_counts_as_acceptance(self):
        out = self.dp_report([self.KAPI.replace("ioctl_ok=1", "ioctl_ok=0"),
                              self.KAPI.replace(" status=0", ""),
                              self.SST.replace("ok=1", "ok=3"), self.SST.replace("lanes=4", "")])
        self.assertNotIn("result=accepted", out)
        self.assertIn("result=ioctl_failed", out)
        self.assertNotIn("SST candidate", out)
        self.assertIn("incomplete validation records=3", out)

    def test_boot_link_excludes_native_refresh_even_at_eight_bits(self):
        # Gnomon boot 313caa10. Precommit readback and the first proposal.
        link = "rm_link connector=8192 status=0 lanes=4 rate_10mbps=270 fec=0"
        rows = self.FIRST_DP.copy()
        rows[5] += " bpc=10 color_format=0 dsc_type=0 doublescan=0 yuv420_mode=0"
        out = self.dp_report([link, *rows])
        self.assertIn("payload_ceiling_mbps=8640 active_rgb_mbps=13271.040", out)
        self.assertIn("requested=exceeds rgb8=exceeds", out)
        faster = link.replace("=270", "=540")
        self.assertIn("requested=not_excluded rgb8=not_excluded", self.dp_report([faster, *rows]))
        # On ambiguous transports and compressed modes this bound is inapplicable.
        for bad in ([link, faster], [link.replace("=270", "=1000")], [],
                    [link.replace("status=0", "status=1")]):
            self.assertIn("boot DP payload=unknown", self.dp_report([*bad, *rows]))
        rows[5] = rows[5].replace("dsc_type=0", "dsc_type=3")
        self.assertIn("boot DP payload=unknown", self.dp_report([link, *rows]))

    def test_first_dp_commit_separates_inference_and_link_requests(self):
        out = self.dp_report(self.FIRST_DP + [
            "link_train_start connector=2048 reason=powerdown lanes=0 fake=0 skip_hw=0",
            "link_train_start connector=8192 reason=powerdown lanes=0 fake=0 skip_hw=0",
            "link_train_start connector=8192 reason=powerdown lanes=0 fake=1 skip_hw=0",
            "link_train_start connector=8192 reason=powerdown lanes=0 fake=0 skip_hw=1",
            "link_train_start connector=8192 reason=train lanes=4 fake=0 skip_hw=0",
            "update_commit gpu=0 sd=0 phase=main",
            "modeset_begin gpu=0 sd=0 first_core=0 requested_mask=2",
            "shutdown_reason gpu=0 sd=0 api_head=0 reason=ddc_partner",
            "link_train_start connector=8192 reason=powerdown lanes=0 fake=0 skip_hw=0",
        ])
        self.assertIn("cached_hz=59.951 proposed_hz=120.000 raster=different", out)
        self.assertIn("logged=dplib mask_implies=hw_remap", out)
        self.assertIn("powerdown_us=1009 train_us=1012 later_powerdown_us=1016", out)
        self.assertNotIn("logged=dplib,ddc_partner", out)

    def test_matched_raster_does_not_override_detach(self):
        rows = self.FIRST_DP.copy()
        rows[4] = rows[4].replace("new_hw_mask=8", "new_hw_mask=1")
        rows[5] = ("proposed_mode gpu=0 sd=0 api_head=0 protocol=3 width=2560 height=1440 "
                   "htotal=2720 vtotal=1481 pixel_khz=241500")
        self.assertIn("raster=unknown", self.dp_report(rows))
        rows[5] += " " + self.EDGES
        rows += [
            "head_detach gpu=0 sd=0 head=0 connector=8192 shadow_pixel_khz=0",
            "detach_end connector=8192 head=0 path=base last=1 keep_link=0 guessed=1",
        ]
        out = self.dp_report(rows)
        self.assertIn("detach_path=base guessed=1 keep_link=0", out)
        self.assertIn("raster=match", out)
        self.assertIn("logged=dplib mask_implies=none", out)
        self.assertIn(" powerdown_us=unknown", out)
        rows[5] = rows[5].replace("sync_end_x=31", "sync_end_x=32")
        self.assertIn("raster=different", self.dp_report(rows))

    def test_successful_transfer_can_still_retrain_during_secondary_validation(self):
        rows = self.FIRST_DP[:6]
        rows.insert(1, rows.pop(3))  # retained path reads the active raster before the update
        rows.insert(1, "live_sample connector=8192 publish=0 complete=1 ok=1")
        rows += [
            "update_commit gpu=0 sd=0 phase=main",
            "retain_end head=0 core=1 frame=1 transferred=1",
            "link_train_start connector=2048 reason=train lanes=4 fake=0 skip_hw=0",
            "link_train_start connector=8192 reason=assess lanes=4 fake=0 skip_hw=0",
            "link_train_start connector=8192 reason=train lanes=2 fake=0 skip_hw=1",
            "link_train_start connector=8192 reason=train lanes=2 fake=0 skip_hw=0",
        ]
        out = self.dp_report(rows)
        self.assertIn("cached_hz=59.951", out)
        self.assertIn("later_assess_us=1010 later_train_us=1012", out)
        self.assertIn("later_assess_us=unknown later_train_us=unknown", self.dp_report(rows[:10]))
        rows.insert(2, rows[2])
        self.assertIn("cached_hz=unknown", self.dp_report(rows))

    def test_rm_sample_and_delayed_powerdown_stay_in_their_own_windows(self):
        sample = "rm_link connector=8192 status=0 lanes=2 rate_10mbps=540 fec=0"
        rows = [sample, *self.FIRST_DP, "update_commit gpu=0 sd=0 phase=main",
                "link_train_start connector=8192 reason=powerdown lanes=0 fake=0 skip_hw=0",
                sample.replace("lanes=2", "lanes=4")]
        out = self.dp_report(rows)
        self.assertIn("precommit_rm_lanes=2 rate_10mbps=540", out)
        self.assertIn(" powerdown_us=unknown train_us=unknown later_powerdown_us=1010", out)
        rows.insert(1, sample.replace("status=0", "status=1"))
        self.assertIn("precommit_rm_lanes=unknown", self.dp_report(rows))

    def test_fractional_clock_and_high_word_are_not_rounded_to_a_match(self):
        rows = self.FIRST_DP.copy()
        rows[5] = ("proposed_mode gpu=0 sd=0 api_head=0 width=2560 height=1440 "
                   "htotal=2720 vtotal=1481 pixel_khz=241500 " + self.EDGES)
        rows[3] = rows[3].replace("adj1000div1001=0", "adj1000div1001=1")
        self.assertIn("cached_hz=59.891 proposed_hz=59.951 raster=different", self.dp_report(rows))
        rows[3] = self.FIRST_DP[3].replace("pixel_clock_hz_hi=0", "pixel_clock_hz_hi=1")
        self.assertIn("raster=different", self.dp_report(rows))

    def test_early_force_all_and_missing_or_ambiguous_data(self):
        rows = ["shutdown_force_all gpu=0 sd=0 requested_mask=15", *self.FIRST_DP]
        rows[2] = "modeset_begin gpu=0 sd=0 first_core=1 internal=1 owner_changed=0 requested_mask=15"
        rows[4] = rows[4].replace("pixel_clock_hz_lo=241500000", "pixel_clock_hz_lo=?")
        rows.insert(-1, "shutdown_reason gpu=0 sd=0 api_head=0 reason=hw_remap")
        out = self.dp_report(rows)
        self.assertIn("force_all_seen=1", out)
        self.assertIn("logged=dplib,hw_remap mask_implies=hw_remap", out)
        self.assertIn("cached_hz=unknown", out)
        self.assertIn("boot DP unresolved", self.dp_report([*rows, rows[3]]))

    def test_first_binding_per_connector_and_transition_times(self):
        def output(name, width, height, mono, unit=HALMASUIT_UNIT):
            fields = {
                "message": "DRM output: connector bound to dedicated CRTC",
                "connector": name, "mode_w": width, "mode_h": height, "mode_hz": 120,
            }
            return journal_line(json.dumps({"target": "halmasuit", "fields": fields}), unit=unit, mono=mono)

        out = self.report(attended_files(extra=[
            output("DP-1", 1024, 768, 1_020_000),
            output("DP-1", 2560, 1440, 1_010_000),
            output("DP-2", 1024, 768, 1_015_000),
            output("DP-3", 1024, 768, 1_005_000, unit="other.service"),
            halmasuit_line(PHASE_PAYLOAD, mono=1_050_000),
            halmasuit_line({"event": "phase_entered", "phase": "scanout_active"}, mono=1_310_000),
            crc_sample("card0", "42", 1_350_000, ROOTFS_UNIT),
        ]))
        self.assertIn("firmware 1024x768", out)
        self.assertIn("BGRT 1024x768 at (100, 200)", out)
        self.assertIn("DP-1 2560x1440 @ 120 Hz bound_us=1010000 resolution=different", out)
        self.assertIn("DP-2 1024x768 @ 120 Hz bound_us=1015000 resolution=same", out)
        self.assertEqual(out.count("DP-1"), 1)
        self.assertNotIn("DP-3", out)
        self.assertIn("first_frame_us=1300000", out)
        self.assertIn("first_frame_cpu_reset_us=4550123 anchor=fpdt.exitbootservice_end", out)
        self.assertIn("master_to_frame_us=250000", out)
        self.assertIn("scanout_active_us=1310000", out)
        self.assertIn("card0/crtc42 first_us=1350000", out)
        self.assertIn("open_to_foreground_us=20000", out)
        self.assertIn("shutdown_us=unknown", out)
        self.assertIn("PASS attended-login", out)

    def test_only_an_acknowledged_flip_proves_takeover(self):
        def trace(connector, message, mono, **fields):
            fields.update(connector=connector, message="DRM takeover: " + message)
            return journal_line(json.dumps({"target": "halmasuit", "fields": fields}),
                                unit=HALMASUIT_UNIT, mono=mono)

        probe = "tested routing without ALLOW_MODESET"
        out = self.report(attended_files(extra=[
            trace("DP-1", probe, 1_010_000, prior_w=2560, prior_h=1440, prior_hz=120,
                  route_ok=True, page_flip=True),
            trace("DP-2", probe, 1_011_000, prior_w=0, prior_h=0, prior_hz=0,
                  route_ok=False, page_flip=False),
            trace("DP-1", "inherited page flip completed", 1_320_000),
        ]))
        self.assertIn("KMS DP-1 prior=2560x1440 @ 120 Hz", out)
        self.assertIn("KMS DP-2 prior=unset", out)
        self.assertIn("KMS DP-1 inherited_flip_completed_us=1320000", out)
        self.assertNotIn("KMS DP-2 inherited_flip_completed_us", out)

    def test_dissolve_markers_are_distinct_from_scanout(self):
        def cue(target, event, mono):
            fields = {"message": "firmware dissolve " + event}
            return journal_line(json.dumps({"target": target, "fields": fields}),
                                unit=HALMASUIT_UNIT, mono=mono)

        out = self.report(attended_files(extra=[
            cue("halmasuit::wallpaper::dissolve", "started", 1_350_000),
            cue("halmasuit::drm", "finished", 3_360_000),
            cue("other", "started", 1_100_000),
            crc_sample("card0", "42", 2_350_000, INITRD_UNIT),
        ]))
        self.assertIn("dissolve_started_us=1350000", out)
        self.assertIn("dissolve_finished_us=3360000", out)
        self.assertIn("card0/crtc42 dissolve_records=1 longest_silence_us=1010000", out)
        self.assertEqual(out.count("dissolve_started_us"), 1)
        self.assertNotIn("inherited_flip_completed_us", out)

    def test_journal_only_and_shutdown_reason(self):
        shutdown = halmasuit_line({"event": "shutdown", "reason": "prepare_for_shutdown"}, mono=2_400_000)
        out = self.report({JOURNAL: journal_bytes(attended_lines(extra=[shutdown]))})
        self.assertIn("firmware unknown", out)
        self.assertIn("native unknown", out)
        self.assertIn("master_to_frame_us=unknown", out)
        self.assertIn("shutdown_us=2400000 reason=prepare_for_shutdown", out)
        self.assertIn("last_frame_us=2500000", out)
        self.assertIn("largest_journal_gap_us=400000 from_us=1300000 to_us=1700000", out)
        self.assertNotIn("first_frame_cpu_reset_us", out)

    def test_watcher_loss_and_abandoned_session_before_swap(self):
        watcher = {"target": "halmasuit", "fields": {"message": "login1-watcher: signal stream ended"}}
        out = self.report(attended_files(extra=[
            journal_line(json.dumps(watcher), unit=HALMASUIT_UNIT, mono=1_150_000),
            halmasuit_line(SESSION_OPENED_PAYLOAD, mono=1_400_000),
            halmasuit_line({"event": "session_ended"}, mono=1_500_000),
        ]))
        self.assertIn("watcher_ended_us=1150000", out)
        self.assertIn("shutdown_us=unknown", out)
        self.assertIn("open_to_foreground_us=20000", out)

    def test_missing_frames_keep_profile_failure(self):
        out = self.report(attended_files(frames=()), expected_code=1)
        self.assertIn("first_frame_us=unknown", out)
        self.assertIn("FAIL attended-login", out)


class CliTest(unittest.TestCase):
    def test_complete_run_exits_zero_and_writes_timeline(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), complete_files())
            code, out, _ = run_cli([str(run)])
            self.assertEqual(code, 0, out)
            self.assertIn("PASS", out)
            written = json.loads((run / "timeline.json").read_text())
        self.assertEqual(set(written), TIMELINE_KEYS)
        self.assertEqual(set(written["clock"]), CLOCK_KEYS)

    def test_explicit_expect_baseline_exits_zero(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), complete_files())
            code, _, _ = run_cli([str(run), "--expect", "baseline-greetd"])
        self.assertEqual(code, 0)

    def test_incomplete_run_exits_one_and_still_writes_timeline(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), without(complete_files(), f"{BGRT}/status"))
            code, out, _ = run_cli([str(run)])
            self.assertEqual(code, 1)
            self.assertIn("BGRT logo missing", out)
            self.assertTrue((run / "timeline.json").is_file())

    def test_sampler_restart_after_fatal_output_still_builds(self):
        restart = journal_line("start t=1300000", identifier="lab-crc", unit=ROOTFS_UNIT, mono=5)
        files = inserting_after(complete_files(), "t=1200000", sampler_fatal(FATAL_ERRNO, 1_250_000), restart)
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), files)
            code, out, _ = run_cli([str(run)])
            self.assertEqual(code, 0, out)
            self.assertIn("PASS", out)
            written = json.loads((run / "timeline.json").read_text())
        self.assertEqual(
            [start["unit"] for start in written["sampler_starts"]],
            [INITRD_UNIT, ROOTFS_UNIT],
        )

    def test_malformed_contract_line_exits_two(self):
        cases = {
            "sample token without =": journal_line(
                "sample card=card0 crtc=42 t=1200000 comp=00000001 rg=00000002 out=00000003 "
                "comp_sup=1 rg_sup=1 out_sup",
                identifier="lab-crc",
                unit=INITRD_UNIT,
            ),
            "sample without t": journal_line(
                "sample card=card0 crtc=42 comp=00000001 rg=00000002 out=00000003 "
                "comp_sup=1 rg_sup=1 out_sup=0",
                identifier="lab-crc",
                unit=INITRD_UNIT,
            ),
        }
        for label, line in cases.items():
            with self.subTest(label), tempfile.TemporaryDirectory() as tmp:
                run = write_run(Path(tmp), replacing_lines(complete_files(), "t=1200000", line))
                code, _, err = run_cli([str(run)])
                self.assertEqual(code, 2)
                self.assertIn("malformed run", err)

    def test_malformed_vkms_line_exits_two(self):
        cases = {
            "sample active not 0 or 1": "sample card=card1 crtc=72 t=1700000 crc=1a2b3c4d active=2",
            "sample crc not eight hex digits": "sample card=card1 crtc=72 t=1700000 crc=zz active=1",
            "sample without active": "sample card=card1 crtc=72 t=1700000 crc=1a2b3c4d",
            "sample without t": "sample card=card1 crtc=72 crc=1a2b3c4d active=1",
            "start with non-numeric t": "start t=soon",
            "error without errno": "error card=card1 crtc=72 t=1750000",
        }
        for label, message in cases.items():
            with self.subTest(label), tempfile.TemporaryDirectory() as tmp:
                files = with_journal(complete_files(), journal_of(complete_files()) + [vkms_line(message)])
                code, _, err = run_cli([str(write_run(Path(tmp), files))])
                self.assertEqual(code, 2)
                self.assertIn("malformed run", err)

    def test_unknown_profile_exits_two(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = write_run(Path(tmp), complete_files())
            code, _, err = run_cli([str(run), "--expect", "nope"])
        self.assertEqual(code, 2)
        self.assertIn("nope", err)

    def test_missing_run_directory_exits_two(self):
        with tempfile.TemporaryDirectory() as tmp:
            code, _, _ = run_cli([str(Path(tmp) / "absent")])
        self.assertEqual(code, 2)


EC2_RUN = Path(__file__).resolve().parent / "fixtures" / "synthetic-ec2-greeter"
EC2_FRAME_COUNT = 64
EC2_FIRST_FRAME_MONO_US = 1_600_000
EC2_FRAME_STEP_US = 500_000
EC2_GREETER_MONO_US = 2_996_000
EC2_SESSION_MONO_US = 10_100_000
EC2_SESSION_OPENED_MONO_US = 10_000_000
RECORDER_OUTPUT = "DP-1"
SECOND_OUTPUT = "DP-2"
THIRD_OUTPUT = "DP-3"
RECORDER_FIELDS = ("seq", "output", "mono_us", "width", "height", "format", "dropped")
RECORDER_INT_FIELDS = ("seq", "mono_us", "width", "height", "dropped")


def recorder_line(seq, *, output=RECORDER_OUTPUT, mono=None, dropped=0):
    if mono is None:
        mono = EC2_FIRST_FRAME_MONO_US + EC2_FRAME_STEP_US * seq
    return {
        "seq": seq,
        "output": output,
        "mono_us": mono,
        "width": 1920,
        "height": 1080,
        "format": "rgb8",
        "dropped": dropped,
    }


def ec2_lines(seqs=range(EC2_FRAME_COUNT), output=RECORDER_OUTPUT):
    return [recorder_line(seq, output=output) for seq in seqs]


def ec2_timeline():
    return timeline.build_timeline(EC2_RUN)


def drop_events(doc, predicate):
    doc["events"] = [event for event in doc["events"] if not predicate(event)]
    return doc


def is_frame_rendered(event):
    return event["kind"] == "halmasuit" and event["payload"].get("event") == "frame_rendered"


def is_greeter_foreground(event):
    return event["kind"] == "halmasuit" and event["payload"] == FOREGROUND_PAYLOAD


def with_session_foreground(doc, mono):
    doc["events"].append(
        {"kind": "halmasuit", "mono_us": mono, "pid": 1184, "detail": "session", "payload": SESSION_PAYLOAD}
    )
    return doc


def is_session_opened(event):
    return event["kind"] == "halmasuit" and event["payload"] == SESSION_OPENED_PAYLOAD


def is_session_first_frame(event):
    return event["kind"] == "halmasuit" and event["payload"] == SESSION_FIRST_FRAME_PAYLOAD


def with_session_opened(doc, mono=EC2_SESSION_OPENED_MONO_US):
    doc["events"].append(
        {
            "kind": "halmasuit",
            "mono_us": mono,
            "pid": 1184,
            "detail": "session_opened",
            "payload": SESSION_OPENED_PAYLOAD,
        }
    )
    return doc


def with_session_first_frame(doc):
    doc["events"].append(
        {
            "kind": "halmasuit",
            "mono_us": EC2_SESSION_MONO_US + EC2_FRAME_STEP_US,
            "pid": 1184,
            "detail": "session_client_first_frame",
            "payload": SESSION_FIRST_FRAME_PAYLOAD,
        }
    )
    return doc


def ec2_login_timeline():
    doc = with_session_first_frame(with_session_opened(ec2_timeline()))
    with_session_foreground(doc, EC2_SESSION_MONO_US + EC2_FRAME_STEP_US + 1)
    doc["events"].sort(key=lambda event: event["mono_us"])
    return doc


def with_superseded(doc, frame_id, pid=1184):
    doc["events"].append(
        {
            "kind": "halmasuit",
            "mono_us": EC2_FIRST_FRAME_MONO_US,
            "pid": pid,
            "detail": "frame_superseded",
            "payload": {"event": "frame_superseded", "frame_id": frame_id},
        }
    )
    return doc


def without_key(mapping, key):
    return {name: value for name, value in mapping.items() if name != key}


def malformed_recorder_lines():
    yield "not JSON", "{"
    yield "not an object", "[]"
    for field in RECORDER_INT_FIELDS:
        for value in (-1, True, 1.0, "1", None):
            yield f"{field}={value!r}", json.dumps(recorder_line(1) | {field: value})
    for value in (1, None):
        yield f"format={value!r}", json.dumps(recorder_line(1) | {"format": value})
    for value in ("", ".", "..", "a/b", "a\x00b", 7, None):
        yield f"output={value!r}", json.dumps(recorder_line(1) | {"output": value})
    for field in RECORDER_FIELDS:
        yield f"{field} missing", json.dumps(without_key(recorder_line(1), field))


class RecorderIndexReadTest(unittest.TestCase):
    def write_index(self, root, text):
        (root / timeline.RECORDER_INDEX_NAME).write_text(text, encoding="utf-8")

    def test_returns_lines_in_file_order(self):
        lines = [recorder_line(0), recorder_line(1, output=SECOND_OUTPUT)]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.write_index(root, "".join(json.dumps(line) + "\n" for line in lines))
            self.assertEqual(timeline.read_recorder_index(root), lines)

    def test_missing_index_raises_oserror(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(OSError):
                timeline.read_recorder_index(Path(tmp))

    def test_malformed_line_is_rejected_by_line_number(self):
        valid = json.dumps(recorder_line(0))
        for label, bad in malformed_recorder_lines():
            with self.subTest(label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.write_index(root, f"{valid}\n{bad}\n")
                with self.assertRaisesRegex(ValueError, "line 2"):
                    timeline.read_recorder_index(root)


class RecorderGreeterFramesTest(unittest.TestCase):
    def test_last_in_window_frame_per_output(self):
        doc = with_session_foreground(ec2_timeline(), EC2_SESSION_MONO_US)
        frames = ec2_lines() + ec2_lines(output=SECOND_OUTPUT)
        picked = timeline.greeter_frames(doc, frames)
        self.assertEqual(
            picked,
            {
                RECORDER_OUTPUT: recorder_line(16),
                SECOND_OUTPUT: recorder_line(16, output=SECOND_OUTPUT),
            },
        )

    def test_greeter_start_is_inclusive(self):
        doc = with_session_foreground(ec2_timeline(), EC2_SESSION_MONO_US)
        at_start = recorder_line(99, output=THIRD_OUTPUT, mono=EC2_GREETER_MONO_US)
        picked = timeline.greeter_frames(doc, ec2_lines() + [at_start])
        self.assertEqual(picked[THIRD_OUTPUT], at_start)

    def test_empty_without_greeter_foreground(self):
        doc = drop_events(ec2_timeline(), is_greeter_foreground)
        self.assertEqual(timeline.greeter_frames(doc, ec2_lines()), {})


class RecorderFailuresTest(unittest.TestCase):
    def test_matching_index_passes(self):
        failures = timeline.recorder_failures(ec2_timeline(), ec2_lines(), {RECORDER_OUTPUT: EC2_FRAME_COUNT})
        self.assertEqual(failures, [])

    def test_empty_index_reports_only_itself(self):
        failures = timeline.recorder_failures(ec2_timeline(), [], {})
        self.assertEqual(failures, ["recorder index holds no frames"])

    def test_first_frame_later_than_index_start_fails(self):
        failures = timeline.recorder_failures(
            ec2_timeline(), ec2_lines(range(1, EC2_FRAME_COUNT)), {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1}
        )
        self.assertEqual(
            failures,
            ["recorder index starts at 2100000 us, after the first frame_rendered from pid 1184 at 1600000 us"],
        )

    def test_first_frame_check_needs_a_frame_from_the_started_pid(self):
        doc = drop_events(ec2_timeline(), is_frame_rendered)
        failures = timeline.recorder_failures(
            doc, ec2_lines(range(1, EC2_FRAME_COUNT)), {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1}
        )
        self.assertEqual(
            failures,
            ["boot-to-greeter frames: 63 line(s) with no frame_rendered from the started pid, first DP-1 seq 1"],
        )

    def test_seq_gap_in_boot_window_fails(self):
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq != 10)
        failures = timeline.recorder_failures(ec2_timeline(), frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, ["boot-to-greeter frames: seq 10 missing"])

    def test_seq_gap_with_superseded_and_rendered_from_started_pid_passes(self):
        doc = with_superseded(ec2_timeline(), 10)
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq != 10)
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, [])

    def test_superseded_gap_run_passes_when_every_seq_is_superseded(self):
        doc = with_superseded(with_superseded(ec2_timeline(), 10), 11)
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq not in (10, 11))
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 2})
        self.assertEqual(failures, [])

    def test_gap_run_fails_on_the_seq_without_superseded(self):
        doc = with_superseded(with_superseded(ec2_timeline(), 10), 12)
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq not in (10, 11, 12))
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 3})
        self.assertEqual(failures, ["boot-to-greeter frames: seq 11 missing"])

    def test_superseded_gap_from_another_pid_fails(self):
        doc = with_superseded(ec2_timeline(), 10, pid=2000)
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq != 10)
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, ["boot-to-greeter frames: seq 10 missing"])

    def test_superseded_gap_without_frame_rendered_fails(self):
        doc = drop_events(
            with_superseded(ec2_timeline(), 10),
            lambda event: is_frame_rendered(event) and event["payload"].get("frame_id") == 10,
        )
        frames = ec2_lines(seq for seq in range(EC2_FRAME_COUNT) if seq != 10)
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, ["boot-to-greeter frames: seq 10 missing"])

    def test_superseded_gap_with_dropped_line_fails_only_on_dropped(self):
        doc = with_superseded(ec2_timeline(), 10)
        frames = [recorder_line(seq, dropped=1 if seq == 5 else 0) for seq in range(EC2_FRAME_COUNT) if seq != 10]
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, ["dropped frames in boot-to-greeter window: DP-1 (1 line(s))"])

    def test_index_seq_without_frame_rendered_fails(self):
        doc = drop_events(
            ec2_timeline(),
            lambda event: is_frame_rendered(event) and event["payload"].get("frame_id") == 5,
        )
        failures = timeline.recorder_failures(doc, ec2_lines(), {RECORDER_OUTPUT: EC2_FRAME_COUNT})
        self.assertEqual(
            failures,
            ["boot-to-greeter frames: 1 line(s) with no frame_rendered from the started pid, first DP-1 seq 5"],
        )

    def test_non_increasing_seq_within_output_fails(self):
        order = [0, 1, 2, 3, 4, 6, 5, *range(7, EC2_FRAME_COUNT)]
        failures = timeline.recorder_failures(ec2_timeline(), ec2_lines(order), {RECORDER_OUTPUT: EC2_FRAME_COUNT})
        self.assertEqual(
            failures,
            ["boot-to-greeter frames: 1 line(s) with seq not increasing per output, first DP-1 seq 5 after seq 6"],
        )

    def test_repeated_output_seq_pair_in_boot_window_fails(self):
        frames = ec2_lines() + [recorder_line(10)]
        failures = timeline.recorder_failures(ec2_timeline(), frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT + 1})
        self.assertEqual(
            failures,
            ["boot-to-greeter frames: 1 (output, seq) pair(s) repeated, first DP-1 seq 10"],
        )

    def test_dropped_line_in_boot_window_fails(self):
        frames = [recorder_line(seq, dropped=1 if seq == 5 else 0) for seq in range(EC2_FRAME_COUNT)]
        failures = timeline.recorder_failures(ec2_timeline(), frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT})
        self.assertEqual(failures, ["dropped frames in boot-to-greeter window: DP-1 (1 line(s))"])

    def test_lines_after_session_foreground_are_outside_the_boot_window(self):
        doc = with_session_foreground(ec2_timeline(), EC2_SESSION_MONO_US)
        frames = [
            recorder_line(seq, dropped=1 if seq == 20 else 0) for seq in range(EC2_FRAME_COUNT) if seq != 40
        ]
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(failures, [])

    def test_video_count_mismatch_fails(self):
        failures = timeline.recorder_failures(ec2_timeline(), ec2_lines(), {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1})
        self.assertEqual(
            failures,
            ["video frame count differs from index: DP-1 has 63 video frame(s) for 64 index line(s)"],
        )

    def test_missing_video_count_fails(self):
        failures = timeline.recorder_failures(ec2_timeline(), ec2_lines(), {})
        self.assertEqual(
            failures,
            ["video frame count differs from index: DP-1 has no video frame count for 64 index line(s)"],
        )

    def test_output_without_greeter_frame_fails(self):
        frames = ec2_lines() + ec2_lines(range(3), output=SECOND_OUTPUT)
        failures = timeline.recorder_failures(
            ec2_timeline(), frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 3}
        )
        self.assertEqual(failures, ["no frame in the greeter foreground window for output(s): DP-2"])

    def test_greeter_check_not_evaluated_without_greeter_foreground(self):
        doc = drop_events(ec2_timeline(), is_greeter_foreground)
        frames = ec2_lines() + ec2_lines(range(3), output=SECOND_OUTPUT)
        failures = timeline.recorder_failures(doc, frames, {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 3})
        self.assertEqual(failures, [])


def span_failure(*outputs):
    return (
        f"recorder index does not span session_opened at {EC2_SESSION_OPENED_MONO_US} us "
        f"on output(s): {', '.join(outputs)}"
    )


class EC2LoginProfileTest(unittest.TestCase):
    def test_complete_login_run_passes(self):
        self.assertEqual(timeline.PROFILES["ec2-login"](ec2_login_timeline()), [])

    def test_session_events_are_required(self):
        cases = {
            "session_opened missing": (
                drop_events(ec2_login_timeline(), is_session_opened),
                ["no session_opened before session foreground"],
            ),
            "session_client_first_frame missing": (
                drop_events(ec2_login_timeline(), is_session_first_frame),
                ["no session_client_first_frame before session foreground"],
            ),
        }
        for label, (doc, expected) in cases.items():
            with self.subTest(label):
                self.assertEqual(timeline.PROFILES["ec2-login"](doc), expected)

    def test_second_started_fails(self):
        doc = ec2_login_timeline()
        doc["events"].append(
            {
                "kind": "halmasuit",
                "mono_us": 1_050_000,
                "pid": 1184,
                "detail": "started",
                "payload": STARTED_PAYLOAD,
            }
        )
        self.assertEqual(
            timeline.PROFILES["ec2-login"](doc),
            ["2 halmasuit started events; expected exactly one"],
        )


class LoginRecorderFailuresTest(unittest.TestCase):
    def test_index_spanning_session_opened_on_every_output_passes(self):
        frames = ec2_lines() + ec2_lines(output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: EC2_FRAME_COUNT}
        failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, video)
        self.assertEqual(failures, [])

    def test_recording_stops_between_session_open_and_swap(self):
        frames = ec2_lines(range(18))
        # Same greeter buffer, presented either before or just after the swap.
        for when in (frames[-1]["mono_us"], EC2_SESSION_MONO_US + 1_000_000):
            frames[-1]["mono_us"] = when
            failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, {RECORDER_OUTPUT: len(frames)})
            self.assertEqual(failures, [f"{RECORDER_OUTPUT} has no recorded frame after session foreground"])

    def test_output_wholly_before_session_opened_fails(self):
        frames = ec2_lines() + ec2_lines(range(4), output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 4}
        failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, video)
        self.assertEqual(failures, [span_failure(SECOND_OUTPUT)])

    def test_output_wholly_after_session_opened_fails(self):
        frames = ec2_lines() + ec2_lines(range(20, 24), output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 4}
        failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, video)
        self.assertEqual(failures, [
            f"no frame in the greeter foreground window for output(s): {SECOND_OUTPUT}",
            span_failure(SECOND_OUTPUT),
        ])

    def test_failure_names_every_output_that_does_not_span(self):
        frames = (
            ec2_lines()
            + ec2_lines(range(20, 24), output=SECOND_OUTPUT)
            + ec2_lines(range(4), output=THIRD_OUTPUT)
        )
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 4, THIRD_OUTPUT: 4}
        failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, video)
        self.assertEqual(failures, [
            f"no frame in the greeter foreground window for output(s): {SECOND_OUTPUT}",
            span_failure(SECOND_OUTPUT, THIRD_OUTPUT),
        ])

    def test_recorder_failures_are_included(self):
        frames = ec2_lines() + ec2_lines(range(4), output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT - 1, SECOND_OUTPUT: 4}
        failures = timeline.login_recorder_failures(ec2_login_timeline(), frames, video)
        self.assertEqual(
            failures,
            [
                "video frame count differs from index: DP-1 has 63 video frame(s) for 64 index line(s)",
                span_failure(SECOND_OUTPUT),
            ],
        )

    def test_no_span_without_a_timed_session_opened(self):
        frames = ec2_lines() + ec2_lines(range(4), output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 4}
        untimed = with_session_opened(drop_events(ec2_timeline(), is_session_opened), mono=None)
        cases = {
            "session_opened missing": drop_events(ec2_timeline(), is_session_opened),
            "session_opened without a monotonic time": untimed,
        }
        for label, doc in cases.items():
            with self.subTest(label):
                self.assertEqual(timeline.login_recorder_failures(doc, frames, video), [])

    def test_span_point_is_the_first_timed_session_opened(self):
        doc = with_session_opened(ec2_login_timeline(), mono=20_000_000)
        frames = ec2_lines() + ec2_lines(range(4), output=SECOND_OUTPUT)
        video = {RECORDER_OUTPUT: EC2_FRAME_COUNT, SECOND_OUTPUT: 4}
        failures = timeline.login_recorder_failures(doc, frames, video)
        self.assertEqual(failures, [span_failure(SECOND_OUTPUT)])


if __name__ == "__main__":
    unittest.main()
