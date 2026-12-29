# Resolve a portable shader manifest when evaluating the system. Only the
# shader and the module's serialized configuration are needed at boot.
dir:
let
  manifest = builtins.fromJSON (builtins.readFile (dir + "/wallpaper.json"));
  source = manifest.source or "";
in
if (manifest.type or null) != "shader" then
  throw "Expected a shader backdrop in ${toString dir}/wallpaper.json"
else if source != "main.glsl" then
  throw "Expected main.glsl in ${toString dir}/wallpaper.json"
else if !(builtins.pathExists (dir + "/${source}")) then
  throw "Missing shader ${source} in ${toString dir}"
else {
  type = "shader";
  source = dir + "/${source}";
  uniforms = manifest.uniforms or {};
}
