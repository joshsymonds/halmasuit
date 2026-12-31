"""The pre-journeys Studio project, also usable without Pillow under Sway."""

import json


def legacy_project(root):
    path = root / "seven-cues.json"
    phases = [
        dict(cue=cue, start_ms=ms, type="shader", source="hexrain", effect="auto",
             ms=800, a="#152f59", b="#f5ad63")
        for cue, ms in zip(
            ("Boot", "LUKS", "Greeter", "Desktop", "Lock", "Unlock", "Shutdown"),
            (0, 3000, 5000, 8000, 13000, 16000, 19500), strict=True,
        )
    ]
    path.write_text(json.dumps(dict(
        format="halmasuit-studio-draft", version=1, nativeTurns=True, phases=phases,
        assets={}, controls={"hexrain": dict(base={}, phases={})},
    )))
    return path
