# Hexrain transitions

Halmasuit starts the boot turn at its first redraw. A mapped system greeter
selects the graphite wall. The first authenticated desktop frame switches
to the ordinary palette. Shutdown runs the same sequence backwards and holds
black. Each event retargets the current motion. None delays input, login or
power-off. All heads share the animation clock and the same virtual canvas.
The DMS panel elevation is disabled in Halmasuit.

Hosted Niri changes its root title on confirmed lock and unlock. Halmasuit
uses that title only to select wallpaper material on the active desktop.
The title comes from the client and cannot authorize a lock, unlock, input
change or foreground switch. Other clients keep the desktop palette during
their own internal locks unless they also provide an appearance cue.

The stage coordinate runs from 0 (black) through 1 (blue) and 2 (graphite)
to 3 (desktop). Each unit turns the tiles 180 degrees. The cell pass sets
the tile orientation and bounds. A stable hash of each tile’s canvas position
picks its start time and symmetry axis. A normal flip lasts 1.6 seconds,
with starts spread across the first 62% and each turn taking the remaining
38% (608 ms). Shutdown uses half those durations. The final pass shades the
face hit by each ray, with light coming through the space between tiles.

## Offline preview

In the Nix development shell with the host flake in ~/nix-config, run
from the repository root. The video encoder needs FFmpeg with libx264.

```sh
cargo build --release --locked -p halmasuit --features preview --bin halmasuit
export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
# Optional hardware rendering on a local render node
export HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128
bundle=$(just hexrain-bundle)
target/release/halmasuit --preview --wallpaper "$bundle" /tmp/turn.png 960x1080 2 8500 2.52
python3 -B design/hexrain/render.py target/release/halmasuit "$bundle" target/hexrain-study
python3 -m http.server --bind 127.0.0.1 --directory target/hexrain-study 8080
```

The still arguments are head geometry, head count, scene time in milliseconds
and optional stage (defaults to 3). The two videos use the same shaders.
Both use the production turn speeds with simulated events. Default relocks
before power-off. Direct shuts down from the desktop. Actual monitor resync
and power loss can hide part of the first and last turns.
