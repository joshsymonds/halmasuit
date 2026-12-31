# Hexrain transitions

Hexrain uses the same [wallpaper events](../wallpaper-events.md) as
custom shaders and video. Live scanout starts halfway through the blue boot
turn so the first frame has visible tiles even without a firmware overlay.
The end of initrd boot selects graphite. Mapping the greeter also selects
graphite if that signal was missed. Enter, a hidden prompt and a rejected
passphrase have no effect on the animation. Opening the session
starts the turn to Satin while the desktop prepares its first frame.
Logout returns to the graphite greeter. Shutdown closes directly to black. Each cue retargets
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
picks its symmetry axis and weight. A normal flip lasts three seconds.

The blue-to-graphite turn starts at the passphrase field, 26.5 pixels below
the center of a single display. Spanning layouts use one origin on the whole
canvas. Distance schedules the moment each tile turns edge-on, with up to
30 ms of jitter. Individual turns take 0.72 to 0.99 seconds. On long canvases
the variation shrinks so the far side turns before the nearest corner. Gold catches
the bevels and shines through the gaps as they open. Other stages retain
their scattered timing and 0.90 to 1.74 second turns.

Desktop shutdown plays the sign-in turn backward in 1.8 seconds. Each tile
keeps its axis and relative timing. The same reflections and shafts of light
are visible as it turns, with black in place of graphite. From other phases,
including interrupted turns, tiles use the same schedule to close from their
current angles. An explicit shutdown stage track overrides this motion.

`lib.mkHexrain` compiles the [Hexrain sources](../../hexrain/) in this
checkout. Run `just hexrain-bundle` to build the default bundle.
Run `just test-hexrain-wave` in the development shell to check both
desktop variants with GL transform feedback. It samples the wave on six
canvas shapes and checks face and rim coverage through a half turn.
To check the Mesa software path too, run `LIBGL_ALWAYS_SOFTWARE=1 just test-hexrain-wave`.

The moving tiles reveal light from the next face. A shared pass computes
bloom and occasional shafts at one quarter of the canvas width and height.
Each sample uses eight rays for the halo and eight steps per shaft. A
2 × 3 group of samples covers the original 48-point halo spiral.
Bilinear filtering blends nearby samples without using a previous frame.

By default during a turn the color pass shades half the width and height of each
output, rounding up. The shader maps those samples onto the native
viewport. Cells, lights and the flip origin stay in canvas coordinates.
The cell pass projects the real slab and
adds the filter radius to its neighbour bounds in screen pixels.

The color shader projects the front face and the complete slab along
the view ray. A smooth filter spans 0.95 sample pitches on either side
of each outline. The difference between the two coverages gives the
visible side wall, even when it is thinner than a pixel. Both visible
surfaces get their own material, so changing which one covers more
than half a pixel cannot swap in an approximate color. Each pixel
still uses a single eye ray and at most two shaded surfaces.

Smithay scales the wallpaper in the existing composite, including for
hosted wallpaper exports. Client surfaces stay at native resolution.
Moving edges can look softer and shafts can show more grain. Each head
keeps both color targets for reuse. Integer stages and bundles whose
color program lacks `turnPitch` use native resolution. See the
[GPU measurements](../../tests/hw/wallpaper-profile.md#reduced-color-pass-on-vermissian).

The desktop bundle declares `shader.scatterPitch` in canvas pixels. Both
programs use the same pitch and round up at the far edge. Older bundles
omit it and keep their original two-pixel blocks. Older renderers leave
the uniform at zero, which the new shaders interpret as two pixels.

At rest the renderer skips the bloom pass. The desktop also uses a
separate program compiled from the same source with the stage fixed at 3.
Josh Symonds created Hexrain. The [shared compiler](../../hexrain/compile-hexrain)
builds the desktop, Android and Qt variants from the same source.
Both desktop variants scatter across one canvas. The Qt and Android
builds use each surface’s oriented coordinates.

## Native turn detail

On desktops with enough GPU headroom, use the native bundle on every
display. This keeps the tile silhouettes, bevels and both materials at
full resolution throughout the turn, including the first moving frame.
The lower resolution bloom and light shafts are shared by both bundles.

```nix
services.halmasuit.wallpaper = {
  type = "hexrain";
  source = inputs.halmasuit.lib.mkHexrain {
    nativeTurns = true;
  };
};
```

Both profiles retain one sample per viewport until the clock advances.
When a hosted session requests the same sample, Halmasuit processes
the ready displays first, then copies the cached texture into the
subscriber's separate target. This preserves the original sampling time
and the foreground authorization check. See the
[turn measurements](../../tests/hw/wallpaper-profile.md#comparing-login-turns-on-gnomon).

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
