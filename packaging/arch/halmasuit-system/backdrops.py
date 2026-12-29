"""Install editable examples verbatim and derive renderer manifests."""
import json
import shutil
import sys
from pathlib import Path

root, dest = map(Path, sys.argv[1:])
for project in sorted(root.glob("*/wallpaper.json")):
    manifest = json.loads(project.read_text())
    if manifest.get("type") != "shader" or manifest.get("source") != "main.glsl":
        raise SystemExit(f"Unexpected backdrop format in {project}")
    directory = Path("usr/share/halmasuit/backdrops") / project.parent.name
    target = dest / directory
    target.mkdir(parents=True)
    for name in ("wallpaper.json", "main.glsl", "README.md"):
        shutil.copyfile(project.with_name(name), target / name)
    manifest["source"] = f"/{directory}/main.glsl"
    (target / "runtime.json").write_text(json.dumps(manifest, indent=2) + "\n")
