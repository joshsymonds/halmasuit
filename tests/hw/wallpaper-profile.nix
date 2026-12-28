# Evaluate the local scene in memory. Keep its generated GLSL and runtime
# uniforms together for replay, without building a host or a VM.
let
  inherit ((builtins.getFlake (toString ../..)).inputs.nixpkgs) lib;
  scene = import (builtins.getEnv "HALMASUIT_SCENE") { inherit lib; };
  # Match the original single-pass trial on Gnomon. The unpatched
  # scene defaults to a single panel. A patched scene has no such uniform.
  uniforms =
    scene.uniforms
    // lib.optionalAttrs (scene.uniforms ? windowGeom) {
      windowGeom = [
        0.0
        0.0
        5120.0
        1440.0
      ];
    };
in
{
  glsl = scene.halmasuitSource { writeText = _: text: text; };
  uniforms = builtins.mapAttrs (_: v: {
    kind = "static";
    value = {
      type = if builtins.isList v then "vec4" else "float";
      value = v;
    };
  }) uniforms;
}
