# Aurora

Two curtains of northern light drift across a field of stars.
The far curtain stays violet while the nearer one turns green.
At sign-in a wave lifts the nearer curtain from left to right.
The colors cool at lock, and wind keeps the folds moving.

Run these commands from the repository root.

```sh
halmasuit backdrop validate backdrops/aurora
halmasuit backdrop preview backdrops/aurora
halmasuit backdrop render backdrops/aurora aurora.png --size 1152x648 --heads 1 --ms 3400
```

Use `--heads 2` for a panorama. The sky spans the entire desktop.
Keep `wallpaper.json` and `main.glsl` together when copying the backdrop.
The [event tracks](../../design/wallpaper-events.md) in the manifest
control the lift (`uAperture`), light and color (`uCurrent`), and
the traveling wave (`uRelease`). Each runs from 0 to 1.

Original shader and choreography by the Halmasuit contributors.
Available under [MIT](../../LICENSE-MIT) or
[Apache-2.0](../../LICENSE-APACHE), at your option.
