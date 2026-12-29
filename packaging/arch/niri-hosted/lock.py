"""Apply nix/niri-hosted.nix's direct edges and use the private patched Smithay."""
import sys
import tomllib
from pathlib import Path

rev = sys.argv[1]
lock = Path("Cargo.lock")
manifest = Path("Cargo.toml")
packages = tomllib.loads(lock.read_text())["package"]
if not any(p["name"] == "winit-wayland" and p["version"] == "0.31.0-beta.3" for p in packages):
    raise SystemExit("Recheck Smithay button numbering before changing Winit")

source = 'https://github.com/Smithay/smithay.git'
git = f'git = "{source}"\nrev = "{rev}"'
text = manifest.read_text()
if text.count(git) != 2:
    raise SystemExit("Unexpected Smithay pin")
for suffix in ("", "/smithay-drm-extras"):
    text = text.replace(git, f'path = "../smithay-{rev}{suffix}"', 1)
manifest.write_text(text)
edges = ' "tracy-client",\n "wayland-backend",\n "wayland-client",'
text = lock.read_text()
if text.count(edges) != 1:
    raise SystemExit("Unexpected Niri lockfile")
text = text.replace(edges, edges + '\n "wayland-egl",\n "wayland-protocols",')
lock.write_text(text.replace(f'source = "git+{source}?rev={rev}#{rev}"\n', ""))
