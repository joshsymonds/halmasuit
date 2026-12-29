# Tideline

An amber horizon rises over teal ripples as the desktop wakes. Locking
dims the water, unlocking lifts it again, and shutdown fades to black.
Change the colors in `main.glsl` or edit the `uLight` track in
`wallpaper.json`. The preview reloads both files on save.

From this directory, run as your desktop user.

```sh
halmasuit backdrop validate .
halmasuit backdrop preview .
halmasuit backdrop render . tideline.png --size 1152x648 --heads 1 --ms 2500
```

Drag the timeline to scrub. Space toggles playback, arrows step 100 ms,
and 1 through 7 jump to boot, unlock prompt, greeter, desktop, lock,
desktop again and shutdown. H cycles monitor count, S cycles sizes,
R reloads and Esc closes the window. Pass `--size WIDTHxHEIGHT` for a
custom per-monitor size or `--ms` to open paused. Monitors line up
horizontally on one canvas. The replay lasts 12500 ms.

GPU time sums the draw queries for all monitors. When hardware timing is
unavailable, the wall time includes submission and waiting for the draw
to finish. Both exclude readback, window controls and PNG encoding.

Original shader and configuration by the Halmasuit contributors.
Licensed under MIT OR Apache-2.0, at your option.
