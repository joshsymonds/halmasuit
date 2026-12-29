# Hexrain transitions

Hexrain uses the same [wallpaper events](../wallpaper-events.md) as
custom shaders and video. The first redraw starts the boot turn. As boot
ends or the greeter appears, the tiles turn graphite. Opening the session
starts the turn to Satin while the desktop prepares its first frame.
Shutdown reverses the sequence and holds black. Each cue retargets
the current motion. None delays input, login or power-off. All heads
share the animation clock and the same virtual canvas.
The DMS panel elevation is disabled in Halmasuit.

Hosted Niri changes its root title on confirmed lock and unlock. Halmasuit
uses that title only to select wallpaper material on the active desktop.
The title comes from the client and cannot authorize a lock, unlock, input
change or foreground switch. Other clients keep the desktop palette during
their own internal locks unless they also provide an appearance cue.

The stage coordinate runs from 0 (black) through 1 (blue) and 2 (graphite)
to 3 (desktop). Each unit turns the tiles 180 degrees. The cell pass sets
the tile orientation and bounds. A stable hash of each tile’s canvas position
picks its start time and symmetry axis across the whole field. A normal
flip lasts three seconds. Thicker tiles move more slowly, with individual
turns lasting 0.90 to 1.74 seconds. Shutdown halves those times.

The moving tiles reveal light from the next face. A shared pass computes
bloom and occasional shafts at half width and height across the canvas.
The final pass shades geometry, direct light and edges at full resolution.
At rest the renderer skips the bloom pass. The desktop also uses a
separate program compiled from the same source with the stage fixed at 3.
DMS owns the Satin material, scene and build script in
`quickshell/Shaders`. Halmasuit and Shrike use the same pinned DMS
revision. The `halmasuit` build scatters across one desktop canvas.
The `qt` and `android` builds use each surface’s oriented coordinates.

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
