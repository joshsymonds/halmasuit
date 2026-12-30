# Hexrain

Josh Symonds created Hexrain. Halmasuit maintains the shaders, scene presets
and compiler here. Change [the passes](frag/) and [scene values](scenes/)
in this directory for every platform. The [desktop renderer](../crates/halmasuit/src/wallpaper/hexrain/)
drives the [boot, unlock and shutdown transitions](../design/hexrain/).

| Nix package | Compiler target | Output |
| --- | --- | --- |
| `hexrain` | `halmasuit` | GLES with reduced-resolution turns |
| `hexrain-native` | `halmasuit-native` | GLES with full-resolution turns |
| `hexrain-android` | `android` | GLES for an oriented phone surface |
| `hexrain-qt` | `qt` | Qt Quick shader packs for the shell and preview |

From the repository root, run `nix build .#hexrain-native` or place Qt 6
Shader Tools (`qsb`) on PATH and run
`bash hexrain/compile-hexrain halmasuit-native ./bundle`.
The two desktop targets also use Python 3 to add the canvas scatter pitch.
GLES bundles include the default scene as `scene.json`. Qt reads the
two JSON presets separately. Use a fresh output directory per target.

The cell and light passes feed the main pass. The compiler also specializes
the main shader for scatter and the settled desktop. `HS_CANVAS` enables
the desktop canvas and gold unlock wave. `HS_ANDROID` selects the phone
sampling path. `HS_SCALED` enables a variable turn pitch on both the phone
and the default desktop.

Run `just check` to build all four targets and `just test-hexrain-wave` to
sample the desktop unlock wave in GL. For a local shell preview, set
`HEXRAIN_SOURCE` to the absolute path of this directory.

The original [snapshot in Josh’s shell fork](https://github.com/joshsymonds/DankMaterialShell/tree/2009c53d8b667940baa093d25a89971b9e9fff35/quickshell/Shaders)
was distributed under the [MIT license](LICENSE-MIT). The desktop and Android
changes that used to be applied as patches are part of the GLSL here.
