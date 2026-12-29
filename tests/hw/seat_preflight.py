#!/usr/bin/env python3
"""Read-only snapshot for the attended check in design/seat-topology.md.

Run without arguments to list kernel nodes, port identities and capture state.
Read udev symlink metadata without opening any device. If links are hidden,
supply observed links as --link LINK=TARGET, for example
--link /dev/snd/by-id/usb-Example-00=../controlC2. This lists the
corresponding microphoneDevice values with their capture indices.

Repeat with --camera and/or --microphone set to the configured paths. Pass
the original --camera-port or --microphone-port to detect a changed location
or index after replug. Another unit can occupy the same port.
--expect-closed requires observed closure for each selected input.
Camera state covers only the supplied seat-camera PID's video descriptors.
This snapshot cannot establish format support, consent or isolation.
"""

import argparse
import re
import sys
from pathlib import Path


def link_map(pairs):
    links = {}
    for pair in pairs:
        link, _, target = pair.partition("=")
        match = re.fullmatch(r"/dev/(v4l|snd)/by-(?:id|path)/([A-Za-z0-9_.:+-]+)", link)
        if not match or match[2] in (".", "..") or link in links:
            raise ValueError(f"invalid or repeated link {link!r}")
        if match[1] == "v4l":
            prefix, relative = "/dev/video", "../../video"
        else:
            prefix, relative = "/dev/snd/controlC", "../controlC"
        if target.startswith(relative):
            target = prefix + target.removeprefix(relative)
        if not re.fullmatch(prefix + r"(0|[1-9][0-9]*)", target):
            raise ValueError(f"invalid target for {link}")
        links[link] = target
    return links


def discover_links(root):
    # Never follow an alias to a device. Only accept the same canonical
    # targets as explicit mappings. Ignore unrelated ALSA links.
    for kind in ("v4l", "snd"):
        for directory in ("by-id", "by-path"):
            for entry in sorted((root / "dev" / kind / directory).glob("*")):
                try:
                    target = entry.readlink()
                except OSError:
                    continue
                try:
                    yield from link_map([f"/{entry.relative_to(root)}={target}"]).items()
                except ValueError:
                    continue


def camera_state(proc, pid):
    if pid is None:
        return "unknown"
    process = proc / str(pid)
    try:
        if "0::/system.slice/seat-camera.service" not in (process / "cgroup").read_text().splitlines():
            return "unknown"
        targets = [str(fd.readlink()) for fd in (process / "fd").iterdir()]
    except OSError:
        return "unknown"
    video = [t for t in targets if re.fullmatch(r"/dev/video[0-9]+( \(deleted\))?", t)]
    if not targets:
        return "unknown"
    return ", ".join(video) or "closed"


def pcm_state(path):
    try:
        text = path.read_text().strip()
    except OSError:
        return "unknown"
    if text == "closed":
        return "closed"
    match = re.match(r"state:\s+([A-Z_]+)\b", text)
    return match[1] if match else "unknown"


def cameras(root, links, pid):
    video = camera_state(root / "proc", pid)
    for camera in sorted((root / "sys/class/video4linux").glob("video[0-9]*")):
        node = f"/dev/{camera.name}"
        index = (camera / "index").read_text().strip()
        name = (camera / "name").read_text().strip()
        aliases = [link for link, target in links.items() if target == node]
        for link in aliases:
            suffix = re.search(r"-video-index([0-9]+)$", link)
            if suffix and suffix[1] != index:
                raise ValueError(f"{link} disagrees with {node} index {index}")
        yield camera, name, f"video-index{index}", [node, *aliases], [video]


def microphones(root, links):
    pcm = root / "proc/asound/pcm"
    if not pcm.exists():
        return
    for line in pcm.read_text().splitlines():
        match = re.fullmatch(r"(\d+)-(\d+):.*:\s*capture (\d+)\s*", line)
        if not match:
            continue
        card, device, count = map(int, match.groups())
        sound = root / f"sys/class/sound/card{card}"
        name = (sound / "id").read_text().strip()
        node = f"/dev/snd/pcmC{card}D{device}c"
        control = f"/dev/snd/controlC{card}"
        aliases = [f"{link}:{device}" for link, target in links.items() if target == control]
        capture = pcm.parent / f"card{card}/pcm{device}c"
        states = [pcm_state(capture / f"sub{i}/status") for i in range(count)]
        yield sound, name, f"pcm{device}c", [node, *aliases], states


def report(root, kind, devices, selected, expected_port, expect_closed):
    found = False
    for entry, name, index, paths, states in devices:
        if selected is not None and selected not in paths:
            continue
        port = (entry / "device").resolve(strict=True).relative_to(root / "sys/devices")
        identity = f"{port}/{index}"
        label = "provider video fds" if kind == "camera" else "substreams"
        print(f"{kind} {paths[0]} {name!r} port={identity} {label}={','.join(states)}")
        for alias in paths[1:]:
            print(f"  {kind}Device (link) = {alias}")
        if expected_port is not None and expected_port != identity:
            raise ValueError(f"{kind} port or index changed")
        if expect_closed and set(states) != {"closed"}:
            raise ValueError(f"{kind} closure unconfirmed")
        found = True
    if selected is not None and not found:
        raise ValueError(f"no {kind} match for {selected!r}. Check --link mappings")
    return found


def main(argv=None, *, root=Path("/")):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--link", action="append", default=[], metavar="LINK=TARGET")
    parser.add_argument("--camera", help="cameraDevice")
    parser.add_argument("--microphone", help="microphoneDevice")
    parser.add_argument("--camera-port")
    parser.add_argument("--microphone-port")
    parser.add_argument("--camera-pid", type=int, help="seat-camera.service main PID, if visible")
    parser.add_argument("--expect-closed", action="store_true")
    args = parser.parse_args(argv)
    discover = args.camera is None and args.microphone is None
    if args.expect_closed and discover:
        parser.error("--expect-closed needs --camera or --microphone")
    found = False
    try:
        links = dict(discover_links(root))
        for alias, target in link_map(args.link).items():
            if alias in links and links[alias] != target:
                raise ValueError(f"{alias} disagrees with the observed link")
            links[alias] = target
        for kind, devices, selected, port in (
            ("camera", cameras(root, links, args.camera_pid), args.camera, args.camera_port),
            ("microphone", microphones(root, links), args.microphone, args.microphone_port),
        ):
            if port is not None and selected is None:
                parser.error(f"--{kind}-port needs --{kind}")
            if discover or selected is not None:
                found |= report(root, kind, devices, selected, port, args.expect_closed)
        if not found:
            raise ValueError("no video nodes or capture PCMs found")
        return 0
    except (OSError, ValueError) as error:
        print(f"Preflight incomplete ({error})", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
