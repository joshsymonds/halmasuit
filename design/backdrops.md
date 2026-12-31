# Make a Halmasuit backdrop

For Hexrain, see [editing shader controls and phase targets](studio/README.md).

You can design a backdrop in a regular Wayland window. The creator tools
run as your desktop user. They need no greeter, login, disk unlock or
change to your system configuration. Start with shaders you trust. Both
preview and validation compile GLSL on your machine.

## Paint your first scene

On a Linux machine with Nix and flakes enabled, open a shell with the
creator build. From a checkout use `nix shell .#halmasuit-backdrop`.

```sh
nix shell github:joshsymonds/halmasuit#halmasuit-backdrop
halmasuit backdrop new tideline
halmasuit backdrop validate tideline
halmasuit backdrop preview tideline
```

The template draws an amber horizon over teal water. Open
`tideline/main.glsl` and change the color of the horizon. Save and watch
the preview. In `tideline/wallpaper.json`, change the desktop target's
`duration_ms` to 2000. Jump to the desktop cue and play the transition.

| Control | Action |
| --- | --- |
| Space | Play or pause |
| Drag the timeline | Seek forward or backward |
| Left and right arrows | Step by 100 ms |
| 1 through 7 | Jump to a cue |
| H and S | Cycle monitor counts and per-monitor sizes |
| R | Reload the files |
| Esc | Close the preview |

The 12.5 second replay places cues at fixed times so you can reproduce
a particular moment. Real actions happen in any order and at different
speeds. A user can lock the desktop halfway through a sunrise.

| Key | Time | Cue |
| --- | ---: | --- |
| 1 | 0 s | `halmasuit.visual.boot` |
| 2 | 1 s | `halmasuit.luks.prompt` |
| 3 | 2 s | `halmasuit.visual.greeter` |
| 4 | 4 s | `halmasuit.visual.desktop` |
| 5 | 7 s | `halmasuit.visual.locked` |
| 6 | 8.5 s | `halmasuit.visual.desktop` |
| 7 | 10.5 s | `halmasuit.visual.shutdown` |

To share a still or check a panorama without opening a window, render
a PNG. This draws two 1280 × 720 outputs at 4.6 seconds in one image.

```sh
halmasuit backdrop render tideline panorama.png --size 1280x720 --heads 2 --ms 4600
```

## How the files work together

A backdrop pairs a GLSL ES 1.00 fragment shader with a JSON manifest.
Try replacing the contents of `main.glsl` with this short gradient.
It uses the template's existing `uLight` track.

```glsl
uniform float uLight;

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 uv = pixel / iResolution.xy;
    vec3 ink = vec3(0.035, 0.04, 0.12);
    vec3 amber = vec3(0.98, 0.52, 0.23);
    float dawn = smoothstep(0.0, 1.0, uLight);
    color = vec4(mix(ink, amber, dawn * (1.0 - uv.y)) * uLight, 1.0);
}
```

Halmasuit provides `main`, `iResolution` and `iTime`. The pixel
coordinate starts at the lower left of the **whole desktop**. Divide
by the canvas height to keep circles round on wide layouts. Keep
important detail away from the middle of the login panel.

In `wallpaper.json`, each target changes the uniform from its current
value. This example works even on machines that skip disk unlock.

```json
{
  "type": "shader",
  "source": "main.glsl",
  "uniforms": {
    "uLight": {
      "kind": "event_track",
      "initial": 0.0,
      "targets": {
        "halmasuit.visual.boot": { "value": 0.2, "duration_ms": 700 },
        "halmasuit.visual.greeter": { "value": 0.55, "duration_ms": 600 },
        "halmasuit.visual.desktop": { "value": 1.0, "duration_ms": 1200 },
        "halmasuit.visual.locked": { "value": 0.35, "duration_ms": 500 },
        "halmasuit.visual.shutdown": { "value": 0.0, "duration_ms": 1200 }
      }
    }
  }
}
```

See [wallpaper events](wallpaper-events.md) for delayed targets, event
timestamps, fullscreen cues and lifecycle timing. Study [Hanami](../backdrops/hanami/)
for growth that persists across lock and unlock, [Horizon](../backdrops/horizon/)
for intermittent motion on a continuous clock, and [Aurora](../backdrops/aurora/)
for a wave that travels across several displays. [Hexrain](hexrain/) uses a dedicated multipass renderer.

## Use it on NixOS

With the [continuity profile](getting-started.md) already configured,
add one of the following modules to the host's `modules` list in the
flake output where `halmasuit` is in scope.

```nix
{ services.halmasuit.wallpaper = halmasuit.lib.backdrops.hanami; }
```

Use `horizon` for the lake or `aurora` for northern lights. For your own
backdrop, put the directory beside the flake and add both files to Git.

```nix
{ services.halmasuit.wallpaper = halmasuit.lib.loadBackdrop ./tideline; }
```

Validate your work first. Follow the [boot and rollback procedure](getting-started.md)
and keep the last working generation. Removing the override restores
Hexrain. System backdrops run in the renderer's graphics context even
before login. Review the source before installing a third-party backdrop.

## Share your work

Include the two editable files, a README with the license and credits,
and a representative preview time. Try one and two heads, portrait,
and a lock during a transition. Compare render times on the same
renderer and layout. A 60 Hz desktop has about 16.7 ms for the entire
frame, including the rest of the desktop. Preview timings alone cannot
predict a real login.

Post a study in [Show and tell](https://github.com/joshsymonds/halmasuit/discussions/categories/show-and-tell)
or follow the [contribution guide](../CONTRIBUTING.md) to propose a gallery entry.
