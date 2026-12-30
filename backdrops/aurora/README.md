# Aurora

Look straight up through the northern lights. A violet glow curls
around a patch of stars at boot. Two veils of light turn in opposite
directions. At sign-in a wave travels around the opening, pulling
the ribbons out to the edges of the screen. Lock draws them in again.
The sky keeps moving gently between cues.

Run these commands from the repository root.

```sh
halmasuit backdrop validate backdrops/aurora
halmasuit backdrop preview backdrops/aurora
halmasuit backdrop render backdrops/aurora aurora.png --size 1152x648 --heads 1 --ms 3400
```

Use `--heads 2` for a panorama. The sky spans the entire desktop.
Keep `wallpaper.json` and `main.glsl` together when copying the backdrop.
The [event tracks](../../design/wallpaper-events.md) in the manifest
control the radius (`uAperture`), light and color (`uCurrent`), and
the outward wave (`uRelease`). Each runs from 0 to 1.

Original shader and choreography by the Halmasuit contributors.
Available under [MIT](../../LICENSE-MIT) or
[Apache-2.0](../../LICENSE-APACHE), at your option.
