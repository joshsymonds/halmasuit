# Custom shader controls

Save the following as `main.glsl` or `stripes.glsl`. Open the GLSL file
directly in Studio. A plain shader can use the built-in clock and resolution
without a manifest. For this example, also save the JSON below as
`controls.json` in the same directory so the inspector can supply the stripe
count, speed and color.

Studio checks the adjacent manifest for `main.glsl` and for shaders that
declare uniforms. A separate `plain.glsl` with no uniform declarations can
share that directory. Once a shader has controls, removing its declarations
on reload reports a binding error and keeps the last valid source.

```glsl
uniform int uStripes;
uniform float uSpeed;
uniform vec3 uTint;

void mainImage(out vec4 color, in vec2 fragCoord) {
    float x = fragCoord.x / iResolution.x;
    float wave = cos(6.2831853 * x * float(uStripes) + uSpeed * iTime);
    color = vec4(uTint * (0.6 + 0.4 * wave), 1.0);
}
```

```json
{
  "version": 1,
  "id": "stripes",
  "transition": {
    "default": {"duration_ms": 800, "delay_ms": 0, "easing": "smoothstep"},
    "max_ms": 60000,
    "easings": ["linear", "smoothstep"]
  },
  "controls": {
    "stripes": {
      "label": "Stripe count", "group": "Pattern",
      "description": "Number of complete waves across the desktop.",
      "binding": "uniform.uStripes", "type": "integer", "animatable": true,
      "min": 1, "max": 32, "step": 1, "default": 5
    },
    "speed": {
      "label": "Speed", "group": "Pattern",
      "description": "Angular speed of the waves.",
      "binding": "uniform.uSpeed", "type": "float", "animatable": true,
      "min": 0, "max": 10, "step": 0.1, "default": 1.29, "unit": "rad/s"
    },
    "tint": {
      "label": "Tint", "group": "Pattern",
      "description": "Color at the crest of each wave.",
      "binding": "uniform.uTint", "type": "color", "animatable": true,
      "default": "#f5ad63"
    }
  }
}
```

Uniforms of the same type can share a declaration, as in
`uniform float uSpeed, uGain;`. Use a unique `uniform.NAME` binding for
each key. Studio checks the declaration against `integer` (GLSL `int`),
`float` (GLSL `float`) or `color` (GLSL `vec3`, stored as `#RRGGBB`).
Avoid arrays, macros, built-in names and conditional declarations. The
declaration check runs before shader compilation and does not preprocess GLSL.

The control key identifies the setting across reloads. Set a shared base
value, then set a phase target such as Lock. Reset the target to inherit
the base again. A slider increment of 0.1 still allows an exact preset of
1.29. Integer targets must be whole numbers. Treat custom GLSL integers
as discrete values during playback. Hexrain uses separate fractional
light weights during a change in sun count.

A target stores independent delay and duration in whole milliseconds up
to `max_ms`, plus the easing name. Updating only the value preserves the
timing. Set `animatable` to false for base-only settings.

A saved project embeds shader text and the manifest. Its asset ID, such as
`file-1`, selects the corresponding edits under `controls`. The manifest ID
is descriptive. Reload reads the GLSL and adjacent manifest together.
Keep the source files and media in the same relative locations when moving
a project. Browser media without paths needs relinking. If another editor
changes the draft on disk, save your work to a new filename before reopening.
